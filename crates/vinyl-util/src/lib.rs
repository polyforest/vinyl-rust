//! What vinyl's packages share: time, ranges, addresses and logging.

mod bell;
mod byte_range;
pub mod logging;
mod ranges;
mod time;
pub mod uri;

pub use bell::{Bell, Then};
pub use byte_range::ByteRange;
pub use ranges::Ranges;
pub use time::Ticks;

/// The value a `fraction` of the way from `a` to `b`.
pub fn lerp(a: f64, b: f64, fraction: f64) -> f64 {
    a + (b - a) * fraction
}
