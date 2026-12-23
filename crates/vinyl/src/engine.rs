use std::{
    collections::VecDeque,
    fs::File,
    io::Cursor,
    sync::{Arc, mpsc},
};

use vinyl_media::{MediaElement, MediaEvent};
use vinyl_mse::{AppendError, ReadyState};
use vinyl_util::{Bell, uri};

use crate::{
    bandwidth::Bandwidth,
    buffering::Buffering,
    fetch::{Fetched, Fetcher, Pending, Request},
    options::{Options, TrackKind, TrackOptions},
    player::PlayerEvent,
    timeline::Quality,
    track::{Need, Track, What, Wish},
};

/// Everything behind a player. It is only ever used by one thread at a time, and never waits.
pub(crate) struct Engine {
    pub options: Options,
    pub element: Arc<MediaElement>,
    pub volume: f32,
    pub queue: VecDeque<TrackOptions>,
    pub current: Option<Current>,
    fetching: Fetching,
    fetched: mpsc::Receiver<(u64, What, Fetched)>,
    media: mpsc::Receiver<MediaEvent>,
    events: mpsc::Sender<PlayerEvent>,
    network: Bandwidth,
    /// The one used last comes last.
    tracks: Vec<Track>,
    next_id: u64,
}

struct Fetching {
    fetcher: Fetcher,
    done: mpsc::Sender<(u64, What, Fetched)>,
    /// Has what is done looked at.
    bell: Bell,
}

/// The track that plays.
pub(crate) struct Current {
    pub options: TrackOptions,
    id: u64,
    media: Media,
    quality: Option<Quality>,
    failed: bool,
}

enum Media {
    Segments(Box<Buffering>),
    /// A file that is not there yet.
    Coming,
    File,
}

impl Fetching {
    fn start(&self, track: u64, urgent: bool, what: What, request: Request) -> Pending {
        let (done, bell) = (self.done.clone(), self.bell.clone());
        self.fetcher.start(request, urgent, move |fetched| {
            // The player may be gone by now.
            let _ = done.send((track, what, fetched));
            bell.ring();
        })
    }
}

impl Engine {
    pub fn new(
        options: Options,
        element: Arc<MediaElement>,
        fetcher: Fetcher,
        bell: Bell,
        media: mpsc::Receiver<MediaEvent>,
        events: mpsc::Sender<PlayerEvent>,
    ) -> Self {
        let (done, fetched) = mpsc::channel();
        Self {
            options,
            element,
            volume: 1.0,
            queue: VecDeque::new(),
            current: None,
            fetching: Fetching { fetcher, done, bell },
            fetched,
            media,
            events,
            network: Bandwidth::default(),
            tracks: Vec::new(),
            next_id: 0,
        }
    }

    fn emit(&self, event: PlayerEvent) {
        // Nobody may be listening.
        let _ = self.events.send(event);
    }

    /// The position of a track, which becomes the one used last.
    fn track(&mut self, options: &TrackOptions) -> usize {
        let track = match self.tracks.iter().position(|track| track.options.uri == options.uri) {
            Some(i) => {
                let mut track = self.tracks.remove(i);
                track.options = options.clone();
                track
            }
            None => {
                self.next_id += 1;
                Track::new(self.next_id, options.clone())
            }
        };
        self.tracks.push(track);
        self.tracks.len() - 1
    }

    /// Prepares tracks without queueing them.
    pub fn preload(&mut self, tracks: &[TrackOptions]) {
        for options in tracks {
            self.track(options);
        }
        self.options.prefetch.cached_tracks = self.options.prefetch.cached_tracks.max(tracks.len());
    }

    /// Plays a track, or none.
    pub fn set_current(&mut self, options: Option<TrackOptions>) {
        if let Some(previous) = self.current.take() {
            self.emit(PlayerEvent::TrackDeactivated(previous.options.uri));
        }
        let Some(options) = options else {
            self.element.clear();
            return;
        };
        let i = self.track(&options);
        self.tracks[i].retry();
        let id = self.tracks[i].id;
        let media = if options.kind == TrackKind::File {
            match uri::to_path(&options.uri).map(File::open) {
                Some(Ok(file)) => {
                    self.element.set_file(file);
                    Media::File
                }
                // Anything else, also a missing file, is up to the fetcher.
                _ => {
                    self.element.clear();
                    Media::Coming
                }
            }
        } else {
            let buffering = Buffering::new();
            self.element.set_source(&buffering.source);
            Media::Segments(buffering.into())
        };
        if options.start_time > 0.0 && !matches!(media, Media::Coming) {
            self.element.seek(options.start_time);
        }
        self.emit(PlayerEvent::TrackActivated(options.uri.clone()));
        self.current = Some(Current { options, id, media, quality: None, failed: false });
        self.refresh_volume();
    }

