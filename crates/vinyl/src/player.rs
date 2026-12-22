use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, Thread},
    time::Duration,
};

use vinyl_media::{Device, MediaElement};

use crate::{
    engine::Engine,
    fetch::{DefaultFetch, Fetch, Fetcher},
    options::{Options, TrackOptions},
    timeline::Quality,
};

/// What a player reports.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    /// A track, named by its address, is the current one.
    TrackActivated(String),
    TrackDeactivated(String),
    /// A track played to its end.
    TrackEnded(String),
    QueueChange,
    /// The last track played to its end.
    QueueEnded,
    Play,
    /// Sound comes out, after `Play` or `Waiting`.
    Playing,
    Pause,
    /// It has to wait for the network and goes on by itself.
    Waiting,
    Seeked,
    TimeUpdate,
    /// It started over because it loops.
    Looped,
    /// Another quality is heard.
    QualityChange(Quality),
    /// The current track cannot go on. [`Player::reset`] tries again.
    Error {
        uri: String,
        message: String,
    },
}

/// Plays a queue of tracks.
///
/// Every method returns at once. Media is fetched and decoded on other threads.
pub struct Player {
    engine: Arc<Mutex<Engine>>,
    element: Arc<MediaElement>,
    events: Mutex<mpsc::Receiver<PlayerEvent>>,
    driver: Thread,
    closed: Arc<AtomicBool>,
}

/// How often playback is looked after while nothing else happens.
const TICK: Duration = Duration::from_millis(250);

impl Player {
    /// A player for files and web addresses.
    pub fn new(device: &Device) -> Self {
        Self::with(device, Options::default(), DefaultFetch::default())
    }

    /// A player that gets media in its own way, for example from an archive.
    ///
    /// # Panics
    ///
    /// If the system cannot start a thread.
    pub fn with(device: &Device, options: Options, fetch: impl Fetch) -> Self {
        let (engine_sender, engine_receiver) = mpsc::channel::<Weak<Mutex<Engine>>>();
        let closed = Arc::new(AtomicBool::new(false));
        let stop = closed.clone();
        let driver = thread::Builder::new()
            .name("vinyl".into())
            .spawn(move || {
                let Ok(engine) = engine_receiver.recv() else { return };
                while !stop.load(Relaxed) {
                    let Some(engine) = engine.upgrade() else { return };
                    let ticking = lock(&engine).step();
                    drop(engine);
                    if ticking {
                        thread::park_timeout(TICK);
                    } else {
                        thread::park();
                    }
                }
            })
            .expect("a thread can be started")
            .thread()
            .clone();
        let (media_sender, media) = mpsc::channel();
        let waking = driver.clone();
        let element = Arc::new(MediaElement::new(device, move |event| {
            let _ = media_sender.send(event);
            waking.unpark();
        }));
        let (sender, events) = mpsc::channel();
        let fetcher = Fetcher::new(Arc::new(fetch));
        let engine = Engine::new(options, element.clone(), fetcher, driver.clone(), media, sender);
        let engine = Arc::new(Mutex::new(engine));
        let _ = engine_sender.send(Arc::downgrade(&engine));
        Self { engine, element, events: Mutex::new(events), driver, closed }
    }

    fn change<T>(&self, change: impl FnOnce(&mut Engine) -> T) -> T {
        let result = change(&mut lock(&self.engine));
        self.driver.unpark();
        result
    }

    /// Replaces what plays and the queue. It plays if the player is not paused.
    pub fn load<T: Into<TrackOptions>>(&self, tracks: impl IntoIterator<Item = T>) {
        let mut tracks = tracks.into_iter().map(Into::into);
        self.change(|engine| {
            engine.set_current(tracks.next());
            engine.set_queue(tracks.collect::<Vec<_>>());
        });
    }

    /// Stops and forgets the queue.
    pub fn unload(&self) {
        self.load::<TrackOptions>([]);
    }

