use std::time::{Duration, Instant};

use vinyl_util::{Ranges, lerp};

/// How fast the network is, in bits a second.
#[derive(Clone, Debug)]
pub(crate) struct Bandwidth {
    /// The average, quick to fall and slow to rise.
    pub low: f64,
    pub latest: f64,
    measured: bool,
    transfers: Vec<Transfer>,
    epoch: Instant,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Transfer {
    pub start: Instant,
    pub end: Instant,
    pub bytes: usize,
}

/// Assumed until something is measured.
const UNKNOWN: f64 = 2_200_000.0;
/// Files on disk and in caches would look faster than any network.
const FASTEST: f64 = 30_000_000.0;
/// Transfers are measured together over this long, since they share the network.
const WINDOW: Duration = Duration::from_secs(4);

impl Default for Bandwidth {
    fn default() -> Self {
        Self { low: UNKNOWN, latest: UNKNOWN, measured: false, transfers: Vec::new(), epoch: Instant::now() }
    }
}

impl Bandwidth {
    pub fn add(&mut self, transfer: Transfer) {
        self.transfers.push(transfer);
        let first = self.transfers.iter().map(|transfer| transfer.end).min().unwrap_or(transfer.end);
        // The first measurement is worth having at once.
        if !self.measured || transfer.end.duration_since(first) >= WINDOW {
            self.measure();
        }
    }

    fn measure(&mut self) {
        let mut busy = Ranges::new();
        let mut bytes = 0;
        for transfer in self.transfers.drain(..) {
            let seconds = |time: Instant| time.duration_since(self.epoch).as_secs_f64();
            busy.add(seconds(transfer.start), seconds(transfer.end));
            bytes += transfer.bytes;
        }
        let time: f64 = busy.as_slice().iter().map(|(start, end)| end - start).sum();
        let speed = (bytes as f64 * 8.0 / time.max(1e-6)).min(FASTEST);
        self.latest = speed;
        self.low = lerp(self.low, speed, if speed < self.low { 0.5 } else { 0.1 });
        self.measured = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfers_at_the_same_time_count_together() {
        let mut bandwidth = Bandwidth::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        bandwidth.add(Transfer { start: at(0), end: at(1), bytes: 125_000 });
        assert!((bandwidth.latest - 1_000_000.0).abs() < 1.0);
        assert!((bandwidth.low - 1_600_000.0).abs() < 1.0);
        bandwidth.add(Transfer { start: at(2), end: at(4), bytes: 500_000 });
        bandwidth.add(Transfer { start: at(2), end: at(8), bytes: 1_000_000 });
        assert!((bandwidth.latest - 2_000_000.0).abs() < 1.0);
    }
}