    pub fn set_queue(&mut self, queue: impl Into<VecDeque<TrackOptions>>) {
        self.queue = queue.into();
        self.emit(PlayerEvent::QueueChange);
    }

    /// Goes to the next track in the queue, or stops after the last.
    pub fn next(&mut self) {
        let plays = self.element.ended() || !self.element.paused();
        let next = self.queue.pop_front();
        let changed = next.is_some();
        self.set_current(next);
        if plays && self.current.is_some() {
            self.element.play();
        }
        if changed {
            self.emit(PlayerEvent::QueueChange);
        }
    }

    pub fn refresh_volume(&self) {
        let lufs = self.current.as_ref().and_then(|current| current.options.lufs);
        self.element.set_volume(self.volume * self.options.loudness.gain(lufs) as f32);
    }

    /// Tries again after an error.
    pub fn reset(&mut self) {
        self.tracks.iter_mut().for_each(Track::retry);
        if let Some(current) = self.current.as_mut().filter(|current| current.failed) {
            let options = TrackOptions { start_time: self.element.current_time(), ..current.options.clone() };
            self.set_current(Some(options));
        }
    }

    /// Drops everything that was fetched ahead.
    pub fn clear_prefetch(&mut self) {
        self.tracks.iter_mut().for_each(Track::clear);
    }

    /// Catches up with what happened. Returns whether time alone may bring more work.
    pub fn step(&mut self) -> bool {
        while let Ok(event) = self.media.try_recv() {
            self.on_media(event);
        }
        while let Ok((id, what, fetched)) = self.fetched.try_recv() {
            if fetched.transfer.bytes > 0 && matches!(what, What::Segment(_)) {
                self.network.add(fetched.transfer);
            }
            if let Some(track) = self.tracks.iter_mut().find(|track| track.id == id) {
                if let Err(error) = &fetched.result {
                    log::warn!("could not fetch {what:?} of {}: {error}", track.options.uri);
                }
                track.finish(&what, fetched.result);
            }
        }
        self.buffer();
        self.report_quality();
        self.prefetch();
        self.current.is_some() && !self.element.paused()
    }

    fn on_media(&mut self, event: MediaEvent) {
        match event {
            // By now something else may play.
            MediaEvent::Ended if self.element.ended() => {
                let Some(current) = &self.current else { return };
                self.emit(PlayerEvent::TrackEnded(current.options.uri.clone()));
                if self.queue.is_empty() {
                    self.emit(PlayerEvent::QueueEnded);
                } else {
                    self.next();
                }
            }
            MediaEvent::Error(error) => self.fail(error.to_string()),
            MediaEvent::Play => self.emit(PlayerEvent::Play),
            MediaEvent::Playing => self.emit(PlayerEvent::Playing),
            MediaEvent::Pause => self.emit(PlayerEvent::Pause),
            MediaEvent::Waiting => self.emit(PlayerEvent::Waiting),
            MediaEvent::Seeked => self.emit(PlayerEvent::Seeked),
            MediaEvent::TimeUpdate => self.emit(PlayerEvent::TimeUpdate),
            MediaEvent::Looped => self.emit(PlayerEvent::Looped),
            _ => {}
        }
    }

    fn fail(&mut self, message: String) {
        let Some(current) = &mut self.current else { return };
        if std::mem::replace(&mut current.failed, true) {
            return;
        }
        let uri = current.options.uri.clone();
        log::error!("{uri} cannot play: {message}");
        self.emit(PlayerEvent::Error { uri, message });
    }

