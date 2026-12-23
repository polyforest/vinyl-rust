use super::{Entry, Handler, Levels};
use log::{Level, LevelFilter, Log, Metadata, Record, SetLoggerError};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::VecDeque,
    fmt::{Arguments, Display},
    mem,
    sync::{
        Arc, PoisonError, RwLock, RwLockReadGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

/// Gives what is logged to its [handlers](Handler), if the [level](Levels) of its name lets it.
///
/// Loggers made of each other by [`named`](Self::named) share their handlers and levels; so do
/// clones. All of it can be changed at any time and from any thread, handlers included. No lock is
/// held while a text is formatted or a handler runs.
///
/// One of them can be [installed](Self::install) to take what the `log` crate's macros log. For
/// others than that, those macros do nothing, but [`info`](Self::info) and its kind do.
#[derive(Clone)]
pub struct Logger {
    hub: Arc<Hub>,
    /// Empty for the one that has all others below it.
    name: Arc<str>,
}

struct Hub {
    start: Instant,
    /// [`State::max`], to turn down most entries by.
    max: AtomicUsize,
    /// Replaced as a whole, so that whoever logs can take it along.
    state: RwLock<Arc<State>>,
}

#[derive(Clone)]
struct State {
    levels: Levels,
    handlers: Vec<Slot>,
    installed: bool,
}

#[derive(Clone)]
struct Slot {
    id: u64,
    level: LevelFilter,
    handler: Arc<dyn Handler>,
}

/// What a handler logged, until those that had the entry before it are done.
struct Waiting {
    state: Arc<State>,
    entry: Entry<'static>,
    not_to: u64,
}

thread_local! {
    /// The handler that runs on this thread and those that its entry didn't go to, by [`Slot::bit`].
    static BUSY: Cell<u64> = const { Cell::new(0) };
    static WAITING: RefCell<VecDeque<Waiting>> = const { RefCell::new(VecDeque::new()) };
}

impl Hub {
    fn read(&self) -> RwLockReadGuard<'_, Arc<State>> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut own = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let mut new = State::clone(&own);
        change(&mut new);
        let max = new.max();
        self.max.store(max as usize, Ordering::Relaxed);
        if new.installed {
            log::set_max_level(max);
        }
        let old = mem::replace(&mut *own, Arc::new(new));
        drop(own);
        // A handler that goes with it may log once more.
        drop(old);
    }
}

impl State {
    /// Nothing past this has anywhere to go.
    fn max(&self) -> LevelFilter {
        let handlers = self.handlers.iter().map(|own| own.level).max();
        handlers.unwrap_or(LevelFilter::Off).min(self.levels.max())
    }

    fn takes(&self, level: Level, name: &str) -> bool {
        self.handlers.iter().any(|own| level <= own.level) && level <= self.levels.of(name)
    }

    /// Runs the handlers, but not those `not_to`.
    fn run(&self, not_to: u64, run: impl Fn(&Slot)) {
        /// Also if a handler panics.
        struct Before(u64);
        impl Drop for Before {
            fn drop(&mut self) {
                BUSY.set(self.0);
            }
        }
        for own in self.handlers.iter().filter(|own| own.bit() & not_to == 0) {
            let _before = Before(BUSY.replace(not_to | own.bit()));
            run(own);
        }
    }

    fn give(&self, entry: &Entry, not_to: u64) {
        self.run(not_to, |own| {
            if entry.level <= own.level {
                own.handler.log(entry);
            }
        });
    }
}

impl Slot {
    /// More than 64 handlers share them, and miss some of what the others log.
    fn bit(&self) -> u64 {
        1 << (self.id % 64)
    }
}

/// Gives an entry to the handlers. If one of them logged it, it waits until all are done with what they
/// have: that one may hold a lock which another needs, and the other way round.
fn deliver(state: Arc<State>, entry: Entry) {
    let busy = BUSY.get();
    // After a panic there may be no later.
    if busy != 0 && !thread::panicking() {
        let waiting = Waiting { state, entry: entry.into_owned(), not_to: busy };
        // Without its queue the thread is as good as gone.
        _ = WAITING.try_with(|own| own.borrow_mut().push_back(waiting));
        return;
    }
    state.give(&entry, busy);
    give_waiting(busy);
}

fn give_waiting(busy: u64) {
    let next = || WAITING.try_with(|own| own.borrow_mut().pop_front()).ok().flatten();
    while let Some(Waiting { state, entry, not_to }) = next() {
        state.give(&entry, not_to | busy);
    }
}

