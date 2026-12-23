//! Loggers with names and levels of their own, and handlers that take what they log: the
//! [`Console`], a rolling [`History`], or any closure.
//!
//! ```
//! use vinyl_util::logging::{Console, Entry, History, Levels, Logger};
//!
//! let levels: Levels = "warn,vinyl*=info,vinyl::engine=trace".parse()?;
//! let logger = Logger::new(levels);
//! logger.add(Console::new());
//! let history = History::new(400, 256 * 1024);
//! logger.add(history.clone());
//! logger.add(|entry: &Entry| assert_eq!(entry.target, "vinyl::engine"));
//!
//! // From here on it takes what the `log` crate's macros log, by the module that they are in.
//! logger.install()?;
//! log::debug!(target: "vinyl::engine", "buffered {} s", 12);
//!
//! // It can also be used by itself.
//! let engine = logger.named("vinyl::engine");
//! engine.info("ready");
//! assert_eq!(history.entries()[1].text, "ready");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod console;
mod handler;
mod history;
mod levels;
mod logger;

pub use console::Console;
pub use handler::{Entry, Handler};
pub use history::History;
pub use levels::{Levels, LevelsError, parse_level};
pub use log::{Level, LevelFilter};
pub use logger::{Added, Logger, log_prefix, log_timer};
