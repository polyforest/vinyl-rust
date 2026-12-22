use std::sync::Arc;

use crate::fetch::Request;

/// One of the encodings that a track comes in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Quality {
    pub id: String,
    /// Bits a second.
    pub bandwidth: u64,
    pub codecs: Option<String>,
    pub sample_rate: Option<u32>,
    /// With the codecs, as media sources want it.
    pub mime: String,
    /// Playback only changes between qualities of the same group.
    pub(crate) group: usize,
}

/// What a manifest says, in the form that playback needs.
pub(crate) struct Timeline {
    pub periods: Vec<Period>,
    /// In seconds. Known later for HLS.
    pub duration: Option<f64>,
}

pub(crate) struct Period {
    pub start: f64,
    pub end: f64,
    /// From the best to the worst.
    pub encodings: Vec<Encoding>,
}

pub(crate) struct Encoding {
    pub quality: Quality,
    pub index: Index,
}

/// Reads a list of segments.
pub(crate) type Parse = Arc<dyn Fn(&[u8]) -> Result<Vec<Segment>, String> + Send + Sync>;

/// Where the segments of an encoding are.
pub(crate) enum Index {
    Known(Vec<Segment>),
    /// Written in a file of its own.
    Remote {
        request: Request,
        parse: Parse,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Segment {
    /// In seconds from the start of the presentation.
    pub start: f64,
    pub end: f64,
    pub media: Request,
    pub initialization: Option<Request>,
    pub placement: Placement,
}

/// How the timestamps inside a segment relate to the presentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Placement {
    /// Add this many seconds.
    Offset(f64),
    /// Nothing is known but that a segment follows the one before, unless it starts anew.
    Follow { discontinuity: bool },
}

/// Segments that are this close to a time count as holding it, because manifests round.
pub(crate) const AFFORDANCE: f64 = 0.2;

impl Timeline {
    /// The period that plays at a time, with its number.
    pub fn period_at(&self, time: f64) -> Option<(usize, &Period)> {
        self.periods.iter().enumerate().rev().find(|(_, period)| time >= period.start && time < period.end)
    }
}

/// The segment to play from `time`: the one that holds it, or that starts right after.
pub(crate) fn segment_at(segments: &[Segment], time: f64) -> Option<usize> {
    let next = segments.partition_point(|segment| segment.end <= time);
    let segment = segments.get(next)?;
    // What is left of this segment is not worth fetching if the next follows at once.
    let after = segments.get(next + 1).filter(|after| after.start <= time + AFFORDANCE && after.start - time < 0.01);
    if after.is_some() {
        return Some(next + 1);
    }
    (segment.start <= time + AFFORDANCE).then_some(next)
}
