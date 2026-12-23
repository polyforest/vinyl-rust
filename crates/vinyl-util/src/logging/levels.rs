use log::LevelFilter;
use std::{cmp::Reverse, error::Error, fmt, str::FromStr};

/// How much each logger logs, and a level for the rest of them.
///
/// A name covers the paths below it too: `vinyl` is for `vinyl::engine` as well, but not for
/// `vinyl_media`. A name that ends with `*` covers whatever begins like it, so `vinyl*` is for all
/// three. The longest name that covers a logger counts.
///
/// They can be read from a text such as `warn,vinyl*=info,vinyl::engine=trace`. A name without a
/// level logs everything, and the rest logs errors unless the text has a level for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Levels {
    rest: LevelFilter,
    /// The longest first.
    named: Vec<(String, LevelFilter)>,
}

impl Levels {
    /// The same for every logger.
    pub fn new(rest: LevelFilter) -> Self {
        Self { rest, named: Vec::new() }
    }

    pub fn with(mut self, name: &str, level: LevelFilter) -> Self {
        self.set(name, level);
        self
    }

    /// An empty name is the rest's.
    pub fn set(&mut self, name: &str, level: LevelFilter) {
        if name.is_empty() {
            self.rest = level;
        } else if let Some(own) = self.named.iter_mut().find(|own| own.0 == name) {
            own.1 = level;
        } else {
            self.named.push((name.to_owned(), level));
            // Of `vinyl` and `vinyl*` the first says more about `vinyl::engine`.
            self.named.sort_by_key(|(name, _)| Reverse((name.trim_end_matches('*').len(), !name.ends_with('*'))));
        }
    }

    /// Leaves a logger to what else covers it.
    pub fn unset(&mut self, name: &str) {
        self.named.retain(|own| own.0 != name);
    }

    /// The level of the logger of this name.
    pub fn of(&self, name: &str) -> LevelFilter {
        self.named.iter().find(|own| covers(&own.0, name)).map_or(self.rest, |own| own.1)
    }

    /// Nothing past this is logged by any logger.
    pub fn max(&self) -> LevelFilter {
        self.named.iter().fold(self.rest, |most, own| most.max(own.1))
    }
}

fn covers(name: &str, path: &str) -> bool {
    if let Some(start) = name.strip_suffix('*') {
        return path.starts_with(start);
    }
    // One of several has a number: `vinyl::player/2`.
    path.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || rest.starts_with('/'))
}

impl From<LevelFilter> for Levels {
    fn from(rest: LevelFilter) -> Self {
        Self::new(rest)
    }
}

impl FromStr for Levels {
    type Err = LevelsError;

    fn from_str(text: &str) -> Result<Self, LevelsError> {
        let mut levels = Self::new(LevelFilter::Error);
        for part in text.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            let (name, level) = match part.split_once('=') {
                Some((name, level)) => (name.trim(), parse_level(level.trim())),
                None => match parse_level(part) {
                    Some(level) => {
                        levels.rest = level;
                        continue;
                    }
                    None => (part, Some(LevelFilter::Trace)),
                },
            };
            let level = level.filter(|_| !name.is_empty()).ok_or_else(|| LevelsError(part.to_owned()))?;
            levels.set(name, level);
        }
        Ok(levels)
    }
}

/// As it can be read again.
impl fmt::Display for Levels {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.rest.as_str().to_ascii_lowercase())?;
        self.named.iter().try_for_each(|(name, level)| write!(f, ",{name}={}", level.as_str().to_ascii_lowercase()))
    }
}

/// The part of a text that says no level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelsError(String);

impl fmt::Display for LevelsError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "`{}` is not a logger and its level, as in `vinyl=debug`", self.0)
    }
}

impl Error for LevelsError {}

/// The level of this name, in upper or lower case. Vinyl's own `verbose` and `none` are `trace`
/// and `off` here.
pub fn parse_level(name: &str) -> Option<LevelFilter> {
    match name.to_ascii_lowercase().as_str() {
        "verbose" => Some(LevelFilter::Trace),
        "none" => Some(LevelFilter::Off),
        name => name.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LevelFilter::{Debug, Error, Info, Off, Trace, Warn};

    #[test]
    fn levels_have_names() {
        let names = ["debug", "Debug", "INFO", "warn", "error", "none", "off", "verbose", "trace"];
        let levels = [Debug, Debug, Info, Warn, Error, Off, Off, Trace, Trace];
        assert_eq!(names.map(parse_level), levels.map(Some));
        assert_eq!(["unknown", "", "3"].map(parse_level), [None; 3]);
    }

    #[test]
    fn the_longest_path_counts() {
        let levels: Levels =
            "warn, another_app=debug,vinyl::engine = trace,vinyl=info,vinyl::hls=off".parse().unwrap();
        let of = |names: [&str; 4]| names.map(|name| levels.of(name));
        assert_eq!(of(["vinyl", "vinyl::dash", "vinyl::engine", "vinyl::engine::queue"]), [Info, Info, Trace, Trace]);
        assert_eq!(
            of(["vinyl::engines", "vinyl::player/2", "vinyl::hls::a", "another_app"]),
            [Info, Info, Off, Debug]
        );
        assert_eq!(of(["vinyl_media", "vin", "", "another_app_audio"]), [Warn; 4]);
        assert_eq!(levels.max(), Trace);
    }

    #[test]
    fn a_star_covers_whatever_begins_so() {
        let levels: Levels = "info,wgpu*=warn,wgpu=debug,wgpu_hal::metal=error".parse().unwrap();
        let of = ["wgpu", "wgpu::api", "wgpu_core::device", "wgpu_hal", "wgpu_hal::metal", "wgp"];
        assert_eq!(of.map(|name| levels.of(name)), [Debug, Debug, Warn, Warn, Error, Info]);
        assert_eq!(Levels::new(Info).with("*", Warn).of("any"), Warn);
    }

    #[test]
    fn a_text_may_leave_things_out() {
        let read = |text: &str| text.parse::<Levels>();
        assert_eq!(read(""), Ok(Levels::new(Error)));
        assert_eq!(read(" , DEBUG,"), Ok(Levels::new(Debug)));
        assert_eq!(read("vinyl"), Ok(Levels::new(Error).with("vinyl", Trace)));
        assert_eq!(read("vinyl=warn,vinyl=info,none"), Ok(Levels::new(Off).with("vinyl", Info)));
        for (text, part) in [("info,a=loud", "a=loud"), ("a=", "a="), ("=info", "=info"), ("a=b=info,warn", "a=b=info")]
        {
            assert_eq!(read(text), Err(LevelsError(part.to_owned())));
        }
    }

    #[test]
    fn levels_can_be_changed_and_written_down() {
        let mut levels = Levels::new(Info).with("a", Debug).with("a::b", Off);
        assert_eq!(levels.to_string(), "info,a::b=off,a=debug");
        assert_eq!(levels.to_string().parse(), Ok(levels.clone()));
        levels.set("", Warn);
        levels.unset("a");
        assert_eq!((levels.of("a"), levels.of("a::b"), levels.max()), (Warn, Off, Warn));
    }
}