impl Logger {
    /// It has no handlers yet.
    pub fn new(levels: impl Into<Levels>) -> Self {
        let state = State { levels: levels.into(), handlers: Vec::new(), installed: false };
        let max = AtomicUsize::new(state.max() as usize);
        let hub = Hub { start: Instant::now(), max, state: RwLock::new(Arc::new(state)) };
        Self { hub: Arc::new(hub), name: "".into() }
    }

    /// Has it take everything that the `log` crate's macros log, each by the path of its module or
    /// the `target` that it names. Fails if there is such a logger already.
    pub fn install(&self) -> Result<(), SetLoggerError> {
        log::set_boxed_logger(Box::new(Self { hub: self.hub.clone(), name: "".into() }))?;
        self.hub.change(|own| own.installed = true);
        Ok(())
    }

    /// The logger of this name below this one: `engine` below `vinyl` is `vinyl::engine`.
    pub fn named(&self, name: &str) -> Self {
        let name = if self.name.is_empty() { name.into() } else { format!("{}::{name}", self.name).into() };
        Self { hub: self.hub.clone(), name }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Gives this and all related loggers another handler.
    pub fn add(&self, handler: impl Handler + 'static) -> Added {
        static ADDED: AtomicU64 = AtomicU64::new(0);
        let id = ADDED.fetch_add(1, Ordering::Relaxed);
        let own = Slot { id, level: LevelFilter::Trace, handler: Arc::new(handler) };
        self.hub.change(|state| state.handlers.push(own));
        Added { hub: self.hub.clone(), id }
    }

    /// The levels of this and all related loggers.
    pub fn levels(&self) -> Levels {
        self.hub.read().levels.clone()
    }

    pub fn set_levels(&self, levels: impl Into<Levels>) {
        let levels = levels.into();
        self.hub.change(|own| own.levels = levels);
    }

    /// Its own level, or that of the closest logger above it that has one.
    pub fn level(&self) -> LevelFilter {
        self.hub.read().levels.of(&self.name)
    }

    /// For this logger and those below it without a level of their own.
    pub fn set_level(&self, level: LevelFilter) {
        self.hub.change(|own| own.levels.set(&self.name, level));
    }

    /// Whether anything takes what this logs at that level.
    pub fn is_enabled(&self, level: Level) -> bool {
        self.takes(level, &self.name)
    }

    fn takes(&self, level: Level, name: &str) -> bool {
        level as usize <= self.hub.max.load(Ordering::Relaxed) && self.hub.read().takes(level, name)
    }

    fn give(&self, level: Level, name: &str, text: Arguments) {
        if level as usize > self.hub.max.load(Ordering::Relaxed) {
            return;
        }
        let state = {
            let own = self.hub.read();
            if !own.takes(level, name) {
                return;
            }
            own.clone()
        };
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let elapsed = self.hub.start.elapsed();
        let text = text.as_str().map_or_else(|| Cow::Owned(text.to_string()), Cow::Borrowed);
        deliver(state, Entry { time, elapsed, level, target: name.into(), text });
    }

    /// Logs a text, or `format_args!("{left} left")`, which is only put together if somebody takes it.
    pub fn write(&self, level: Level, text: impl Display) {
        self.give(level, &self.name, format_args!("{text}"));
    }

    pub fn error(&self, text: impl Display) {
        self.write(Level::Error, text);
    }

    pub fn warn(&self, text: impl Display) {
        self.write(Level::Warn, text);
    }

    pub fn info(&self, text: impl Display) {
        self.write(Level::Info, text);
    }

    pub fn debug(&self, text: impl Display) {
        self.write(Level::Debug, text);
    }

    pub fn trace(&self, text: impl Display) {
        self.write(Level::Trace, text);
    }

    /// Whenever the result is called, it logs how long ago it was made, at the debug level.
    pub fn timer<T: Display>(&self, text: T) -> impl Fn() + use<T> {
        let (own, start) = (self.clone(), Instant::now());
        move || own.debug(format_args!("{text} {}ms", start.elapsed().as_millis()))
    }
}

/// Takes the records of the `log` crate. A logger with a name puts it in place of their target.
impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.takes(metadata.level(), if self.name.is_empty() { metadata.target() } else { &self.name })
    }

    fn log(&self, record: &Record) {
        let name = if self.name.is_empty() { record.target() } else { &self.name };
        self.give(record.level(), name, *record.args());
    }

    fn flush(&self) {
        let state = self.hub.read().clone();
        let busy = BUSY.get();
        state.run(busy, |own| own.handler.flush());
        if busy == 0 {
            give_waiting(busy);
        }
    }
}

