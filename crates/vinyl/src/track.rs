use std::{collections::HashMap, sync::Arc};

use crate::{
    abr::{self, Situation},
    bandwidth::Bandwidth,
    dash,
    fetch::{FetchError, Pending, Request},
    hls,
    options::{Options, TrackKind, TrackOptions},
    timeline::{AFFORDANCE, Index, Segment, Timeline, segment_at},
};

/// Names something that a track fetches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum What {
    /// The manifest, or the whole file.
    Main,
    /// The list of segments of an encoding.
    Index {
        period: usize,
        encoding: usize,
    },
    Initialization(Request),
    Segment(Place),
}

/// Names a segment in a timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub period: usize,
    pub encoding: usize,
    pub segment: usize,
}

#[derive(Default)]
enum Cell {
    #[default]
    Idle,
    /// Holds the request open.
    Loading {
        _request: Pending,
        urgent: bool,
    },
    Ready(Arc<[u8]>),
    Failed {
        error: FetchError,
        urgent: bool,
    },
}

struct Slot {
    start: f64,
    end: f64,
    place: Place,
    cell: Cell,
}

/// A track with everything that is fetched of it.
pub(crate) struct Track {
    pub id: u64,
    pub options: TrackOptions,
    main: Cell,
    pub timeline: Option<Timeline>,
    indexes: HashMap<(usize, usize), Cell>,
    initializations: HashMap<Request, Cell>,
    /// In the order in which they play.
    slots: Vec<Slot>,
}

/// Whether something can be had.
pub(crate) enum Need<T> {
    Ready(T),
    Loading,
    /// The track is over by then.
    End,
    Failed(FetchError),
}

/// Starts fetching for a track.
pub(crate) type Start<'a> = &'a mut dyn FnMut(What, Request) -> Pending;

/// What a segment is needed for.
#[derive(Clone, Copy)]
pub(crate) struct Wish {
    /// The track plays, instead of waiting for its turn.
    pub active: bool,
    /// It is about to be heard.
    pub urgent: bool,
}

/// A segment to append.
pub(crate) struct Loaded {
    pub place: Place,
    pub initialization: Option<Arc<[u8]>>,
    pub data: Arc<[u8]>,
}

impl Cell {
    /// Fetches it if it is not there. What failed while it was fetched ahead gets another try when
    /// it is urgent, because the network may be back.
    fn need(&mut self, urgent: bool, start: impl FnOnce() -> Pending) -> Need<Arc<[u8]>> {
        match self {
            Self::Ready(data) => return Need::Ready(data.clone()),
            Self::Loading { .. } => return Need::Loading,
            Self::Failed { error, urgent: final_ } if *final_ || !urgent => return Need::Failed(error.clone()),
            Self::Idle | Self::Failed { .. } => {}
        }
        *self = Self::Loading { _request: start(), urgent };
        Need::Loading
    }

    fn finish(&mut self, result: Result<Vec<u8>, FetchError>) {
        let urgent = matches!(self, Self::Loading { urgent: true, .. });
        *self = match result {
            Ok(data) => Self::Ready(data.into()),
            Err(error) => Self::Failed { error, urgent },
        };
    }
}

impl Track {
    pub fn new(id: u64, options: TrackOptions) -> Self {
        Self {
            id,
            options,
            main: Cell::Idle,
            timeline: None,
            indexes: HashMap::new(),
            initializations: HashMap::new(),
            slots: Vec::new(),
        }
    }

    pub fn segment(&self, place: Place) -> Option<&Segment> {
        match &self.timeline.as_ref()?.periods.get(place.period)?.encodings.get(place.encoding)?.index {
            Index::Known(segments) => segments.get(place.segment),
            Index::Remote { .. } => None,
        }
    }

    /// Fetches the manifest or the whole file.
    pub fn need_main(&mut self, urgent: bool, start: Start) -> Need<Arc<[u8]>> {
        let request = Request { uri: self.options.uri.clone(), range: None };
        self.main.need(urgent, || start(What::Main, request))
    }

    /// Takes what was fetched.
    pub fn finish(&mut self, what: &What, result: Result<Vec<u8>, FetchError>) {
        match what {
            What::Main => {
                let result = result.and_then(|data| {
                    if self.options.kind != TrackKind::File {
                        let timeline = self.read_manifest(&data);
                        self.timeline = Some(timeline.map_err(FetchError::permanent)?);
                    }
                    Ok(data)
                });
                self.main.finish(result);
            }
            What::Index { period, encoding } => {
                let result = result.and_then(|data| {
                    self.read_index(*period, *encoding, &data).map_err(FetchError::permanent)?;
                    Ok(Vec::new())
                });
                self.indexes.entry((*period, *encoding)).or_default().finish(result);
            }
            What::Initialization(request) => {
                self.initializations.entry(request.clone()).or_default().finish(result);
            }
            What::Segment(place) => {
                if let Some(slot) = self.slots.iter_mut().find(|slot| slot.place == *place) {
                    slot.cell.finish(result);
                }
            }
        }
    }

    fn read_manifest(&self, data: &[u8]) -> Result<Timeline, String> {
        let text = std::str::from_utf8(data).map_err(|error| error.to_string())?;
        let uri = &self.options.uri;
        let timeline = match self.options.kind {
            TrackKind::Hls => hls::timeline(uri, &vinyl_hls_parser::parse(text).map_err(|error| error.to_string())?)?,
            _ => dash::timeline(uri, &vinyl_mpd_parser::parse(text).map_err(|error| error.to_string())?)?,
        };
        if timeline.periods.iter().all(|period| period.encodings.is_empty()) {
            return Err(format!("{uri} has no sound that can be played"));
        }
        Ok(timeline)
    }

