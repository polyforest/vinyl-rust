//! Vinyl for native Rust: a player for DASH, HLS and plain files that prefetches, adapts its
//! quality to the network and keeps a queue.
//!
//! ```no_run
//! use vinyl::{Device, Player, PlayerEvent};
//!
//! let player = Player::new(&Device::open());
//! player.load(["https://example.com/track.mpd", "https://example.com/next.mpd"]);
//! player.play();
//! for event in player.events() {
//!     if let PlayerEvent::QueueEnded = event {
//!         println!("that was all");
//!     }
//! }
//! ```

mod abr;
mod bandwidth;
mod buffering;
mod dash;
mod engine;
mod fetch;
mod hls;
mod options;
mod player;
mod timeline;
mod track;

pub use abr::Strategy;
pub use fetch::{DefaultFetch, Fetch, FetchError, Request};
pub use options::{AbrOptions, LoudnessOptions, Options, PrefetchOptions, TrackKind, TrackOptions};
pub use player::{Player, PlayerEvent};
pub use timeline::Quality;
pub use vinyl_media::{Device, Frame, Render};