/// A handler of a logger. It stays there when this is dropped.
pub struct Added {
    hub: Arc<Hub>,
    id: u64,
}

impl Added {
    /// It only gets what is as bad as this or worse.
    pub fn set_level(&self, level: LevelFilter) {
        self.hub
            .change(|own| own.handlers.iter_mut().filter(|own| own.id == self.id).for_each(|own| own.level = level));
    }

    /// Another thread may still give it what it was about to.
    pub fn remove(self) {
        self.hub.change(|own| own.handlers.retain(|own| own.id != self.id));
    }
}

/// A name for one of several things of a kind, such as `player/2`. The levels of `player` are for it too.
pub fn log_prefix(name: &str) -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    format!("{name}/{}", LAST.fetch_add(1, Ordering::Relaxed) + 1)
}

/// [`Logger::timer`] for the installed logger, whichever crate that is from.
pub fn log_timer<T: Display>(target: &str, text: T) -> impl Fn() + use<T> {
    let (target, start) = (target.to_owned(), Instant::now());
    move || log::debug!(target: &target, "{text} {}ms", start.elapsed().as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::History;
    use std::{
        fmt,
        sync::{Mutex, OnceLock, mpsc},
        time::Duration,
    };

    fn lines(history: &History) -> Vec<String> {
        history.entries().iter().map(|own| format!("{} {}: {}", own.level, own.target, own.text)).collect()
    }

    fn with_history(levels: impl Into<Levels>) -> (Logger, History) {
        let (logger, history) = (Logger::new(levels), History::default());
        logger.add(history.clone());
        (logger, history)
    }

    #[test]
    fn loggers_have_levels_of_their_own() {
        let (logger, history) = with_history(LevelFilter::Info);
        let vinyl = logger.named("vinyl");
        let engine = vinyl.named("engine");
        assert_eq!((engine.name(), engine.level()), ("vinyl::engine", LevelFilter::Info));
        engine.debug("too much");
        vinyl.set_level(LevelFilter::Debug);
        engine.debug(format_args!("{} s left", 3));
        engine.set_level(LevelFilter::Error);
        engine.warn("not now");
        engine.error("broken");
        vinyl.write(Level::Debug, "still here");
        logger.named("game").debug("too much");
        let logged = ["DEBUG vinyl::engine: 3 s left", "ERROR vinyl::engine: broken", "DEBUG vinyl: still here"];
        assert_eq!(lines(&history), logged);
        assert_eq!(logger.levels().to_string(), "info,vinyl::engine=error,vinyl=debug");
        logger.set_levels(LevelFilter::Off);
        engine.error("nobody listens");
        assert_eq!(lines(&history), logged);
        assert!(!engine.is_enabled(Level::Error));
    }

    #[test]
    fn handlers_come_and_go() {
        let (logger, history) = with_history(LevelFilter::Trace);
        let other = History::default();
        let added = logger.add(other.clone());
        logger.trace("one");
        added.set_level(LevelFilter::Warn);
        logger.info("two");
        logger.warn("three");
        added.remove();
        logger.error("four");
        assert_eq!(lines(&other), ["TRACE : one", "WARN : three"]);
        assert_eq!(history.entries().len(), 4);
    }

    #[test]
    fn nothing_is_formatted_for_nobody() {
        struct Never;
        impl fmt::Display for Never {
            fn fmt(&self, _: &mut fmt::Formatter) -> fmt::Result {
                panic!("nobody reads this")
            }
        }
        let logger = Logger::new(LevelFilter::Trace);
        logger.error(Never);
        let added = logger.add(|_: &Entry| {});
        added.set_level(LevelFilter::Info);
        logger.debug(Never);
        logger.named("quiet").set_level(LevelFilter::Off);
        logger.named("quiet").error(Never);
        assert!(logger.is_enabled(Level::Info) && !logger.is_enabled(Level::Debug));
    }

    #[test]
    fn what_a_handler_logs_goes_to_the_others_afterwards() {
        let (logger, first) = with_history(LevelFilter::Info);
        for name in ["file", "net"] {
            let own = logger.named(name);
            let full = Mutex::new(());
            logger.add(move |entry: &Entry| {
                let _full = full.lock().unwrap();
                own.warn(format_args!("no room for {}", entry.text));
            });
        }
        let last = History::default();
        logger.add(last.clone());
        logger.info("it");
        let logged = [
            "INFO : it",
            "WARN file: no room for it",
            "WARN net: no room for it",
            "WARN net: no room for no room for it",
            "WARN file: no room for no room for it",
        ];
        assert_eq!(lines(&first), logged);
        assert_eq!(lines(&last), logged);
    }

    /// Each holds its own lock while it logs what the other one needs its lock for.
    #[test]
    fn handlers_that_log_do_not_wait_for_each_other() {
        let logger = Logger::new(LevelFilter::Info);
        for name in ["a", "b"] {
            let (own, lock) = (logger.named(name), Mutex::new(()));
            logger.add(move |_: &Entry| {
                let _lock = lock.lock().unwrap();
                own.info("busy");
                thread::sleep(Duration::from_micros(50));
            });
        }
        let (done, all) = mpsc::channel();
        for _ in 0..4 {
            let (logger, done) = (logger.clone(), done.clone());
            thread::spawn(move || {
                (0..50).for_each(|i| logger.info(i));
                done.send(()).unwrap();
            });
        }
        (0..4).for_each(|_| all.recv_timeout(Duration::from_secs(20)).expect("no deadlock"));
    }

    #[test]
    fn handlers_can_change_their_logger() {
        let (logger, history) = with_history(LevelFilter::Info);
        let (own, added) = (logger.clone(), OnceLock::new());
        logger.add(move |entry: &Entry| {
            if entry.text == "more" {
                own.set_level(LevelFilter::Debug);
                _ = added.set(own.add(|_: &Entry| {}));
            }
        });
        logger.debug("one");
        logger.info("more");
        logger.debug("two");
        assert_eq!(lines(&history), ["INFO : more", "DEBUG : two"]);
    }

    #[test]
    fn a_handler_may_log_as_it_goes() {
        struct Last(Logger);
        impl Handler for Last {
            fn log(&self, _: &Entry) {}
        }
        impl Drop for Last {
            fn drop(&mut self) {
                self.0.info("closed");
            }
        }
        let (logger, history) = with_history(LevelFilter::Info);
        logger.add(Last(logger.named("file"))).remove();
        assert_eq!(lines(&history), ["INFO file: closed"]);
    }

    #[test]
    fn a_slow_handler_only_holds_up_its_own_thread() {
        let (logger, history) = with_history(LevelFilter::Info);
        let (begun, begins) = mpsc::channel();
        let (go_on, waits) = mpsc::channel::<()>();
        let waits = Mutex::new(waits);
        logger.add(move |entry: &Entry| {
            if entry.text == "slow" {
                begun.send(()).unwrap();
                _ = waits.lock().unwrap().recv();
            }
        });
        let own = logger.clone();
        let slow = thread::spawn(move || own.info("slow"));
        begins.recv_timeout(Duration::from_secs(5)).unwrap();
        logger.info("quick");
        logger.set_level(LevelFilter::Error);
        assert_eq!(lines(&history), ["INFO : slow", "INFO : quick"]);
        go_on.send(()).unwrap();
        slow.join().unwrap();
    }

    #[test]
    fn a_handler_that_panics_leaves_the_rest_working() {
        let (logger, history) = with_history(LevelFilter::Info);
        let own = logger.named("bad");
        let bad = move |entry: &Entry| {
            if entry.text == "bad" {
                own.warn("oh no");
                std::panic::resume_unwind(Box::new(()));
            }
        };
        logger.add(bad);
        let own = logger.clone();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| own.info("bad"))).is_err());
        logger.info("good");
        // What it logged before is late, but there.
        assert_eq!(lines(&history), ["INFO : bad", "INFO : good", "WARN bad: oh no"]);
    }

    #[test]
    fn entries_know_when_they_were_logged() {
        let (logger, history) = with_history(LevelFilter::Debug);
        let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let before = now();
        let done = logger.named("load").timer("operation completed");
        thread::sleep(Duration::from_millis(15));
        done();
        let own = &history.entries()[0];
        assert!((before + 15..=now()).contains(&own.time), "{} after {before}", own.time);
        assert!(own.elapsed >= Duration::from_millis(15));
        let took = own.text.strip_prefix("operation completed ").and_then(|own| own.strip_suffix("ms"));
        assert!(took.unwrap().parse::<u64>().unwrap() >= 15, "{}", own.text);
        assert_eq!((own.level, &*own.target), (Level::Debug, "load"));
    }

    #[test]
    fn one_of_several_has_a_number() {
        let [one, other] = ["player"; 2].map(log_prefix);
        assert!(one.starts_with("player/") && one != other);
        let (logger, history) = with_history(LevelFilter::Info);
        logger.named("player").set_level(LevelFilter::Debug);
        logger.named(&one).debug("ready");
        assert_eq!(lines(&history), [format!("DEBUG {one}: ready")]);
    }
}
