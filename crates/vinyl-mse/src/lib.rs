//! Media Source Extensions for native Rust.
//!
//! [`MediaSource`] and [`SourceBuffer`] follow the browser's: append segments of media in any
//! order, and an element attached to the source plays whatever is buffered. Appending returns once
//! the segment is parsed instead of sending `updateend`, so nothing needs to queue.
//!
//! Only audio is played. A [`Decoder`] turns the coded frames that come out into sound.

mod decoder;
pub mod demux;
mod frame;
mod media_source;
mod mime;
mod track_buffer;

pub use decoder::{DecodeError, Decoder, Pcm};
pub use frame::{CodedFrame, DecoderConfig};
pub use media_source::{AppendError, AppendMode, Cursor, MediaSource, Next, ReadyState, SourceBuffer};
pub use mime::is_type_supported;
