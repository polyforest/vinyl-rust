//! Native media playback in the shape of the browser's `HTMLMediaElement`.
//!
//! A [`Device`] is where sound comes out. A [`MediaElement`] plays a file, or segments from a
//! [`MediaSource`](vinyl_mse::MediaSource), on it. Anything else that makes sound, such as a game's
//! effects, can join in through [`Render`].

mod device;
mod element;
mod file;
mod input;
mod resampler;
mod voice;

pub use device::{Device, Frame, Render};
pub use element::{MediaElement, MediaError, MediaEvent};
pub use file::{FileError, FileReader};
pub use resampler::Resampler;
