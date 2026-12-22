/// Separate stretches of time in order, like the browser's `TimeRanges`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ranges(Vec<(f64, f64)>);

/// Closer than this, two stretches are one.
const TOLERANCE: f64 = 0.001;

impl Ranges {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_slice(&self) -> &[(f64, f64)] {
        &self.0
    }

    /// The stretch that holds `time`; its end counts as outside.
    pub fn at(&self, time: f64) -> Option<(f64, f64)> {
        self.0.iter().copied().find(|&(start, end)| time >= start - TOLERANCE && time < end)
    }

    pub fn add(&mut self, start: f64, end: f64) {
        if end <= start {
            return;
        }
        let first = self.0.partition_point(|range| range.1 < start - TOLERANCE);
        let last = self.0.partition_point(|range| range.0 <= end + TOLERANCE);
        let mut merged = (start, end);
        if first < last {
            merged = (start.min(self.0[first].0), end.max(self.0[last - 1].1));
        }
        self.0.splice(first..last, [merged]);
    }

    pub fn remove(&mut self, start: f64, end: f64) {
        self.0 = (self.0.iter())
            .flat_map(|&(a, b)| [(a, b.min(start)), (a.max(end), b)])
            .filter(|(a, b)| b - a > TOLERANCE)
            .collect();
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_join_and_removal_splits() {
        let mut ranges = Ranges::new();
        ranges.add(4.0, 8.0);
        ranges.add(0.0, 2.0);
        assert_eq!(ranges.as_slice(), [(0.0, 2.0), (4.0, 8.0)]);
        ranges.add(2.0, 4.0);
        assert_eq!(ranges.as_slice(), [(0.0, 8.0)]);
        ranges.remove(3.0, 5.0);
        assert_eq!(ranges.as_slice(), [(0.0, 3.0), (5.0, 8.0)]);
        assert_eq!(ranges.at(3.0), None);
        assert_eq!(ranges.at(5.0), Some((5.0, 8.0)));
        ranges.add(-1.0, 9.0);
        assert_eq!(ranges.as_slice(), [(-1.0, 9.0)]);
    }
}
