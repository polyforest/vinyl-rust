use std::{
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use vinyl_util::{Ranges, Ticks};

use crate::{
    demux::{Demux, DemuxError, demuxer},
    frame::CodedFrame,
    mime,
    track_buffer::TrackBuffer,
};

/// Media that is put together from segments, like the browser's `MediaSource`. Clones are the same
/// source.
#[derive(Clone, Default)]
pub struct MediaSource(Arc<Mutex<State>>);

type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    ready_state: ReadyState,
    duration: Option<f64>,
    /// Only the first is played.
    tracks: Vec<TrackBuffer>,
    /// Told whenever there may be more to play.
    wake: Option<Wake>,
    /// Where the element reads. What lies well before can go when space runs out.
    position: Ticks,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadyState {
    /// Not attached to an element.
    #[default]
    Closed,
    Open,
    /// Everything has been appended.
    Ended,
}

/// Where a reader is in the media.
#[derive(Clone, Debug)]
pub enum Cursor {
    At(Ticks),
    After(Arc<CodedFrame>),
}

/// What comes next in the media.
#[derive(Clone, Debug)]
pub enum Next {
    Frame(Arc<CodedFrame>),
    /// It is not there yet.
    Wait,
    End,
}

impl MediaSource {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let (result, wake) = {
            let mut state = self.lock();
            (change(&mut state), state.wake.clone())
        };
        if let Some(wake) = wake {
            wake();
        }
        result
    }

    pub fn ready_state(&self) -> ReadyState {
        self.lock().ready_state
    }

    pub fn duration(&self) -> Option<f64> {
        self.lock().duration
    }

    pub fn set_duration(&self, seconds: f64) {
        self.change(|state| state.duration = Some(seconds));
    }

    /// Makes room for media of a type. Fails if it cannot play.
    pub fn add_source_buffer(&self, mime: &str) -> Result<SourceBuffer, AppendError> {
        let container = mime::container(mime).ok_or_else(|| AppendError::NotSupported(mime.to_owned()))?;
        let mut state = self.lock();
        if state.ready_state != ReadyState::Open {
            return Err(AppendError::NotOpen);
        }
        state.tracks.push(TrackBuffer::default());
        Ok(SourceBuffer {
            track: state.tracks.len() - 1,
            source: self.clone(),
            demuxer: demuxer(container),
            mode: AppendMode::Segments,
            offset: Ticks::ZERO,
            group_start: None,
            quota: SourceBuffer::QUOTA,
        })
    }

    /// States that everything has been appended. Appending more takes it back.
    pub fn end_of_stream(&self) {
        self.change(|state| {
            if state.ready_state == ReadyState::Open {
                state.ready_state = ReadyState::Ended;
                state.duration = state.tracks.iter().filter_map(TrackBuffer::end).max().map(Ticks::seconds);
            }
        });
    }

    /// What can play without waiting.
    pub fn buffered(&self) -> Ranges {
        self.lock().tracks.first().map(TrackBuffer::buffered).unwrap_or_default()
    }

    /// Called by the element that plays this source. `wake` hears of every change.
    pub fn attach(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.change(|state| {
            state.wake = Some(Arc::new(wake));
            state.ready_state = ReadyState::Open;
        });
    }

    pub fn detach(&self) {
        let mut state = self.lock();
        *state = State::default();
    }

    /// Reads on from `cursor`. For the element that plays this source.
    pub fn next(&self, cursor: &Cursor) -> Next {
        let mut state = self.lock();
        let ended = state.ready_state == ReadyState::Ended;
        let Some(track) = state.tracks.first() else { return if ended { Next::End } else { Next::Wait } };
        let (frame, position) = match cursor {
            Cursor::At(time) => (track.frame_for(*time), *time),
            Cursor::After(last) => (track.frame_after(last), last.end()),
        };
        let at_end = track.end().is_none_or(|end| position + TrackBuffer::gap() >= end);
        state.position = position;
        match frame {
            Some(frame) => Next::Frame(frame),
            None if ended && at_end => Next::End,
            None => Next::Wait,
        }
    }
}

