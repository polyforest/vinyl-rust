use std::{fmt, sync::Arc};

use symphonia::core::codecs::audio::AudioCodecId;
use vinyl_util::Ticks;

/// One compressed frame of sound.
#[derive(Clone, Debug)]
pub struct CodedFrame {
    /// When it plays. Frames that only prepare the decoder come before the start of the media.
    pub start: Ticks,
    /// Shorter than what it decodes to when the end is to be cut off.
    pub duration: Ticks,
    pub data: Arc<[u8]>,
    pub config: Arc<DecoderConfig>,
}

impl CodedFrame {
    pub fn end(&self) -> Ticks {
        self.start + self.duration
    }
}

/// What a decoder has to know before the first frame.
#[derive(Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    pub codec: AudioCodecId,
    pub sample_rate: u32,
    pub channels: u16,
    /// The codec's own description, in the form that Symphonia expects.
    pub description: Box<[u8]>,
}

impl fmt::Debug for DecoderConfig {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} at {} Hz, {} channels", self.codec, self.sample_rate, self.channels)
    }
}
