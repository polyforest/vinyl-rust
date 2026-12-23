use log::Level;
use std::{borrow::Cow, fmt, time::Duration};

/// Something that was logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// Milliseconds since 1970, by the wall clock.
    pub time: u64,
    /// The time since the logger was made.
    pub elapsed: Duration,
    pub level: Level,
    /// The name of the logger that this belongs to.
    pub target: Cow<'a, str>,
    pub text: Cow<'a, str>,
}

impl Entry<'_> {
    pub fn into_owned(self) -> Entry<'static> {
        let Self { time, elapsed, level, target, text } = self;
        Entry { time, elapsed, level, target: target.into_owned().into(), text: text.into_owned().into() }
    }
}

/// A line of a log, without the end of it: `    1.250 WARN  vinyl::engine: no sound`.
impl fmt::Display for Entry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Self { elapsed, level, target, text, .. } = self;
        write!(f, "{:9.3} {level:5} {target}: {text}", elapsed.as_secs_f64())
    }
}

/// Takes what a [`Logger`](super::Logger) logs, on the thread that logs it. Closures are handlers
/// too.
///
/// Several threads may come at once. What a handler logs itself goes to the other handlers, once
/// they all have had the entry that it was at.
pub trait Handler: Send + Sync {
    fn log(&self, entry: &Entry);

    /// Writes down what it still holds back.
    fn flush(&self) {}
}

impl<F: Fn(&Entry) + Send + Sync> Handler for F {
    fn log(&self, entry: &Entry) {
        self(entry);
    }
}