    /// Adds tracks to the queue. The first becomes current if there is none.
    pub fn enqueue<T: Into<TrackOptions>>(&self, tracks: impl IntoIterator<Item = T>) {
        self.change(|engine| {
            let mut queue = std::mem::take(&mut engine.queue);
            queue.extend(tracks.into_iter().map(Into::into));
            engine.set_queue(queue);
            if engine.current.is_none() && !engine.queue.is_empty() {
                engine.next();
            }
        });
    }

    /// Prepares tracks that may be loaded soon.
    pub fn preload<T: Into<TrackOptions>>(&self, tracks: impl IntoIterator<Item = T>) {
        let tracks: Vec<_> = tracks.into_iter().map(Into::into).collect();
        self.change(|engine| engine.preload(&tracks));
    }

    /// Goes to the next track of the queue.
    pub fn next(&self) {
        self.change(Engine::next);
    }

    pub fn has_next(&self) -> bool {
        !lock(&self.engine).queue.is_empty()
    }

    pub fn clear_queue(&self) {
        self.change(|engine| engine.set_queue(Vec::new()));
    }

    pub fn queue(&self) -> Vec<TrackOptions> {
        lock(&self.engine).queue.iter().cloned().collect()
    }

    pub fn current(&self) -> Option<TrackOptions> {
        lock(&self.engine).current.as_ref().map(|current| current.options.clone())
    }

    /// Frees what was fetched ahead. What is still needed is fetched again.
    pub fn clear_prefetch(&self) {
        self.change(Engine::clear_prefetch);
    }

    pub fn options(&self) -> Options {
        lock(&self.engine).options.clone()
    }

    pub fn configure(&self, options: Options) {
        self.change(|engine| {
            engine.options = options;
            engine.refresh_volume();
        });
    }

    /// What happened since the last call.
    pub fn events(&self) -> Vec<PlayerEvent> {
        lock(&self.events).try_iter().collect()
    }

    /// Waits for something to happen.
    pub fn wait(&self, timeout: Duration) -> Option<PlayerEvent> {
        lock(&self.events).recv_timeout(timeout).ok()
    }

    /// Plays now, or as soon as something is loaded.
    pub fn play(&self) {
        self.change(|engine| engine.element.play());
    }

    pub fn pause(&self) {
        self.element.pause();
    }

    pub fn paused(&self) -> bool {
        self.element.paused()
    }

    pub fn ended(&self) -> bool {
        self.element.ended()
    }

    /// Whether it has to wait for data.
    pub fn waiting(&self) -> bool {
        self.element.waiting()
    }

    /// Goes to a time in seconds.
    pub fn seek(&self, seconds: f64) {
        self.change(|engine| engine.element.seek(seconds));
    }

    /// In seconds.
    pub fn current_time(&self) -> f64 {
        self.element.current_time()
    }

    /// In seconds, once known.
    pub fn duration(&self) -> Option<f64> {
        self.element.duration()
    }

    pub fn looping(&self) -> bool {
        self.element.looping()
    }

    /// Whether the current track starts over at its end, without a gap.
    pub fn set_looping(&self, looping: bool) {
        self.element.set_looping(looping);
    }

    pub fn volume(&self) -> f32 {
        lock(&self.engine).volume
    }

    /// From 0 to 1. Changes are smoothed, so it may be set every frame to fade.
    pub fn set_volume(&self, volume: f32) {
        let mut engine = lock(&self.engine);
        engine.volume = volume.clamp(0.0, 1.0);
        engine.refresh_volume();
    }

    pub fn muted(&self) -> bool {
        self.element.muted()
    }

    pub fn set_muted(&self, muted: bool) {
        self.element.set_muted(muted);
    }

    pub fn playback_rate(&self) -> f32 {
        self.element.playback_rate()
    }

    pub fn set_playback_rate(&self, speed: f32) {
        self.element.set_playback_rate(speed);
    }

    /// The quality that is heard.
    pub fn quality(&self) -> Option<Quality> {
        lock(&self.engine).quality()
    }

    /// Tries again after an error.
    pub fn reset(&self) {
        self.change(Engine::reset);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Player {
    fn drop(&mut self) {
        self.closed.store(true, Relaxed);
        self.driver.unpark();
    }
}
