//! Raw AAC, whose frames each say how they are encoded (ISO/IEC 13818-7, 6.2).

use std::sync::Arc;

use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
use vinyl_util::Ticks;

use super::{Demux, DemuxError};
use crate::frame::{CodedFrame, DecoderConfig};

const RATES: [u32; 13] =
    [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8000, 7350];

#[derive(Default)]
pub struct AdtsDemuxer {
    pending: Vec<u8>,
    config: Option<Arc<DecoderConfig>>,
    /// When the next frame plays.
    pub next: Ticks,
}

impl Demux for AdtsDemuxer {
    fn append(&mut self, bytes: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        self.pending.extend_from_slice(bytes);
        let mut at = skip_id3(&self.pending);
        while let Some(header) = self.pending.get(at..at + 7) {
            if header[0] != 0xff || header[1] & 0xf6 != 0xf0 {
                return Err(DemuxError::Malformed("an ADTS frame has no sync word"));
            }
            let profile = header[2] >> 6;
            let rate = header[2] >> 2 & 0xf;
            let channels = (header[2] & 1) << 2 | header[3] >> 6;
            let size = usize::from(header[3] & 3) << 11 | usize::from(header[4]) << 3 | usize::from(header[5] >> 5);
            let start = if header[1] & 1 == 1 { 7 } else { 9 };
            if size < start {
                return Err(DemuxError::Malformed("an ADTS frame is too short"));
            }
            let blocks = i64::from(header[6] & 3) + 1;
            let Some(&sample_rate) = RATES.get(usize::from(rate)) else {
                return Err(DemuxError::Malformed("an ADTS frame has no sample rate"));
            };
            let Some(data) = self.pending.get(at + start..at + size) else { break };
            // AudioSpecificConfig: object type, rate, channels.
            let object = profile + 1;
            let description = [object << 3 | rate >> 1, (rate & 1) << 7 | channels << 3];
            if self.config.as_ref().is_none_or(|config| *config.description != description) {
                self.config = Some(Arc::new(DecoderConfig {
                    codec: CODEC_ID_AAC,
                    sample_rate,
                    channels: if channels == 7 { 8 } else { channels.into() },
                    description: description.into(),
                }));
            }
            let duration = Ticks::from_scale(1024 * blocks, sample_rate);
            let config = self.config.clone().expect("it was just set");
            frames.push(CodedFrame { start: self.next, duration, data: data.into(), config });
            self.next += duration;
            at += size;
        }
        self.pending.drain(..at.min(self.pending.len()));
        Ok(())
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.next = Ticks::ZERO;
    }
}

/// HLS puts a timestamp in an ID3 tag before raw audio.
fn skip_id3(bytes: &[u8]) -> usize {
    match bytes {
        [b'I', b'D', b'3', _, _, _, a, b, c, d, ..] => {
            10 + [a, b, c, d].iter().fold(0, |size, byte| size << 7 | usize::from(**byte & 0x7f))
        }
        _ => 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stereo frame at 48 kHz.
    pub fn frame(data: &[u8]) -> Vec<u8> {
        let size = data.len() + 7;
        let header =
            [0xff, 0xf1, 1 << 6 | 3 << 2, 2 << 6 | (size >> 11) as u8, (size >> 3) as u8, (size << 5) as u8, 0];
        [&header[..], data].concat()
    }

    #[test]
    fn frames_follow_each_other() {
        let mut demuxer = AdtsDemuxer::default();
        let mut frames = Vec::new();
        let bytes = [&b"ID3\x04\0\0\0\0\0\x02xx"[..], &frame(&[1; 5]), &frame(&[2; 9])].concat();
        demuxer.append(&bytes[..20], &mut frames).unwrap();
        assert!(frames.is_empty());
        demuxer.append(&bytes[20..], &mut frames).unwrap();
        assert_eq!((frames[0].data.len(), frames[1].data.len()), (5, 9));
        assert_eq!(frames[1].start, Ticks::from_scale(1024, 48_000));
        assert_eq!(*frames[0].config.description, [0x11, 0x90]);
    }
}
