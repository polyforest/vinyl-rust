use std::collections::VecDeque;

use vinyl_mse::{AppendError, AppendMode, MediaSource, SourceBuffer};

use crate::{
    fetch::Request,
    timeline::{Placement, Quality, Segment},
    track::Loaded,
};

/// How many seconds to have in the source buffer.
pub(crate) const MIN_BUFFER: f64 = 4.0;

/// Moves segments of the track that plays into its media source.
pub(crate) struct Buffering {
    pub source: MediaSource,
    buffer: Option<SourceBuffer>,
    initialization: Option<Request>,
    quality: Option<Quality>,
    /// The stretch of the segment appended last.
    tail: Option<(f64, f64)>,
    /// Which quality plays when.
    appended: VecDeque<(f64, f64, Quality)>,
}

impl Buffering {
    pub fn new() -> Self {
        Self {
            source: MediaSource::new(),
            buffer: None,
            initialization: None,
            quality: None,
            tail: None,
            appended: VecDeque::new(),
        }
    }

    /// The time from which more is needed, when the element is about to read at `wanted`. `None`
    /// if there is enough.
    pub fn missing(&mut self, wanted: f64) -> Option<f64> {
        let buffered = self.source.buffered().at(wanted);
        let end = buffered.map_or(wanted, |(_, end)| end);
        if end - wanted > MIN_BUFFER {
            return None;
        }
        // The manifest's times and those in the media differ a little. Going by the last segment
        // keeps from taking it twice.
        match self.tail {
            Some((start, tail)) if start <= end + 0.5 && tail >= end - 0.5 && wanted >= start - MIN_BUFFER => {
                Some(tail.max(wanted))
            }
            _ => {
                self.tail = None;
                Some(end)
            }
        }
    }

    pub fn append(&mut self, segment: &Segment, quality: &Quality, loaded: &Loaded) -> Result<(), AppendError> {
        let changed = self.quality.as_ref().is_none_or(|current| current.mime != quality.mime);
        let buffer = match &mut self.buffer {
            Some(buffer) => {
                if changed {
                    buffer.change_type(&quality.mime)?;
                    self.initialization = None;
                }
                buffer
            }
            None => self.buffer.insert(self.source.add_source_buffer(&quality.mime)?),
        };
        if let Some(initialization) = &loaded.initialization
            && self.initialization != segment.initialization
        {
            buffer.append(initialization)?;
            self.initialization.clone_from(&segment.initialization);
        }
        match segment.placement {
            Placement::Offset(offset) => {
                buffer.set_mode(AppendMode::Segments);
                buffer.set_timestamp_offset(offset);
            }
            Placement::Follow { discontinuity } => {
                buffer.set_mode(AppendMode::Sequence);
                match self.tail {
                    None => buffer.set_timestamp_offset(segment.start),
                    Some((_, end)) if discontinuity => buffer.set_timestamp_offset(end),
                    Some(_) => {}
                }
            }
        }
        if let Err(error) = buffer.append(&loaded.data) {
            buffer.abort();
            return Err(error);
        }
        self.quality = Some(quality.clone());
        self.tail = Some((segment.start, segment.end));
        self.appended.push_back((segment.start, segment.end, quality.clone()));
        if self.appended.len() > 64 {
            self.appended.pop_front();
        }
        Ok(())
    }

    /// The quality of what plays at a time.
    pub fn quality_at(&self, time: f64) -> Option<&Quality> {
        let playing = self.appended.iter().rev().find(|(start, end, _)| time >= *start && time < *end);
        playing.map(|(_, _, quality)| quality)
    }
}
