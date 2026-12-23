use super::{Entry, Handler};

/// Writes to the standard error output, or to the console of a browser. A terminal gets colours
/// unless it can't show them or the environment says otherwise (`NO_COLOR`, `CLICOLOR` or
/// `CLICOLOR_FORCE`).
pub struct Console {
    #[cfg(not(target_arch = "wasm32"))]
    coloured: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::{Console, Entry, Handler};
    use log::Level;
    use std::io::{IsTerminal, Write, stderr};

    impl Console {
        pub fn new() -> Self {
            let wanted = || anstyle_query::clicolor() != Some(false) && anstyle_query::term_supports_color();
            // Windows shows colours only to those who ask for them.
            let shown = || stderr().is_terminal() && anstyle_query::windows::enable_ansi_colors() != Some(false);
            let coloured = !anstyle_query::no_color() && (anstyle_query::clicolor_force() || wanted() && shown());
            Self { coloured }
        }
    }

    impl Handler for Console {
        fn log(&self, entry: &Entry) {
            let line = if self.coloured { coloured(entry) } else { format!("{entry}\n") };
            // In one piece, so that lines of several threads don't mix. Without a terminal there
            // may be nothing to write to.
            _ = stderr().write_all(line.as_bytes());
        }
    }

    pub fn coloured(entry: &Entry) -> String {
        let Entry { elapsed, level, target, text, .. } = entry;
        let colour = match level {
            Level::Error => 31,
            Level::Warn => 33,
            Level::Info => 32,
            Level::Debug => 34,
            Level::Trace => 36,
        };
        let time = elapsed.as_secs_f64();
        format!("\x1b[2m{time:9.3}\x1b[0m \x1b[{colour}m{level:5}\x1b[0m \x1b[2m{target}:\x1b[0m {text}\n")
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::{Console, Entry, Handler};
    use log::Level;
    use web_sys::console;

    impl Console {
        pub fn new() -> Self {
            Self {}
        }
    }

    impl Handler for Console {
        fn log(&self, entry: &Entry) {
            // Browsers show the level themselves.
            let line = format!("[{:.3} {}] {}", entry.elapsed.as_secs_f64(), entry.target, entry.text).into();
            match entry.level {
                Level::Error => console::error_1(&line),
                Level::Warn => console::warn_1(&line),
                Level::Info => console::info_1(&line),
                Level::Debug | Level::Trace => console::debug_1(&line),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Level;
    use std::time::Duration;

    #[test]
    fn a_line_tells_when_how_bad_and_where() {
        let (target, text) = ("vinyl::engine".into(), "no sound".into());
        let entry = Entry { time: 0, elapsed: Duration::from_millis(1250), level: Level::Warn, target, text };
        assert_eq!(entry.to_string(), "    1.250 WARN  vinyl::engine: no sound");
        let mut plain = native::coloured(&entry);
        assert!(plain.contains("\x1b[33mWARN "), "{plain}");
        for code in ["\x1b[2m", "\x1b[0m", "\x1b[33m"] {
            plain = plain.replace(code, "");
        }
        assert_eq!(plain, format!("{entry}\n"));
    }
}
