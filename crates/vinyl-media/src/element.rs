use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use rtrb::{Producer, RingBuffer};
use symphonia::core::io;
use vinyl_mse::{Cursor, Decoder, MediaSource, Next, Pcm};
use vinyl_util::{Bell, Ranges, Then, Ticks};
use web_time::{Duration, Instant};

use crate::{
    device::{Device, Frame},
    file::FileReader,
    input::Input,
    resampler::Resampler,
    voice::{Controls, Strip, Voice},
};

/// How much sound is decoded ahead of the device.
const AHEAD_SECONDS: f64 = 0.5;
/// How much has to be there to start, or to go on after running dry.
const START_SECONDS: f64 = 0.1;
/// How often playback is looked after.
const TICK: Duration = Duration::from_millis(50);
const TIME_UPDATE: Duration = Duration::from_millis(250);
/// A few broken frames are skipped. More mean that the media cannot be played.
const BROKEN_FRAMES: u32 = 16;

/// What an element reports, named as in the browser.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaEvent {
    /// The media was taken away or replaced.
    Emptied,
    LoadedMetadata,
    CanPlay,
    Play,
    /// Sound comes out, after `Play` or `Waiting`.
    Playing,
    Pause,
    /// It ran out of data and goes on by itself.
    Waiting,
    Seeking,
    Seeked,
    TimeUpdate,
    /// It started over because it loops.
    Looped,
    Ended,
    Error(MediaError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaError(pub String);

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MediaError {}

/// Plays one piece of media at a time, like the browser's `<audio>`.
///
/// Its methods return at once; a thread of its own reads and decodes.
pub struct MediaElement {
    shared: Arc<Shared>,
    /// Tells its thread that something changed.
    bell: Bell,
    /// Stays open for as long as something may play on it.
    _device: Device,
}

struct Shared {
    state: Mutex<State>,
    controls: Arc<Controls>,
}

enum Load {
    Source(MediaSource),
    File(Box<dyn io::MediaSource>),
    Nothing,
}

struct State {
    load: Option<Load>,
    seek: Option<Ticks>,
    paused: bool,
    looping: bool,
    volume: f32,
    muted: bool,
    speed: f32,
    closed: bool,
    // What the worker finds out.
    duration: Option<f64>,
    ended: bool,
    waiting: bool,
    seeking: bool,
    can_play: bool,
    error: Option<MediaError>,
    buffered: Ranges,
    wanted: f64,
    timeline: Timeline,
}

/// Which media time each frame that goes to the device has.
#[derive(Default)]
struct Timeline {
    played: Arc<AtomicU64>,
    rate: u32,
    marks: VecDeque<Mark>,
}

struct Mark {
    frame: u64,
    time: f64,
    looped: bool,
}

impl Timeline {
    fn time(&self) -> f64 {
        let played = self.played.load(Relaxed);
        let mark = self.marks.iter().rev().find(|mark| mark.frame <= played).or(self.marks.front());
        mark.map_or(0.0, |mark| mark.time + played.saturating_sub(mark.frame) as f64 / f64::from(self.rate.max(1)))
    }

    /// Forgets the marks that are played. Returns whether a loop was among those just passed.
    fn pass(&mut self) -> bool {
        let played = self.played.load(Relaxed);
        let mut looped = false;
        while self.marks.get(1).is_some_and(|next| next.frame <= played) {
            self.marks.pop_front();
            looped |= self.marks[0].looped;
        }
        looped
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            load: None,
            seek: None,
            paused: true,
            looping: false,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            closed: false,
            duration: None,
            ended: false,
            waiting: false,
            seeking: false,
            can_play: false,
            error: None,
            buffered: Ranges::new(),
            wanted: 0.0,
            timeline: Timeline::default(),
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl MediaElement {
    /// `on_event` is called from the element's own thread.
    ///
    /// # Panics
    ///
    /// If the system cannot start a thread.
    pub fn new(device: &Device, on_event: impl Fn(MediaEvent) + Send + 'static) -> Self {
        let controls = Arc::new(Controls::default());
        device.add(Voice::new(controls.clone()));
        let shared = Arc::new(Shared { state: Mutex::default(), controls });
        let working = shared.clone();
        let bell = Bell::default();
        let begin = move || {
            let mut own = Worker::new(working, Box::new(on_event));
            move || own.step()
        };
        bell.attend("media element", begin).expect("a thread can be started");
        Self { shared, bell, _device: device.clone() }
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = change(&mut self.shared.lock());
        self.bell.ring();
        result
    }

    fn load(&self, load: Load) {
        self.change(|state| {
            let kept = State {
                paused: state.paused,
                looping: state.looping,
                volume: state.volume,
                muted: state.muted,
                speed: state.speed,
                ..State::default()
            };
            *state = State { load: Some(load), ..kept };
        });
    }

    /// Plays what is appended to a media source. The source opens before this returns.
    pub fn set_source(&self, source: &MediaSource) {
        let bell = self.bell.clone();
        source.attach(move || bell.ring());
        self.load(Load::Source(source.clone()));
    }

    /// Plays a file, or bytes in memory as an [`std::io::Cursor`].
    pub fn set_file(&self, file: impl io::MediaSource + 'static) {
        self.load(Load::File(Box::new(file)));
    }

    /// Takes the media away.
    pub fn clear(&self) {
        self.load(Load::Nothing);
    }

    /// Plays as soon as there is enough. After the end it starts over.
    pub fn play(&self) {
        self.change(|state| {
            if state.ended && state.seek.is_none() {
                state.seek = Some(Ticks::ZERO);
            }
            state.paused = false;
        });
    }

    pub fn pause(&self) {
        self.change(|state| state.paused = true);
    }

    pub fn paused(&self) -> bool {
        self.shared.lock().paused
    }

    pub fn ended(&self) -> bool {
        self.shared.lock().ended
    }

    /// Moves to a time in seconds.
    pub fn seek(&self, seconds: f64) {
        self.change(|state| {
            let end = state.duration.unwrap_or(f64::MAX);
            state.seek = Some(Ticks::from_seconds(seconds.min(end).max(0.0)));
            state.ended = false;
        });
    }

    pub fn seeking(&self) -> bool {
        let state = self.shared.lock();
        state.seeking || state.seek.is_some()
    }

    /// Where it plays, in seconds.
    pub fn current_time(&self) -> f64 {
        let state = self.shared.lock();
        let time = state.seek.map_or_else(|| state.timeline.time(), Ticks::seconds);
        state.duration.map_or(time, |duration| time.min(duration))
    }

    /// Where it reads next, in seconds: ahead of [`Self::current_time`], and back at the start
    /// when it is about to loop. A media source has to have data here.
    pub fn wanted_time(&self) -> f64 {
        let state = self.shared.lock();
        state.seek.map_or(state.wanted, Ticks::seconds)
    }

    pub fn duration(&self) -> Option<f64> {
        self.shared.lock().duration
    }

    /// Whether it is stopped for lack of data.
    pub fn waiting(&self) -> bool {
        self.shared.lock().waiting
    }

    pub fn can_play(&self) -> bool {
        self.shared.lock().can_play
    }

    pub fn error(&self) -> Option<MediaError> {
        self.shared.lock().error.clone()
    }

    pub fn buffered(&self) -> Ranges {
        self.shared.lock().buffered.clone()
    }

    pub fn looping(&self) -> bool {
        self.shared.lock().looping
    }

    /// Whether to start over at the end, without a gap.
    pub fn set_looping(&self, looping: bool) {
        self.change(|state| state.looping = looping);
    }

    pub fn volume(&self) -> f32 {
        self.shared.lock().volume
    }

    /// From 0 to 1. Changes are smoothed, so it may be set every frame to fade.
    pub fn set_volume(&self, volume: f32) {
        self.set_loudness(|state| state.volume = volume.clamp(0.0, 1.0));
    }

    pub fn muted(&self) -> bool {
        self.shared.lock().muted
    }

    pub fn set_muted(&self, muted: bool) {
        self.set_loudness(|state| state.muted = muted);
    }

    fn set_loudness(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.shared.lock();
        change(&mut state);
        self.shared.controls.set_volume(if state.muted { 0.0 } else { state.volume });
    }

    pub fn playback_rate(&self) -> f32 {
        self.shared.lock().speed
    }

    /// Speeds up or slows down, which changes the pitch too.
    pub fn set_playback_rate(&self, speed: f32) {
        let speed = speed.clamp(0.0625, 16.0);
        self.shared.lock().speed = speed;
        self.shared.controls.set_speed(speed);
    }
}

impl Drop for MediaElement {
    fn drop(&mut self) {
        self.shared.controls.closed.store(true, Relaxed);
        self.change(|state| state.closed = true);
    }
}

struct Worker {
    shared: Arc<Shared>,
    on_event: Box<dyn Fn(MediaEvent) + Send>,
    input: Option<Input>,
    decoder: Decoder,
    track: Option<Track>,
    /// Sound before this is only decoded to prepare for what follows.
    from: Ticks,
    broken: u32,
    was_paused: bool,
    playing: bool,
    has_metadata: bool,
    time_updated: Instant,
}

/// The way from the decoder to the voice.
struct Track {
    frames: Producer<Frame>,
    rate: u32,
    /// Decoded, but there was no room for it yet.
    waiting: VecDeque<Frame>,
    /// How many frames went out, or wait to.
    sent: u64,
    /// The media time that follows the last frame.
    next_time: Option<f64>,
    looped: bool,
    /// How many frames came since the start or the last loop.
    since_loop: u64,
    /// For media that changes its rate on the way.
    resampler: Resampler,
    finished: bool,
}

impl Track {
    fn is_full(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Decoded sound that the voice has not played, in seconds.
    fn ahead(&self) -> f64 {
        let queued = self.frames.buffer().capacity() - self.frames.slots() + self.waiting.len();
        queued as f64 / f64::from(self.rate)
    }

    fn flush(&mut self) {
        while let Some(frame) = self.waiting.front() {
            if self.frames.push(*frame).is_err() {
                return;
            }
            self.waiting.pop_front();
        }
    }
}

impl Worker {
    fn new(shared: Arc<Shared>, on_event: Box<dyn Fn(MediaEvent) + Send>) -> Self {
        Self {
            shared,
            on_event,
            input: None,
            decoder: Decoder::new(),
            track: None,
            from: Ticks::ZERO,
            broken: 0,
            was_paused: true,
            playing: false,
            has_metadata: false,
            time_updated: Instant::now(),
        }
    }

    fn emit(&self, event: MediaEvent) {
        (self.on_event)(event);
    }

    fn step(&mut self) -> Then {
        let (load, seek, paused, closed) = {
            let mut state = self.shared.lock();
            let load = state.load.take();
            // It stays until its time is the one that plays, for whoever asks for that meanwhile.
            let seek = state.seek;
            state.seeking |= seek.is_some();
            (load, seek, state.paused, state.closed)
        };
        if closed {
            return Then::Stop;
        }
        if let Some(load) = load {
            self.open(load);
        }
        if let Some(time) = seek {
            self.emit(MediaEvent::Seeking);
            self.jump(time);
        }
        if paused != self.was_paused {
            self.was_paused = paused;
            self.emit(if paused { MediaEvent::Pause } else { MediaEvent::Play });
        }
        if let Err(error) = self.fill() {
            self.fail(error);
        }
        self.report(paused);
        if self.playing { Then::Within(self.until_end().min(TICK)) } else { Then::Ring }
    }

    /// When the last sound has left, for the end to be noticed on time.
    fn until_end(&self) -> Duration {
        match &self.track {
            Some(track) if track.finished => {
                let speed = f64::from(self.shared.lock().speed);
                Duration::from_secs_f64(track.ahead() / speed + 0.001)
            }
            _ => TICK,
        }
    }

    fn open(&mut self, load: Load) {
        self.set_playing(false);
        if self.input.take().is_some() {
            self.emit(MediaEvent::Emptied);
        }
        self.has_metadata = false;
        self.input = match load {
            Load::Nothing => None,
            Load::Source(source) => Some(Input::Source(source, Cursor::At(Ticks::ZERO))),
            Load::File(file) => match FileReader::open(file) {
                Ok(file) => Some(Input::File(file.into())),
                Err(error) => {
                    self.fail(MediaError(error.to_string()));
                    None
                }
            },
        };
        // A seek may already wait for the new media; it needs no event for the start.
        self.jump(Ticks::ZERO);
    }

    fn fail(&mut self, error: MediaError) {
        log::warn!("playback stopped: {error}");
        self.input = None;
        self.set_playing(false);
        self.shared.lock().error = Some(error.clone());
        self.emit(MediaEvent::Error(error));
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.shared.controls.playing.store(playing, Relaxed);
    }

    /// Reads on from another time.
    fn jump(&mut self, time: Ticks) {
        self.set_playing(false);
        self.track = None;
        self.decoder.reset();
        self.from = time;
        self.broken = 0;
        if let Some(input) = &mut self.input
            && let Err(error) = input.seek(time)
        {
            self.fail(MediaError(error.to_string()));
        }
        let mut state = self.shared.lock();
        if state.seek == Some(time) {
            state.seek = None;
        }
        state.ended = false;
        state.can_play = false;
        state.wanted = time.seconds();
        let mark = Mark { frame: 0, time: time.seconds(), looped: false };
        state.timeline = Timeline { marks: [mark].into(), ..Timeline::default() };
    }

    /// Decodes until there is enough ahead.
    fn fill(&mut self) -> Result<(), MediaError> {
        loop {
            if let Some(track) = &mut self.track {
                track.flush();
                if track.is_full() || track.finished {
                    return Ok(());
                }
            }
            let Some(input) = &mut self.input else { return Ok(()) };
            match input.next().map_err(|error| MediaError(error.to_string()))? {
                Next::Wait => return Ok(()),
                Next::Frame(frame) => match self.decoder.decode(&frame) {
                    Ok(pcm) => {
                        self.broken = 0;
                        send(&self.shared, &mut self.track, self.from, pcm);
                    }
                    Err(error) => {
                        self.broken += 1;
                        if self.broken > BROKEN_FRAMES {
                            return Err(MediaError(error.to_string()));
                        }
                        log::warn!("at {:.3} s: {error}", frame.start.seconds());
                    }
                },
                Next::End => {
                    let looping = self.shared.lock().looping;
                    let Some(track) = &mut self.track else {
                        // There is nothing in it, or nothing after the time asked for.
                        self.track = Some(start_track(&self.shared, 48_000));
                        self.track.as_mut().expect("it was just set").finished = true;
                        return Ok(());
                    };
                    if looping && track.since_loop > 0 {
                        input.seek(Ticks::ZERO).map_err(|error| MediaError(error.to_string()))?;
                        self.decoder.reset();
                        self.from = Ticks::ZERO;
                        track.since_loop = 0;
                        track.next_time = None;
                        track.looped = true;
                    } else {
                        // Pushes the last sound through the voice's resampler.
                        track.waiting.extend([[0.0; 2]; Resampler::DELAY]);
                        track.sent += Resampler::DELAY as u64;
                        track.finished = true;
                    }
                }
            }
        }
    }

    /// Finds out what changed and tells.
    fn report(&mut self, paused: bool) {
        let mut events = Vec::new();
        let mut playing = false;
        {
            let mut state = self.shared.lock();
            // Something newer is about to replace what this would say.
            if state.load.is_some() || state.seek.is_some() {
                return;
            }
            if let Some(input) = &self.input {
                state.duration = input.duration();
                state.buffered = input.buffered();
                let wanted = input.position().map_or(state.wanted, Ticks::seconds);
                // It loops: whoever has the data is to know at once, as there is little time.
                if wanted < state.wanted {
                    events.push(MediaEvent::TimeUpdate);
                }
                state.wanted = wanted;
            }
            let ready = self.track.as_ref().is_some_and(|track| {
                track.finished || track.ahead() >= if self.playing { 1e-3 } else { START_SECONDS }
            });
            if !self.has_metadata && (state.duration.is_some() || ready) && self.input.is_some() {
                self.has_metadata = true;
                events.push(MediaEvent::LoadedMetadata);
            }
            if ready && std::mem::take(&mut state.seeking) {
                events.push(MediaEvent::Seeked);
            }
            if ready && !state.can_play {
                events.push(MediaEvent::CanPlay);
            }
            state.can_play = ready;
            if state.timeline.pass() {
                events.push(MediaEvent::Looped);
            }
            let over = self.track.as_ref().is_some_and(|track| track.finished && track.ahead() == 0.0);
            if over && !paused && !state.ended && self.input.is_some() {
                state.ended = true;
                state.paused = true;
                self.was_paused = true;
                events.extend([MediaEvent::TimeUpdate, MediaEvent::Pause, MediaEvent::Ended]);
            } else if !paused && self.input.is_some() && !state.ended {
                playing = ready;
                if !ready && !state.waiting {
                    events.push(MediaEvent::Waiting);
                }
                if ready && !self.playing {
                    events.push(MediaEvent::Playing);
                }
            }
            state.waiting = !paused && self.input.is_some() && !ready;
        }
        if playing && self.time_updated.elapsed() >= TIME_UPDATE {
            self.time_updated = Instant::now();
            events.push(MediaEvent::TimeUpdate);
        }
        self.set_playing(playing);
        for event in events {
            self.emit(event);
        }
    }
}

fn start_track(shared: &Shared, rate: u32) -> Track {
    let (frames, consumer) = RingBuffer::new((f64::from(rate) * AHEAD_SECONDS) as usize);
    let played = Arc::new(AtomicU64::new(0));
    let mut state = shared.lock();
    state.timeline.played = played.clone();
    state.timeline.rate = rate;
    shared.controls.replace(Strip { frames: consumer, rate, played });
    Track {
        frames,
        rate,
        waiting: VecDeque::new(),
        sent: 0,
        next_time: None,
        looped: false,
        since_loop: 0,
        resampler: Resampler::default(),
        finished: false,
    }
}

fn send(shared: &Shared, track: &mut Option<Track>, from: Ticks, pcm: &Pcm) {
    if pcm.channels == 0 || pcm.sample_rate == 0 {
        return;
    }
    let skip = (from - pcm.start).to_scale(pcm.sample_rate).max(0) as usize;
    let frames = pcm.samples.chunks_exact(pcm.channels).skip(skip).map(stereo);
    if frames.len() == 0 {
        return;
    }
    let track = track.get_or_insert_with(|| start_track(shared, pcm.sample_rate));
    let time = pcm.start.max(from).seconds();
    // Small differences are rounding; a mark for each frame would be too many.
    if track.next_time.is_none_or(|next| (next - time).abs() > 0.002) {
        let mark = Mark { frame: track.sent, time, looped: std::mem::take(&mut track.looped) };
        let marks = &mut shared.lock().timeline.marks;
        if track.sent == 0 {
            marks.clear();
        }
        marks.push_back(mark);
    }
    track.next_time = Some(time + frames.len() as f64 / f64::from(pcm.sample_rate));
    let before = track.waiting.len();
    if pcm.sample_rate == track.rate {
        track.waiting.extend(frames);
    } else {
        let step = f64::from(pcm.sample_rate) / f64::from(track.rate);
        track.resampler.prepare(step);
        let mut frames = frames;
        while let Some(frame) = track.resampler.next(step, || frames.next()) {
            track.waiting.push_back(frame);
        }
    }
    let added = (track.waiting.len() - before) as u64;
    track.sent += added;
    track.since_loop += added;
}

/// Mixes any number of channels down to two, as ITU-R BS.775 does.
fn stereo(frame: &[f32]) -> Frame {
    const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match *frame {
        [mono] => [mono; 2],
        [left, right] => [left, right],
        [left, right, center] => [left + center * HALF_POWER, right + center * HALF_POWER].map(|side| side / 1.708),
        [left, right, back_left, back_right] => {
            [left + back_left * HALF_POWER, right + back_right * HALF_POWER].map(|side| side / 1.708)
        }
        // Left, right, center, low frequencies, then the sides and the back in pairs.
        [left, right, center, _, ref around @ ..] => {
            let side = |i: usize| around.iter().skip(i).step_by(2).sum::<f32>();
            let middle = center * HALF_POWER;
            [left + middle + side(0) * HALF_POWER, right + middle + side(1) * HALF_POWER].map(|side| side / 2.415)
        }
        [] => [0.0; 2],
    }
}
