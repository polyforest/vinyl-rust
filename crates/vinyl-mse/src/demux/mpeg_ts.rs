//! MPEG transport streams, as older HLS uses (ISO/IEC 13818-1). Only their AAC sound is read.

use vinyl_util::Ticks;

use super::{Demux, DemuxError, adts::AdtsDemuxer};
use crate::frame::CodedFrame;

const PACKET: usize = 188;
const SYNC: u8 = 0x47;
const AAC_ADTS: u8 = 0x0f;

#[derive(Default)]
pub struct TsDemuxer {
    pending: Vec<u8>,
    program_map: Option<u16>,
    sound: Option<u16>,
    /// The packetized elementary stream being collected.
    pes: Vec<u8>,
    adts: AdtsDemuxer,
}

impl TsDemuxer {
    fn packet(&mut self, packet: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        let starts = packet[1] & 0x40 != 0;
        let id = u16::from(packet[1] & 0x1f) << 8 | u16::from(packet[2]);
        let adaptation = if packet[3] & 0x20 != 0 { 1 + usize::from(packet[4]) } else { 0 };
        if packet[3] & 0x10 == 0 {
            return Ok(());
        }
        let Some(payload) = packet.get(4 + adaptation..) else { return Ok(()) };
        if id == 0 && starts {
            self.program_map = table(payload).and_then(program_map).or(self.program_map);
        } else if Some(id) == self.program_map && starts {
            self.sound = table(payload).and_then(sound).or(self.sound);
        } else if Some(id) == self.sound {
            if starts {
                self.finish(frames)?;
            }
            self.pes.extend_from_slice(payload);
            // Sound usually says how long its packet is, so the last one needs no successor.
            if let [_, _, _, _, high, low, ..] = self.pes[..] {
                let length = usize::from(high) << 8 | usize::from(low);
                if length > 0 && self.pes.len() >= length + 6 {
                    self.finish(frames)?;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        let pes = std::mem::take(&mut self.pes);
        let [0, 0, 1, _, _, _, _, flags, header, rest @ ..] = &pes[..] else { return Ok(()) };
        if let (true, [a, b, c, d, e, ..]) = (flags & 0x80 != 0, rest) {
            let [a, b, c, d, e] = [a, b, c, d, e].map(|byte| i64::from(*byte));
            self.adts.next = Ticks::from_scale((a >> 1 & 7) << 30 | b << 22 | (c >> 1) << 15 | d << 7 | e >> 1, 90_000);
        }
        self.adts.append(rest.get(usize::from(*header)..).unwrap_or_default(), frames)
    }
}

/// The contents of a table's section, after the pointer to it, without the checksum.
fn table(payload: &[u8]) -> Option<&[u8]> {
    let section = payload.get(1 + usize::from(*payload.first()?)..)?;
    let length = usize::from(section.get(1)? & 0xf) << 8 | usize::from(*section.get(2)?);
    section.get(8..(3 + length).checked_sub(4)?)
}

fn program_map(section: &[u8]) -> Option<u16> {
    let mut programs = section.as_chunks::<4>().0.iter();
    // Program 0 is the network's own table.
    programs
        .find(|program| program[..2] != [0, 0])
        .map(|program| u16::from(program[2] & 0x1f) << 8 | u16::from(program[3]))
}

fn sound(section: &[u8]) -> Option<u16> {
    let length = |high: u8, low: u8| usize::from(high & 0xf) << 8 | usize::from(low);
    let mut streams = section.get(4 + length(*section.get(2)?, *section.get(3)?)..)?;
    while let [kind, high, low, a, b, rest @ ..] = streams {
        if *kind == AAC_ADTS {
            return Some(u16::from(high & 0x1f) << 8 | u16::from(*low));
        }
        streams = rest.get(length(*a, *b)..)?;
    }
    None
}

impl Demux for TsDemuxer {
    fn append(&mut self, bytes: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let (packets, rest) = pending.as_chunks::<PACKET>();
        for packet in packets {
            if packet[0] != SYNC {
                return Err(DemuxError::Malformed("a transport packet has no sync byte"));
            }
            self.packet(packet, frames)?;
        }
        self.pending = rest.to_vec();
        Ok(())
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.pes.clear();
        self.adts.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::{super::adts::tests::frame, *};

    fn packet(id: u16, payload: &[u8]) -> Vec<u8> {
        let filler = PACKET - 4 - payload.len();
        let mut packet = vec![SYNC, 0x40 | (id >> 8) as u8, id as u8, if filler > 0 { 0x30 } else { 0x10 }];
        if filler > 0 {
            packet.push(filler as u8 - 1);
            packet.resize(4 + filler, 0);
        }
        packet.extend(payload);
        packet
    }

    #[test]
    fn sound_comes_out_with_its_time() {
        let program = [&[0, 0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xe1, 0][..], &[0; 4]].concat();
        let map = [
            &[0, 2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 0][..],
            &[0x1b, 0xe1, 1, 0xf0, 0, AAC_ADTS, 0xe1, 2, 0xf0, 0],
            &[0; 4],
        ]
        .concat();
        // 90000 as a timestamp: one second.
        let mut pes = vec![0, 0, 1, 0xc0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 5, 0xbf, 0x20 | 0x01];
        pes.extend(frame(&[7; 20]));
        pes[5] = pes.len() as u8 - 6;
        let bytes = [packet(0, &program), packet(0x100, &map), packet(0x102, &pes)].concat();
        let mut frames = Vec::new();
        TsDemuxer::default().append(&bytes, &mut frames).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(*frames[0].data, [7; 20]);
        assert_eq!(frames[0].start, Ticks::from_seconds(1.0));
    }
}
