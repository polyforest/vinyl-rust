use vinyl_mse::{Cursor, MediaSource, Next};
use vinyl_util::{Ranges, Ticks};

use crate::file::{FileError, FileReader};

/// What an element plays.
pub enum Input {
    Source(MediaSource, Cursor),
    File(Box<FileReader>),
}

impl Input {
    pub fn duration(&self) -> Option<f64> {
        match self {
            Self::Source(source, _) => source.duration(),
            Self::File(file) => file.duration().map(Ticks::seconds),
        }
    }

    pub fn buffered(&self) -> Ranges {
        match self {
            Self::Source(source, _) => source.buffered(),
            Self::File(_) => {
                let mut whole = Ranges::new();
                whole.add(0.0, self.duration().unwrap_or(0.0));
                whole
            }
        }
    }

    pub fn seek(&mut self, time: Ticks) -> Result<(), FileError> {
        match self {
            Self::Source(_, cursor) => {
                *cursor = Cursor::At(time);
                Ok(())
            }
            Self::File(file) => file.seek(time),
        }
    }

    pub fn next(&mut self) -> Result<Next, FileError> {
        match self {
            Self::Source(source, cursor) => {
                let next = source.next(cursor);
                if let Next::Frame(frame) = &next {
                    *cursor = Cursor::After(frame.clone());
                }
                Ok(next)
            }
            Self::File(file) => Ok(file.read()?.map_or(Next::End, |frame| Next::Frame(frame.into()))),
        }
    }

    /// Where the next frame is wanted from.
    pub fn position(&self) -> Option<Ticks> {
        match self {
            Self::Source(_, Cursor::At(time)) => Some(*time),
            Self::Source(_, Cursor::After(frame)) => Some(frame.end()),
            Self::File(_) => None,
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Self::Source(source, _) = self {
            source.detach();
        }
    }
}
