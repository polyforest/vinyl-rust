use std::{collections::BTreeMap, sync::Arc};

use vinyl_util::{Ranges, Ticks};

use crate::frame::CodedFrame;

/// Frames in the order in which they play.
#[derive(Default)]
pub struct TrackBuffer {
    frames: BTreeMap<Ticks, Arc<CodedFrame>>,
    bytes: usize,
}

impl TrackBuffer {
    /// Frames further apart than this are not continuous.
    pub fn gap() -> Ticks {
        Ticks::from_seconds(0.05)
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Adds a frame; it replaces what it covers.
    pub fn insert(&mut self, frame: CodedFrame) {
        if let Some((_, before)) = self.frames.range(..frame.start).next_back()
            && before.end() > frame.start
        {
            // The older frame gives way in the middle.
            let cut = CodedFrame { duration: frame.start - before.start, ..(**before).clone() };
            self.frames.insert(cut.start, Arc::new(cut));
        }
        self.remove(frame.start, frame.end());
        self.bytes += frame.data.len();
        self.frames.insert(frame.start, Arc::new(frame));
    }

    /// Drops the frames that start in a stretch.
    pub fn remove(&mut self, start: Ticks, end: Ticks) {
        if start >= end {
            return;
        }
        while let Some((&at, _)) = self.frames.range(start..end).next() {
            if let Some(frame) = self.frames.remove(&at) {
                self.bytes -= frame.data.len();
            }
        }
    }

    pub fn buffered(&self) -> Ranges {
        let mut ranges = Ranges::new();
        let mut frames = self.frames.values();
        let Some(first) = frames.next() else { return ranges };
        let (mut start, mut end) = (first.start, first.end());
        for frame in frames {
            if frame.start > end + Self::gap() {
                ranges.add(start.max(Ticks::ZERO).seconds(), end.seconds());
                start = frame.start;
            }
            end = end.max(frame.end());
        }
        ranges.add(start.max(Ticks::ZERO).seconds(), end.seconds());
        ranges
    }

    /// The frame to decode first so that sound is right from `time` on: some way before it, because
    /// decoders need a few frames to settle.
    pub fn frame_for(&self, time: Ticks) -> Option<Arc<CodedFrame>> {
        let under = self.frames.range(..=time).next_back().filter(|(_, frame)| frame.end() > time);
        let next = || self.frames.range(time..).next().filter(|(start, _)| **start <= time + Self::gap());
        let (_, mut first) = under.or_else(next)?;
        let settle = time - Ticks::from_seconds(0.1);
        for (_, before) in self.frames.range(..first.start).rev() {
            if before.start < settle || before.end() + Self::gap() < first.start {
                break;
            }
            first = before;
        }
        Some(first.clone())
    }

    /// The frame that continues after another.
    pub fn frame_after(&self, last: &CodedFrame) -> Option<Arc<CodedFrame>> {
        let after = (std::ops::Bound::Excluded(last.start), std::ops::Bound::Unbounded);
        let (_, next) = self.frames.range(after).next()?;
        (next.start <= last.end() + Self::gap()).then(|| next.clone())
    }

    pub fn end(&self) -> Option<Ticks> {
        self.frames.values().next_back().map(|frame| frame.end())
    }
}
