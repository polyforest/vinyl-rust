use std::{
    fmt,
    io::{Read, Seek, SeekFrom},
    sync::Arc,
};

use symphonia::core::{
    codecs::audio::AudioCodecParameters,
    errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    units::{TimeBase, Timestamp},
};
use vinyl_mse::{
    CodedFrame, DecoderConfig,
    demux::{Edit, movie_edit},
};
use vinyl_util::Ticks;

/// Reads the frames of a whole file: MP4, MP3, FLAC or WAV.
pub struct FileReader {
    format: Box<dyn FormatReader>,
    track: u32,
    time_base: TimeBase,
    config: Arc<DecoderConfig>,
    edit: Edit,
    duration: Option<Ticks>,
    /// Where the last frame of an MP4 ends. Symphonia cannot seek after it looked for more.
    last_frame: Option<i64>,
    /// Where the last frame that was read ends, by the file's clock.
    read_to: i64,
}

impl FileReader {
    pub fn open(mut file: Box<dyn MediaSource>) -> Result<Self, FileError> {
        let mp4_edit = edit(&mut *file);
        let edit = mp4_edit.unwrap_or_default();
        file.seek(SeekFrom::Start(0)).map_err(|error| FileError(error.to_string()))?;
        let stream = MediaSourceStream::new(file, Default::default());
        let format = symphonia::default::get_probe()
            .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(|error| FileError(error.to_string()))?;
        let track =
            format.default_track(TrackType::Audio).ok_or_else(|| FileError("there is no sound in it".into()))?;
        let parameters = (track.codec_params.as_ref())
            .and_then(|parameters| parameters.audio())
            .ok_or_else(|| FileError("the codec is unknown".into()))?;
        let config = Arc::new(config(parameters)?);
        let time_base = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(config.sample_rate))
            .ok_or_else(|| FileError("it has no clock".into()))?;
        let length = track.duration.and_then(|length| i64::try_from(length.get()).ok());
        let duration = edit.duration.or(length.map(|length| to_ticks(length, time_base) + edit.shift));
        let last_frame = mp4_edit.and(length);
        Ok(Self { track: track.id, time_base, config, edit, duration, last_frame, read_to: 0, format })
    }

    pub fn duration(&self) -> Option<Ticks> {
        self.duration
    }

    /// Goes to a little before `time`, for the decoder to settle.
    pub fn seek(&mut self, time: Ticks) -> Result<(), FileError> {
        let time = time - self.edit.shift - Ticks::from_seconds(0.1);
        let units = time.max(Ticks::ZERO).seconds() * f64::from(self.time_base.denom.get())
            / f64::from(self.time_base.numer.get());
        let to = SeekTo::Timestamp { ts: Timestamp::new(units as i64), track_id: self.track };
        self.format.seek(SeekMode::Accurate, to).map_err(|error| FileError(error.to_string()))?;
        self.read_to = 0;
        Ok(())
    }

    /// The next frame, or `None` at the end.
    pub fn read(&mut self) -> Result<Option<CodedFrame>, FileError> {
        loop {
            if self.last_frame.is_some_and(|end| self.read_to >= end) {
                return Ok(None);
            }
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                // A file that is cut off plays up to there.
                Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(error) => return Err(FileError(error.to_string())),
            };
            if packet.track_id != self.track {
                continue;
            }
            self.read_to = packet.pts.get().saturating_add(packet.dur.get() as i64);
            let start = to_ticks(packet.pts.get(), self.time_base) + self.edit.shift;
            let mut duration = to_ticks(packet.dur.get() as i64, self.time_base);
            if let Some(end) = self.edit.duration {
                if start >= end {
                    return Ok(None);
                }
                duration = duration.min(end - start);
            }
            return Ok(Some(CodedFrame { start, duration, data: packet.data.into(), config: self.config.clone() }));
        }
    }
}

fn to_ticks(units: i64, time_base: TimeBase) -> Ticks {
    Ticks::from_scale(units.saturating_mul(i64::from(time_base.numer.get())), time_base.denom.get())
}

fn config(parameters: &AudioCodecParameters) -> Result<DecoderConfig, FileError> {
    Ok(DecoderConfig {
        codec: parameters.codec,
        sample_rate: parameters.sample_rate.ok_or_else(|| FileError("it has no sample rate".into()))?,
        channels: parameters.channels.as_ref().map_or(2, |channels| channels.count() as u16),
        description: parameters.extra_data.clone().unwrap_or_default(),
    })
}

/// Reads the edit list of an MP4 file, which says how much lead-in to cut. Symphonia does not.
fn edit(file: &mut dyn MediaSource) -> Option<Edit> {
    let mut at = 0;
    loop {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0; 16];
        file.read_exact(&mut header[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().ok()?));
        let mut start = 8;
        if size == 1 {
            file.read_exact(&mut header[8..]).ok()?;
            size = u64::from_be_bytes(header[8..].try_into().ok()?);
            start = 16;
        }
        // The first box tells whether this is MP4 at all.
        if at == 0 && !matches!(&header[4..8], b"ftyp" | b"moov") || size < start {
            return None;
        }
        if &header[4..8] == b"moov" {
            let mut moov = Vec::new();
            file.take(size - start).read_to_end(&mut moov).ok()?;
            return movie_edit(&moov);
        }
        at += size;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError(pub String);

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "the file cannot be played: {}", self.0)
    }
}

impl std::error::Error for FileError {}
