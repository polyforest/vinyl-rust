use super::{Entry, Handler};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// Keeps the newest entries, for a report of what went wrong. Clones are the same history.
#[derive(Clone)]
pub struct History(Arc<Mutex<Ring>>);

struct Ring {
    entries: VecDeque<Entry<'static>>,
    /// Bytes of text in them.
    size: usize,
    most_entries: usize,
    most_size: usize,
}

impl Ring {
    fn trim(&mut self) {
        while self.entries.len() > self.most_entries || self.size > self.most_size {
            let Some(oldest) = self.entries.pop_front() else { return };
            self.size -= oldest.text.len();
        }
    }
}

impl History {
    /// Holds up to so many entries with up to so many bytes of text in all of them. The oldest go
    /// first. A text that is larger by itself is cut.
    pub fn new(entries: usize, bytes: usize) -> Self {
        let ring = Ring { entries: VecDeque::new(), size: 0, most_entries: entries, most_size: bytes };
        Self(Arc::new(Mutex::new(ring)))
    }

    fn lock(&self) -> MutexGuard<'_, Ring> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What it holds now, the oldest first.
    pub fn entries(&self) -> Vec<Entry<'static>> {
        self.lock().entries.iter().cloned().collect()
    }

    /// Changes how much it holds, as in [`new`](Self::new).
    pub fn set_limits(&self, entries: usize, bytes: usize) {
        let mut own = self.lock();
        (own.most_entries, own.most_size) = (entries, bytes);
        own.trim();
    }

    pub fn clear(&self) {
        let mut own = self.lock();
        own.entries.clear();
        own.size = 0;
    }
}

/// A hundred entries of any size, as in Vinyl.
impl Default for History {
    fn default() -> Self {
        Self::new(100, usize::MAX)
    }
}

impl Handler for History {
    fn log(&self, entry: &Entry) {
        // Copied while others can go on.
        let mut entry = entry.clone().into_owned();
        let mut own = self.lock();
        if entry.text.len() > own.most_size {
            let mut end = own.most_size;
            while !entry.text.is_char_boundary(end) {
                end -= 1;
            }
            entry.text = entry.text[..end].to_owned().into();
        }
        own.size += entry.text.len();
        own.entries.push_back(entry);
        own.trim();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Level;
    use std::time::Duration;

    fn add(history: &History, text: &str) {
        let (target, text) = ("path".into(), text.into());
        history.log(&Entry { time: 5, elapsed: Duration::ZERO, level: Level::Debug, target, text });
    }

    fn texts(history: &History) -> Vec<String> {
        history.entries().into_iter().map(|own| own.text.into_owned()).collect()
    }

    #[test]
    fn the_oldest_go_first() {
        let history = History::new(5, usize::MAX);
        (1..=6).for_each(|i| add(&history, &format!("debug{i}")));
        assert_eq!(texts(&history), ["debug2", "debug3", "debug4", "debug5", "debug6"]);
        assert_eq!((history.entries()[0].time, &*history.entries()[0].target), (5, "path"));
        history.set_limits(3, usize::MAX);
        assert_eq!(texts(&history), ["debug4", "debug5", "debug6"]);
        history.set_limits(0, usize::MAX);
        add(&history, "debug7");
        assert!(history.entries().is_empty());
    }

    #[test]
    fn it_holds_a_hundred_unless_told_otherwise() {
        let history = History::default();
        (0..150).for_each(|i| add(&history, &i.to_string()));
        assert_eq!((history.entries().len(), &*history.entries()[0].text), (100, "50"));
    }

    #[test]
    fn texts_share_their_room() {
        let history = History::new(100, 10);
        ["1234", "5678", "90"].into_iter().for_each(|text| add(&history, text));
        assert_eq!(texts(&history), ["1234", "5678", "90"]);
        add(&history, "a");
        assert_eq!(texts(&history), ["5678", "90", "a"]);
        history.set_limits(100, 3);
        assert_eq!(texts(&history), ["90", "a"]);
        // The third byte is only half of the `é`.
        add(&history, "abé and more");
        assert_eq!(texts(&history), ["a", "ab"]);
        history.clear();
        add(&history, "abc");
        assert_eq!(texts(&history), ["abc"]);
    }
}
