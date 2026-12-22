use vinyl_util::uri;

use crate::abr::Strategy;

/// How a player behaves. The defaults are Vinyl's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub abr: AbrOptions,
    pub prefetch: PrefetchOptions,
    pub loudness: LoudnessOptions,
}

/// How the quality is chosen.
#[derive(Clone, Debug, PartialEq)]
pub struct AbrOptions {
    pub strategy: Strategy,
    /// With this many seconds fetched, a slower network does not lower the quality yet.
    pub high_buffer_threshold: f64,
    /// With fewer seconds fetched than this, a faster network does not raise the quality yet.
    pub low_buffer_threshold: f64,
    /// The share of the measured bandwidth that is relied on with nothing fetched.
    pub bandwidth_multiplier_low: f64,
    /// The share that is relied on once [`Self::high_buffer_threshold`] is fetched.
    pub bandwidth_multiplier_high: f64,
    /// Bits a second.
    pub max_bandwidth: Option<f64>,
}

impl Default for AbrOptions {
    fn default() -> Self {
        Self {
            strategy: Strategy::Best,
            high_buffer_threshold: 15.0,
            low_buffer_threshold: 4.0,
            bandwidth_multiplier_low: 0.4,
            bandwidth_multiplier_high: 0.9,
            max_bandwidth: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrefetchOptions {
    /// How many seconds to have ahead in the track that plays.
    pub active: f64,
    /// How many seconds to have of tracks that come later.
    pub inactive: f64,
    /// How many seconds to keep of what has played.
    pub retain: f64,
    /// How many tracks of the queue to prepare.
    pub tracks: usize,
    /// How many more tracks to keep that were preloaded or have played.
    pub cached_tracks: usize,
}

impl Default for PrefetchOptions {
    fn default() -> Self {
        Self { active: 180.0, inactive: 20.0, retain: 30.0, tracks: 2, cached_tracks: 2 }
    }
}

/// Turns loud tracks down to a common loudness.
#[derive(Clone, Debug, PartialEq)]
pub struct LoudnessOptions {
    pub enabled: bool,
    pub target_lufs: f64,
    pub max_gain_db: f64,
}

impl Default for LoudnessOptions {
    fn default() -> Self {
        Self { enabled: false, target_lufs: -14.0, max_gain_db: 10.0 }
    }
}

impl LoudnessOptions {
    /// What to multiply the volume with, as Vinyl computes it.
    pub(crate) fn gain(&self, lufs: Option<f64>) -> f64 {
        match lufs {
            Some(lufs) if self.enabled && lufs > self.target_lufs => {
                10_f64.powf(-(lufs - self.target_lufs).min(self.max_gain_db) / 10.0)
            }
            _ => 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Dash,
    Hls,
    /// MP4, MP3, FLAC or WAV.
    File,
}

/// What to play.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackOptions {
    pub uri: String,
    pub kind: TrackKind,
    /// Where to begin, in seconds.
    pub start_time: f64,
    /// How loud it was measured to be, for [`LoudnessOptions`].
    pub lufs: Option<f64>,
}

impl TrackOptions {
    /// The file extension tells what kind of track it is.
    pub fn new(uri: impl Into<String>) -> Self {
        let uri = uri.into();
        let kind = match uri::extension(&uri).as_deref() {
            Some("mpd") => TrackKind::Dash,
            Some("m3u8") => TrackKind::Hls,
            _ => TrackKind::File,
        };
        Self { uri, kind, start_time: 0.0, lufs: None }
    }
}

impl From<&str> for TrackOptions {
    fn from(uri: &str) -> Self {
        Self::new(uri)
    }
}

impl From<String> for TrackOptions {
    fn from(uri: String) -> Self {
        Self::new(uri)
    }
}
