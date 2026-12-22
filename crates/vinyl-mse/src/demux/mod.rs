//! Takes coded frames out of containers.

mod adts;
mod isobmff;
mod mpeg_ts;
mod reader;

use std::fmt;

pub use isobmff::{Edit, SegmentIndex, movie_edit, segment_index};

use crate::{frame::CodedFrame, mime::Container};

/// Reads a container that arrives in pieces.
pub(crate) trait Demux: Send {
    /// Adds bytes and sends out every frame they complete.
    fn append(&mut self, bytes: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError>;
    /// Forgets an unfinished segment, but not the initialization.
    fn reset(&mut self);
    /// The length that the initialization segment states, in seconds.
    fn duration(&self) -> Option<f64> {
        None
    }
}

pub(crate) fn demuxer(container: Container) -> Box<dyn Demux> {
    match container {
        Container::Mp4 => Box::new(isobmff::FragmentDemuxer::default()),
        Container::MpegTs => Box::new(mpeg_ts::TsDemuxer::default()),
        Container::Adts => Box::new(adts::AdtsDemuxer::default()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DemuxError {
    /// The bytes are not what they should be.
    Malformed(&'static str),
    /// The container is fine, but what is in it cannot be played.
    Unsupported(String),
}

impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Malformed(what) => write!(f, "malformed media: {what}"),
            Self::Unsupported(what) => write!(f, "unsupported media: {what}"),
        }
    }
}

impl std::error::Error for DemuxError {}
