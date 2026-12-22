use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use symphonia::core::{
    audio::{Channels, layouts},
    codecs::{
        audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions},
        registry::CodecRegistry,
    },
    packet::Packet,
    units::{Duration, Timestamp},
};
use vinyl_util::Ticks;

use crate::frame::{CodedFrame, DecoderConfig};

/// Sound, with the samples of its channels alternating.
#[derive(Clone, Debug, Default)]
pub struct Pcm {
    pub start: Ticks,
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

/// Turns coded frames into sound.
#[derive(Default)]
pub struct Decoder {
    current: Option<(Arc<DecoderConfig>, Box<dyn AudioDecoder>)>,
    pcm: Pcm,
}

/// Every codec that can play.
pub(crate) fn codecs() -> &'static CodecRegistry {
    static CODECS: OnceLock<CodecRegistry> = OnceLock::new();
    CODECS.get_or_init(|| {
        let mut codecs = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut codecs);
        codecs.register_audio_decoder::<symphonia_opus::OpusDecoder>();
        codecs
    })
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes the frame that follows the last one. A frame that is encoded another way starts a
    /// new decoder.
    pub fn decode(&mut self, frame: &CodedFrame) -> Result<&Pcm, DecodeError> {
        let same =
            |(config, _): &(Arc<DecoderConfig>, _)| Arc::ptr_eq(config, &frame.config) || *config == frame.config;
        if !self.current.as_ref().is_some_and(same) {
            self.current = Some((frame.config.clone(), start(&frame.config)?));
        }
        let (config, decoder) = self.current.as_mut().expect("it was just set");
        let rate = config.sample_rate.max(1);
        let packet = Packet::new(
            0,
            Timestamp::new(frame.start.to_scale(rate)),
            Duration::new(frame.duration.to_scale(rate).max(0) as u64),
            &*frame.data,
        );
        let decoded = decoder.decode(&packet).map_err(|error| DecodeError(error.to_string()))?;
        let spec = decoded.spec();
        self.pcm.start = frame.start;
        self.pcm.sample_rate = spec.rate();
        self.pcm.channels = spec.channels().count();
        decoded.copy_to_vec_interleaved(&mut self.pcm.samples);
        // The last frame of a recording is filled up with silence, which its duration leaves out.
        let length = frame.duration.to_scale(self.pcm.sample_rate).max(0) as usize;
        self.pcm.samples.truncate(length * self.pcm.channels);
        Ok(&self.pcm)
    }

    /// Forgets the frames so far, because the next does not follow them.
    pub fn reset(&mut self) {
        if let Some((_, decoder)) = &mut self.current {
            decoder.reset();
        }
    }
}

fn start(config: &DecoderConfig) -> Result<Box<dyn AudioDecoder>, DecodeError> {
    let mut parameters = AudioCodecParameters::new();
    parameters.for_codec(config.codec).with_sample_rate(config.sample_rate);
    parameters.with_channels(match config.channels {
        1 => layouts::CHANNEL_LAYOUT_MONO,
        2 => layouts::CHANNEL_LAYOUT_STEREO,
        count => Channels::Discrete(count),
    });
    if !config.description.is_empty() {
        parameters.with_extra_data(config.description.clone());
    }
    (codecs().make_audio_decoder(&parameters, &AudioDecoderOptions::default()))
        .map_err(|error| DecodeError(error.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "sound could not be decoded: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}
