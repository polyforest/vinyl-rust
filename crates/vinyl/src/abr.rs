//! Chooses a quality for each segment.

use vinyl_util::lerp;

use crate::{bandwidth::Bandwidth, options::AbrOptions, timeline::Quality};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    Lowest,
    Highest,
    /// The best that the network can keep up with.
    #[default]
    Best,
    /// Keeps the first choice.
    Fixed,
}

/// What a choice depends on besides the network.
pub(crate) struct Situation<'a> {
    /// Seconds that are fetched ahead.
    pub fetched: f64,
    pub previous: Option<&'a str>,
    /// Whether it plays, instead of waiting for its turn.
    pub active: bool,
}

/// The index of the quality to fetch. `qualities` go from the best to the worst and are not empty.
pub(crate) fn select(
    options: &AbrOptions,
    qualities: &[&Quality],
    network: &Bandwidth,
    situation: &Situation,
) -> usize {
    let worst = qualities.len() - 1;
    let previous = situation.previous.and_then(|id| qualities.iter().position(|quality| quality.id == id));
    match (options.strategy, previous) {
        (Strategy::Lowest, _) => return worst,
        (Strategy::Highest, _) => return 0,
        (Strategy::Fixed, Some(previous)) => return previous,
        _ => {}
    }
    let mut bandwidth = if situation.active {
        let filled = if options.high_buffer_threshold > 0.0 {
            (situation.fetched / options.high_buffer_threshold).clamp(0.0, 1.0)
        } else {
            1.0
        };
        network.low.min(network.latest)
            * lerp(options.bandwidth_multiplier_low, options.bandwidth_multiplier_high, filled)
    } else {
        network.low * options.bandwidth_multiplier_high
    };
    if let Some(limit) = options.max_bandwidth {
        bandwidth = bandwidth.min(limit);
    }
    if let Some(previous) = previous {
        // Changes only when there is a reason to.
        let falls = bandwidth < qualities[previous].bandwidth as f64;
        if falls && situation.fetched >= options.high_buffer_threshold
            || !falls && situation.fetched < options.low_buffer_threshold
        {
            return previous;
        }
    }
    qualities.iter().position(|quality| quality.bandwidth as f64 <= bandwidth).unwrap_or(worst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choose(options: &AbrOptions, network: f64, fetched: f64, previous: Option<&str>) -> usize {
        let qualities = [("high", 320_000), ("middle", 160_000), ("low", 64_000)].map(|(id, bandwidth)| Quality {
            id: id.into(),
            bandwidth,
            ..Quality::default()
        });
        let mut measured = Bandwidth::default();
        (measured.low, measured.latest) = (network, network);
        let situation = Situation { fetched, previous, active: true };
        select(options, &qualities.each_ref(), &measured, &situation)
    }

    #[test]
    fn the_network_decides() {
        let options = AbrOptions::default();
        assert_eq!(choose(&options, 2_200_000.0, 0.0, None), 0);
        assert_eq!(choose(&options, 500_000.0, 0.0, None), 1);
        assert_eq!(choose(&options, 10_000.0, 0.0, None), 2);
        let capped = AbrOptions { max_bandwidth: Some(200_000.0), ..options.clone() };
        assert_eq!(choose(&capped, 9e6, 60.0, None), 1);
        let lowest = AbrOptions { strategy: Strategy::Lowest, ..options };
        assert_eq!(choose(&lowest, 9e6, 60.0, None), 2);
    }

    #[test]
    fn what_is_fetched_steadies_it() {
        let options = AbrOptions::default();
        assert_eq!(choose(&options, 100_000.0, 20.0, Some("high")), 0);
        assert_eq!(choose(&options, 100_000.0, 10.0, Some("high")), 2);
        assert_eq!(choose(&options, 9e6, 2.0, Some("low")), 2);
        assert_eq!(choose(&options, 9e6, 8.0, Some("low")), 0);
    }
}