/// How an append places its frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppendMode {
    /// By the timestamps in the media, plus the offset.
    #[default]
    Segments,
    /// Each segment follows the one before, whatever its timestamps are.
    Sequence,
}

/// Takes segments of one kind of media, like the browser's `SourceBuffer`.
pub struct SourceBuffer {
    source: MediaSource,
    track: usize,
    demuxer: Box<dyn Demux>,
    mode: AppendMode,
    offset: Ticks,
    /// In sequence mode, where the next segment is to begin.
    group_start: Option<Ticks>,
    quota: usize,
}

impl SourceBuffer {
    /// The most compressed bytes that it keeps: over ten minutes of 160 kbps.
    pub const QUOTA: usize = 12 << 20;

    pub fn mode(&self) -> AppendMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: AppendMode) {
        self.mode = mode;
    }

    /// Moves what is appended next by this many seconds. In sequence mode it is instead where the
    /// next segment begins.
    pub fn set_timestamp_offset(&mut self, seconds: f64) {
        let offset = Ticks::from_seconds(seconds);
        match self.mode {
            AppendMode::Segments => self.offset = offset,
            AppendMode::Sequence => self.group_start = Some(offset),
        }
    }

    /// Changes what is limited by [`Self::QUOTA`] otherwise.
    pub fn set_quota(&mut self, bytes: usize) {
        self.quota = bytes;
    }

    /// Adds an initialization or media segment, or a piece of one.
    pub fn append(&mut self, bytes: &[u8]) -> Result<(), AppendError> {
        if self.source.ready_state() == ReadyState::Closed {
            return Err(AppendError::NotOpen);
        }
        self.make_room(bytes.len())?;
        let mut frames = Vec::new();
        self.demuxer.append(bytes, &mut frames).map_err(AppendError::Media)?;
        if let (Some(start), Some(first)) = (self.group_start, frames.first()) {
            self.offset = start - first.start;
            self.group_start = None;
        }
        let stated = self.demuxer.duration();
        self.source.change(|state| {
            state.ready_state = ReadyState::Open;
            state.duration = state.duration.or(stated);
            for mut frame in frames {
                frame.start += self.offset;
                // Frames that end before the start still prepare the decoder.
                state.tracks[self.track].insert(frame);
            }
        });
        Ok(())
    }

    fn make_room(&self, bytes: usize) -> Result<(), AppendError> {
        let mut state = self.source.lock();
        let played = state.position - Ticks::from_seconds(1.0);
        let track = &mut state.tracks[self.track];
        if track.bytes() + bytes <= self.quota {
            return Ok(());
        }
        track.remove(-Ticks::MAX, played);
        if track.bytes() + bytes <= self.quota { Ok(()) } else { Err(AppendError::QuotaExceeded) }
    }

    /// Drops what lies between two times, in seconds.
    pub fn remove(&mut self, start: f64, end: f64) {
        let start = if start <= 0.0 { -Ticks::MAX } else { Ticks::from_seconds(start) };
        self.source.change(|state| state.tracks[self.track].remove(start, Ticks::from_seconds(end)));
    }

    /// Prepares for media in another container or codec. It starts with an initialization segment.
    pub fn change_type(&mut self, mime: &str) -> Result<(), AppendError> {
        let container = mime::container(mime).ok_or_else(|| AppendError::NotSupported(mime.to_owned()))?;
        self.demuxer = demuxer(container);
        Ok(())
    }

    /// Forgets a segment that was only appended in part.
    pub fn abort(&mut self) {
        self.demuxer.reset();
    }

    pub fn buffered(&self) -> Ranges {
        self.source.lock().tracks[self.track].buffered()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppendError {
    /// No element plays the source.
    NotOpen,
    NotSupported(String),
    /// Too much is buffered ahead of what plays.
    QuotaExceeded,
    Media(DemuxError),
}

impl fmt::Display for AppendError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotOpen => f.write_str("the media source is not open"),
            Self::NotSupported(mime) => write!(f, "{mime} cannot be played"),
            Self::QuotaExceeded => f.write_str("the source buffer is full"),
            Self::Media(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AppendError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::DemuxError;

    const OPUS: &str = "audio/mp4; codecs=\"opus\"";

    fn frame(start: f64, duration: f64, mark: u8) -> CodedFrame {
        let config = crate::DecoderConfig {
            codec: symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS,
            sample_rate: 48_000,
            channels: 2,
            description: Box::default(),
        };
        CodedFrame {
            start: Ticks::from_seconds(start),
            duration: Ticks::from_seconds(duration),
            data: vec![mark; 10].into(),
            config: Arc::new(config),
        }
    }

    /// Sends out frames of 20 ms, one for each byte, from the time in the first.
    struct Fake;

    impl Demux for Fake {
        fn append(&mut self, bytes: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
            let start = f64::from(bytes[0]);
            frames.extend(bytes[1..].iter().enumerate().map(|(i, &mark)| frame(start + i as f64 * 0.02, 0.02, mark)));
            Ok(())
        }
        fn reset(&mut self) {}
    }

    fn open() -> (MediaSource, SourceBuffer) {
        let source = MediaSource::new();
        assert_eq!(source.add_source_buffer(OPUS).err(), Some(AppendError::NotOpen));
        source.attach(|| {});
        let mut buffer = source.add_source_buffer(OPUS).unwrap();
        buffer.demuxer = Box::new(Fake);
        (source, buffer)
    }

    fn read(source: &MediaSource, from: f64) -> (Vec<u8>, bool) {
        let mut cursor = Cursor::At(Ticks::from_seconds(from));
        let mut marks = Vec::new();
        loop {
            match source.next(&cursor) {
                Next::Frame(frame) => {
                    marks.push(frame.data[0]);
                    cursor = Cursor::After(frame);
                }
                Next::Wait => return (marks, false),
                Next::End => return (marks, true),
            }
        }
    }

    #[test]
    fn frames_read_in_order_whatever_the_order_of_appends() {
        let (source, mut buffer) = open();
        buffer.append(&[&[1][..], &[2; 50]].concat()).unwrap();
        assert_eq!(read(&source, 0.0), (vec![], false));
        buffer.append(&[&[0][..], &[1; 50]].concat()).unwrap();
        assert_eq!(source.buffered().as_slice(), [(0.0, 2.0)]);
        assert_eq!(read(&source, 0.0).0.len(), 100);
        source.end_of_stream();
        assert_eq!(source.duration(), Some(2.0));
        // Reading from the middle starts a little earlier, for the decoder.
        let (marks, ended) = read(&source, 1.5);
        assert!(ended && marks.len() > 25 && marks.len() <= 31, "{}", marks.len());
        assert_eq!(read(&source, 2.0), (vec![], true));
    }

    #[test]
    fn a_new_append_replaces_what_it_covers() {
        let (source, mut buffer) = open();
        buffer.append(&[&[0][..], &[1; 100]].concat()).unwrap();
        buffer.append(&[&[1][..], &[2; 25]].concat()).unwrap();
        let (marks, _) = read(&source, 0.0);
        assert_eq!(marks.len(), 100);
        assert_eq!((marks[49], marks[50], marks[74], marks[75]), (1, 2, 2, 1));
        buffer.remove(0.5, 1.0);
        assert_eq!(source.buffered().as_slice(), [(0.0, 0.5), (1.0, 2.0)]);
    }

    #[test]
    fn sequences_ignore_timestamps() {
        let (source, mut buffer) = open();
        buffer.set_mode(AppendMode::Sequence);
        buffer.set_timestamp_offset(0.0);
        buffer.append(&[&[9][..], &[1; 50]].concat()).unwrap();
        buffer.set_timestamp_offset(1.0);
        buffer.append(&[&[3][..], &[1; 50]].concat()).unwrap();
        assert_eq!(source.buffered().as_slice(), [(0.0, 2.0)]);
    }

    #[test]
    fn played_media_makes_room() {
        let (source, mut buffer) = open();
        buffer.set_quota(1100);
        buffer.append(&[&[0][..], &[1; 100]].concat()).unwrap();
        assert_eq!(buffer.append(&[2; 101]), Err(AppendError::QuotaExceeded));
        read(&source, 1.9);
        assert_eq!(buffer.append(&[2; 101]), Ok(()));
        assert!(source.buffered().as_slice()[0].0 > 0.5);
    }
}