    fn read_index(&mut self, period: usize, encoding: usize, data: &[u8]) -> Result<(), String> {
        let kind = self.options.kind;
        let timeline = self.timeline.as_mut().ok_or("the manifest is gone")?;
        let encoding = &mut timeline.periods[period].encodings[encoding];
        let Index::Remote { parse, .. } = &encoding.index else { return Ok(()) };
        let segments = parse(data)?;
        if kind == TrackKind::Hls {
            encoding.quality.mime = hls::mime(&segments, encoding.quality.codecs.as_deref());
            timeline.duration = timeline.duration.or(segments.last().map(|segment| segment.end));
        }
        encoding.index = Index::Known(segments);
        Ok(())
    }

    fn slot_at(&self, time: f64) -> Option<usize> {
        let next = self.slots.partition_point(|slot| slot.end <= time);
        self.slots.get(next).filter(|slot| slot.start <= time + AFFORDANCE).map(|_| next)
    }

    /// How many seconds are there from `time` on.
    pub fn fetched(&self, time: f64) -> f64 {
        let mut end = time;
        while let Some(slot) = self.slot_at(end).map(|i| &self.slots[i])
            && matches!(slot.cell, Cell::Ready(_))
        {
            end = slot.end;
        }
        end - time
    }

    /// Gets the segment that plays at `time`.
    pub fn need(
        &mut self,
        time: f64,
        wish: Wish,
        options: &Options,
        network: &Bandwidth,
        start: Start,
    ) -> Need<Loaded> {
        if self.timeline.is_none() {
            return match self.need_main(wish.urgent, start) {
                Need::Failed(error) => Need::Failed(error),
                _ => Need::Loading,
            };
        }
        let slot = match self.slot_at(time) {
            Some(slot) => slot,
            None => match self.create_slot(time, wish, options, network, start) {
                Need::Ready(slot) => slot,
                Need::Loading => return Need::Loading,
                Need::End => return Need::End,
                Need::Failed(error) => return Need::Failed(error),
            },
        };
        let place = self.slots[slot].place;
        let Some(segment) = self.segment(place).cloned() else { return Need::Loading };
        let initialization = segment.initialization.map(|request| {
            let cell = self.initializations.entry(request.clone()).or_default();
            cell.need(wish.urgent, || start(What::Initialization(request.clone()), request))
        });
        let data = self.slots[slot].cell.need(wish.urgent, || start(What::Segment(place), segment.media));
        match (initialization, data) {
            (Some(Need::Failed(error)), _) | (_, Need::Failed(error)) => Need::Failed(error),
            (None, Need::Ready(data)) => Need::Ready(Loaded { place, initialization: None, data }),
            (Some(Need::Ready(initialization)), Need::Ready(data)) => {
                Need::Ready(Loaded { place, initialization: Some(initialization), data })
            }
            _ => Need::Loading,
        }
    }

    /// Chooses a quality for the segment at `time`.
    fn create_slot(
        &mut self,
        time: f64,
        wish: Wish,
        options: &Options,
        network: &Bandwidth,
        start: Start,
    ) -> Need<usize> {
        let before = self.slots.partition_point(|slot| slot.end <= time);
        let previous = before.checked_sub(1).map(|i| self.slots[i].place);
        let fetched = self.fetched(time);
        let timeline = self.timeline.as_mut().expect("the timeline was needed first");
        let mut time = time;
        loop {
            let Some((period_index, period)) = timeline.period_at(time) else { return Need::End };
            let qualities: Vec<_> = period.encodings.iter().map(|encoding| &encoding.quality).collect();
            if qualities.is_empty() {
                time = period.end;
                continue;
            }
            let previous = previous
                .and_then(|place| timeline.periods[place.period].encodings.get(place.encoding))
                .map(|encoding| encoding.quality.id.as_str());
            let situation = Situation { fetched, previous, active: wish.active };
            let encoding = abr::select(&options.abr, &qualities, network, &situation);
            let segments = match &period.encodings[encoding].index {
                Index::Known(segments) => segments,
                Index::Remote { request, .. } => {
                    let what = What::Index { period: period_index, encoding };
                    let cell = self.indexes.entry((period_index, encoding)).or_default();
                    return match cell.need(wish.urgent, || start(what, request.clone())) {
                        Need::Failed(error) => Need::Failed(error),
                        _ => Need::Loading,
                    };
                }
            };
            let Some(segment) = segment_at(segments, time) else {
                // The rest of the period is silent.
                time = period.end;
                if time.is_infinite() {
                    return Need::End;
                }
                continue;
            };
            let place = Place { period: period_index, encoding, segment };
            let Segment { start, end, .. } = segments[segment];
            let slot = self.slots.partition_point(|slot| slot.end <= start);
            if self.slots.get(slot).is_some_and(|slot| slot.place == place) {
                return Need::Ready(slot);
            }
            self.slots.insert(slot, Slot { start, end, place, cell: Cell::Idle });
            return Need::Ready(slot);
        }
    }

    /// Forgets failures, so that they are tried again.
    pub fn retry(&mut self) {
        let cells = [&mut self.main].into_iter();
        let cells = cells.chain(self.indexes.values_mut()).chain(self.initializations.values_mut());
        for cell in cells.chain(self.slots.iter_mut().map(|slot| &mut slot.cell)) {
            if matches!(cell, Cell::Failed { .. }) {
                *cell = Cell::Idle;
            }
        }
    }

    /// Drops the segments that touch none of these stretches.
    pub fn sweep(&mut self, keep: &[(f64, f64)]) {
        self.slots.retain(|slot| keep.iter().any(|(start, end)| slot.start < *end && slot.end > *start));
    }

    /// Drops every segment.
    pub fn clear(&mut self) {
        self.slots.clear();
    }
}
