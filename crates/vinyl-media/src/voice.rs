use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
};

use rtrb::Consumer;

use crate::{
    device::{Frame, Render},
    resampler::Resampler,
};

/// Decoded sound on its way to the device.
pub struct Strip {
    pub frames: Consumer<Frame>,
    pub rate: u32,
    /// How many frames have been played.
    pub played: Arc<AtomicU64>,
}

/// What an element tells its voice.
pub struct Controls {
    /// The strip to play from now on, and the one it replaced, to be freed by the element.
    exchange: Mutex<(Option<Strip>, Option<Strip>)>,
    pub playing: AtomicBool,
    volume: AtomicU32,
    speed: AtomicU32,
    pub closed: AtomicBool,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            exchange: Mutex::default(),
            playing: AtomicBool::new(false),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            speed: AtomicU32::new(1.0_f32.to_bits()),
            closed: AtomicBool::new(false),
        }
    }
}

impl Controls {
    pub fn replace(&self, strip: Strip) {
        let mut exchange = self.exchange.lock().unwrap_or_else(PoisonError::into_inner);
        *exchange = (Some(strip), None);
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.to_bits(), Relaxed);
    }

    pub fn set_speed(&self, speed: f32) {
        self.speed.store(speed.to_bits(), Relaxed);
    }
}

/// The part of an element that runs with the device.
pub struct Voice {
    controls: Arc<Controls>,
    strip: Option<Strip>,
    resampler: Resampler,
    /// Fades in and out over a few milliseconds, because starting or stopping at once clicks.
    fade: f32,
    volume: f32,
}

impl Voice {
    pub fn new(controls: Arc<Controls>) -> Self {
        Self { controls, strip: None, resampler: Resampler::default(), fade: 0.0, volume: 0.0 }
    }

    /// Takes over a new strip once the old one is silent. Returns whether one is waiting.
    fn exchange(&mut self) -> bool {
        let Ok(mut exchange) = self.controls.exchange.try_lock() else { return false };
        if exchange.0.is_none() {
            return false;
        }
        if self.fade > 0.0 && self.strip.is_some() {
            return true;
        }
        let next = exchange.0.take();
        exchange.1 = std::mem::replace(&mut self.strip, next);
        self.resampler.clear();
        false
    }
}

const FADE_SECONDS: f32 = 0.005;

impl Render for Voice {
    fn render(&mut self, out: &mut [Frame], rate: u32) -> bool {
        if self.controls.closed.load(Relaxed) && self.fade == 0.0 {
            return false;
        }
        let leaving = self.exchange() || self.controls.closed.load(Relaxed);
        let step = 1.0 / (FADE_SECONDS * rate as f32);
        let on = self.controls.playing.load(Relaxed) && !leaving;
        let target = f32::from_bits(self.controls.volume.load(Relaxed));
        let Some(strip) = &mut self.strip else {
            self.fade = 0.0;
            return true;
        };
        if self.fade == 0.0 {
            if !on {
                self.volume = target;
                return true;
            }
            self.volume = target;
        }
        let speed = f64::from(f32::from_bits(self.controls.speed.load(Relaxed)));
        let advance = f64::from(strip.rate) / f64::from(rate) * speed;
        self.resampler.prepare(advance);
        let mut played = 0;
        for out in out {
            self.fade = if on { (self.fade + step).min(1.0) } else { (self.fade - step).max(0.0) };
            if self.fade == 0.0 {
                break;
            }
            let frame = self.resampler.next(advance, || strip.frames.pop().ok().inspect(|_| played += 1));
            let Some(frame) = frame else {
                // It ran dry; what comes later fades in again.
                self.fade = 0.0;
                break;
            };
            self.volume += (target - self.volume).clamp(-step, step);
            out[0] += frame[0] * self.fade * self.volume;
            out[1] += frame[1] * self.fade * self.volume;
        }
        strip.played.fetch_add(played, Relaxed);
        true
    }
}
