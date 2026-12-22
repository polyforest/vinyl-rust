use super::DemuxError;

/// Reads big-endian numbers from bytes that may end too soon.
#[derive(Clone, Copy)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, count: usize) -> Result<&'a [u8], DemuxError> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or(DemuxError::Malformed("it ends too soon"))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DemuxError> {
        Ok(self.take(N)?.try_into().expect("take returns what was asked for"))
    }

    pub fn u8(&mut self) -> Result<u8, DemuxError> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16, DemuxError> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u32(&mut self) -> Result<u32, DemuxError> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn u64(&mut self) -> Result<u64, DemuxError> {
        self.array().map(u64::from_be_bytes)
    }

    /// A field that is 64 bits wide in version 1 of its box and 32 bits in version 0.
    pub fn sized(&mut self, wide: bool) -> Result<u64, DemuxError> {
        if wide { self.u64() } else { self.u32().map(u64::from) }
    }
}
