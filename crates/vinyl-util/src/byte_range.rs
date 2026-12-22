use std::fmt;

/// Part of a file, both ends included, as HTTP counts them. No end means the rest of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub start: u64,
    pub end: Option<u64>,
}

impl ByteRange {
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end: Some(end) }
    }

    pub fn of_length(start: u64, length: u64) -> Self {
        Self::new(start, start + length.saturating_sub(1))
    }

    /// Reads `0-99` or `100-`.
    pub fn parse(text: &str) -> Option<Self> {
        let (start, end) = text.trim().split_once('-')?;
        let end = match end {
            "" => None,
            end => Some(end.parse().ok()?),
        };
        Some(Self { start: start.parse().ok()?, end })
    }
}

impl fmt::Display for ByteRange {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}-", self.start)?;
        self.end.map_or(Ok(()), |end| write!(f, "{end}"))
    }
}
