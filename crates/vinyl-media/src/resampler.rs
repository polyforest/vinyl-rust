use std::f32::consts::PI;

use crate::device::Frame;

const TAPS: usize = 32;
const PHASES: usize = 128;

/// Plays sound at another speed, or on a device with another rate, without aliasing.
///
/// At the original speed the sound passes unchanged, [`Self::DELAY`] frames later.
pub struct Resampler {
    /// Filters for positions between two frames, one after another.
    filters: Box<[[f32; TAPS]]>,
    cutoff: f32,
    history: [Frame; TAPS],
    /// The oldest frame in the history.
    oldest: usize,
    /// How far the output is past the middle of the history, from 0 to 1.
    phase: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        let mut resampler = Self {
            filters: vec![[0.0; TAPS]; PHASES + 1].into(),
            cutoff: 0.0,
            history: [[0.0; 2]; TAPS],
            oldest: 0,
            phase: 0.0,
        };
        resampler.set_cutoff(1.0);
        resampler
    }
}

impl Resampler {
    pub const DELAY: usize = TAPS / 2;

    /// Designs the filters for a share of the source's bandwidth.
    fn set_cutoff(&mut self, cutoff: f32) {
        if (self.cutoff - cutoff).abs() < 1e-3 {
            return;
        }
        self.cutoff = cutoff;
        for (i, filter) in self.filters.iter_mut().enumerate() {
            let phase = i as f32 / PHASES as f32;
            for (j, weight) in filter.iter_mut().enumerate() {
                let x = j as f32 - (Self::DELAY as f32 - 1.0) - phase;
                let window = x / Self::DELAY as f32;
                let window = if window.abs() < 1.0 { (window * PI / 2.0).cos().powi(2) } else { 0.0 };
                let sinc = if x == 0.0 { 1.0 } else { (PI * x * cutoff).sin() / (PI * x * cutoff) };
                *weight = sinc * window * cutoff;
            }
            let sum: f32 = filter.iter().sum();
            filter.iter_mut().for_each(|weight| *weight /= sum);
        }
    }

    /// The next frame, advancing by `step` frames of `input`. `None` once the input runs dry; it
    /// carries on when there is more.
    pub fn next(&mut self, step: f64, mut input: impl FnMut() -> Option<Frame>) -> Option<Frame> {
        while self.phase >= 1.0 {
            self.history[self.oldest] = input()?;
            self.oldest = (self.oldest + 1) % TAPS;
            self.phase -= 1.0;
        }
        let place = self.phase * PHASES as f64;
        let (i, between) = (place as usize, place.fract() as f32);
        let (a, b) = (&self.filters[i], &self.filters[i + 1]);
        let mut out = [0.0; 2];
        let (newer, older) = self.history.split_at(self.oldest);
        for ((a, b), frame) in a.iter().zip(b).zip(older.iter().chain(newer)) {
            let weight = a + (b - a) * between;
            out[0] += frame[0] * weight;
            out[1] += frame[1] * weight;
        }
        self.phase += step;
        Some(out)
    }

    /// Prepares for steps of a size: going faster than 1 needs the highest tones removed.
    pub fn prepare(&mut self, step: f64) {
        self.set_cutoff(if step > 1.0 { (0.95 / step) as f32 } else { 1.0 });
    }

    /// Forgets what was played.
    pub fn clear(&mut self) {
        self.history = [[0.0; 2]; TAPS];
        self.phase = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resample(step: f64, tone: f32) -> Vec<f32> {
        let mut i = 0;
        let mut resampler = Resampler::default();
        resampler.prepare(step);
        std::iter::from_fn(|| {
            resampler.next(step, || {
                i += 1;
                (i <= 4800).then(|| [(i as f32 * tone).sin(); 2])
            })
        })
        .map(|frame| frame[0])
        .collect()
    }

    #[test]
    fn the_original_speed_changes_nothing() {
        let out = resample(1.0, 0.7);
        for (i, sample) in out[Resampler::DELAY..].iter().enumerate() {
            let expected = if i == 0 { 0.0 } else { (i as f32 * 0.7).sin() };
            assert!((sample - expected).abs() < 1e-3, "{i}: {sample} {expected}");
        }
    }

    #[test]
    fn a_tone_keeps_its_shape_between_rates() {
        let step = 44_100.0 / 48_000.0;
        let out = resample(step, 0.1);
        assert!((out.len() as f64 - 4800.0 / step).abs() < 3.0);
        for (i, sample) in out.iter().enumerate().skip(100) {
            // Frame n of the output is where the input was at n steps, less the delay.
            let at = i as f64 * step - Resampler::DELAY as f64;
            assert!((sample - (at * 0.1).sin() as f32).abs() < 2e-3, "{i}: {sample}");
        }
    }

    #[test]
    fn tones_that_do_not_fit_disappear() {
        // 0.9 of the source's bandwidth, played at double speed.
        let loudest = resample(2.0, PI * 0.9)[100..].iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(loudest < 0.01, "{loudest}");
    }
}
