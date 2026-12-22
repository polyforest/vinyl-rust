use std::ops::{Add, AddAssign, Neg, Sub};

/// A time in media, exact for every common sample rate and video clock.
///
/// Seconds as floating point drift by a sample here and there, which clicks where segments meet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticks(i64);

impl Ticks {
    pub const ZERO: Ticks = Ticks(0);
    pub const MAX: Ticks = Ticks(i64::MAX);
    /// 705.6 million: divisible by 44.1, 48, 88.2, 90, 96 and 192 kHz.
    pub const PER_SECOND: i64 = 705_600_000;

    pub fn from_seconds(seconds: f64) -> Self {
        Self((seconds * Self::PER_SECOND as f64).round() as i64)
    }

    /// `units` of a clock that runs at `timescale` a second.
    pub fn from_scale(units: i64, timescale: u32) -> Self {
        let ticks = units as i128 * Self::PER_SECOND as i128 / timescale.max(1) as i128;
        Self(ticks.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
    }

    pub fn seconds(self) -> f64 {
        self.0 as f64 / Self::PER_SECOND as f64
    }

    /// The nearest whole count of a clock that runs at `timescale` a second.
    pub fn to_scale(self, timescale: u32) -> i64 {
        let scaled = self.0 as i128 * timescale as i128;
        let half = Self::PER_SECOND as i128 / 2;
        ((scaled + half).div_euclid(Self::PER_SECOND as i128)) as i64
    }
}

impl Add for Ticks {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }
}

impl AddAssign for Ticks {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl Sub for Ticks {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

impl Neg for Ticks {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_convert_exactly() {
        for rate in [44_100, 48_000, 90_000, 96_000, 1000] {
            for units in [0, 1, 312, -312, 4_416_648, 123_456_789] {
                assert_eq!(Ticks::from_scale(units, rate).to_scale(rate), units);
            }
        }
        assert_eq!(Ticks::from_seconds(1.5).seconds(), 1.5);
    }
}