    /// Gives the element what it is about to play.
    fn buffer(&mut self) {
        let Some(current) = self.current.as_mut().filter(|current| !current.failed) else { return };
        let Some(track) = self.tracks.iter_mut().find(|track| track.id == current.id) else { return };
        let fetching = &self.fetching;
        let id = current.id;
        let start = &mut |what, request| fetching.start(id, true, what, request);
        let failure = match &mut current.media {
            Media::File => return,
            Media::Coming => match track.need_main(true, start) {
                Need::Ready(data) => {
                    self.element.set_file(Cursor::new(data));
                    self.element.seek(current.options.start_time);
                    current.media = Media::File;
                    return;
                }
                Need::Failed(error) => error.to_string(),
                Need::Loading | Need::End => return,
            },
            Media::Segments(buffering) => loop {
                let wanted = self.element.wanted_time();
                let Some(time) = buffering.missing(wanted) else { return };
                let need = track.need(time, Wish { active: true, urgent: true }, &self.options, &self.network, start);
                if let Some(duration) = track.timeline.as_ref().and_then(|timeline| timeline.duration)
                    && buffering.source.duration().is_none()
                {
                    buffering.source.set_duration(duration);
                }
                let loaded = match need {
                    Need::Ready(loaded) => loaded,
                    Need::Loading => return,
                    Need::End => {
                        if buffering.source.ready_state() == ReadyState::Open {
                            buffering.source.end_of_stream();
                        }
                        return;
                    }
                    Need::Failed(error) => break error.to_string(),
                };
                let Some(segment) = track.segment(loaded.place) else { return };
                let period = track.timeline.as_ref().map(|timeline| &timeline.periods[loaded.place.period]);
                let Some(period) = period else { return };
                let quality = &period.encodings[loaded.place.encoding].quality;
                match buffering.append(segment, quality, &loaded) {
                    Ok(()) => {}
                    // There will be room once more has played.
                    Err(AppendError::QuotaExceeded) => return,
                    Err(error) => break error.to_string(),
                }
            },
        };
        self.fail(failure);
    }

    fn report_quality(&mut self) {
        let Some(Current { media: Media::Segments(buffering), quality, .. }) = &mut self.current else { return };
        if let Some(playing) = buffering.quality_at(self.element.current_time())
            && quality.as_ref() != Some(playing)
        {
            *quality = Some(playing.clone());
            let event = PlayerEvent::QualityChange(playing.clone());
            self.emit(event);
        }
    }

    pub fn quality(&self) -> Option<Quality> {
        self.current.as_ref()?.quality.clone()
    }

    /// Fetches ahead: first what plays, then what follows, then the rest.
    fn prefetch(&mut self) {
        let prefetch = &self.options.prefetch;
        let current = self.current.as_ref().map(|current| current.id);
        let queued = self.queue.iter().take(prefetch.tracks).cloned().collect::<Vec<_>>();
        for options in queued.iter().rev() {
            if !self.tracks.iter().any(|track| track.options.uri == options.uri) {
                self.track(options);
            }
        }
        let prefetch = &self.options.prefetch;
        let needed =
            |track: &Track| Some(track.id) == current || queued.iter().any(|options| options.uri == track.options.uri);
        let spare = self.tracks.iter().filter(|track| !needed(track)).count();
        let mut excess = spare.saturating_sub(prefetch.cached_tracks);
        self.tracks.retain(|track| {
            let drop = excess > 0 && !needed(track);
            excess -= usize::from(drop);
            !drop
        });

        let rank = |track: &Track| {
            if Some(track.id) == current {
                return 0;
            }
            let place = queued.iter().position(|options| options.uri == track.options.uri);
            place.map_or(usize::MAX, |place| place + 1)
        };
        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        order.sort_by_key(|&i| rank(&self.tracks[i]));
        for i in order {
            let track = &mut self.tracks[i];
            let active = Some(track.id) == current;
            let id = track.id;
            let fetching = &self.fetching;
            let start = &mut |what, request| fetching.start(id, false, what, request);
            if track.options.kind == TrackKind::File {
                // Files on disk are quick enough to open.
                if uri::to_path(&track.options.uri).is_none() {
                    track.need_main(false, start);
                }
                continue;
            }
            let begin = track.options.start_time;
            let mut keep = vec![(begin, begin + prefetch.inactive)];
            let mut wanted = keep.clone();
            if active {
                let time = self.element.wanted_time();
                wanted = vec![(time, time + prefetch.active)];
                let duration = track.timeline.as_ref().and_then(|timeline| timeline.duration);
                // It goes on from the start without a gap only if that is there by then.
                if self.element.looping() && duration.is_some_and(|end| end < time + prefetch.active) {
                    wanted.push((0.0, prefetch.inactive));
                }
                let played = self.element.current_time();
                keep.push((played - prefetch.retain, played + prefetch.active));
                keep.extend(&wanted);
            }
            track.sweep(&keep);
            for (mut time, until) in wanted {
                while time < until {
                    match track.need(time, Wish { active, urgent: false }, &self.options, &self.network, start) {
                        Need::Ready(_) => {
                            let fetched = track.fetched(time);
                            if fetched <= 0.0 {
                                break;
                            }
                            time += fetched;
                        }
                        _ => break,
                    }
                }
            }
        }
    }
}
