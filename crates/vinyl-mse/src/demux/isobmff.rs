//! MP4: initialization segments and movie fragments (ISO/IEC 14496-12).

use std::sync::Arc;

use symphonia::core::codecs::audio::{AudioCodecId, well_known};
use vinyl_util::Ticks;

use super::{Demux, DemuxError, reader::Reader};
use crate::frame::{CodedFrame, DecoderConfig};

const TRUNCATED: DemuxError = DemuxError::Malformed("a box ends too soon");

/// How an edit list places a track: the encoder's lead-in is cut off by starting later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    /// Added to every timestamp of the track.
    pub shift: Ticks,
    /// How much of the track plays.
    pub duration: Option<Ticks>,
}

/// What an initialization segment says about its sound.
#[derive(Clone, Debug)]
pub struct Movie {
    pub track: u32,
    pub timescale: u32,
    pub edit: Edit,
    pub config: Arc<DecoderConfig>,
    /// The length of all fragments, if stated.
    pub duration: Option<Ticks>,
    default_duration: u32,
    default_size: u32,
}

struct Box_<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// The header of the box at the start of `bytes`: its type, the header's size and the whole size.
/// `None` when more bytes are needed to tell.
pub(crate) fn header(bytes: &[u8]) -> Option<([u8; 4], usize, u64)> {
    let mut reader = Reader(bytes);
    let size = reader.u32().ok()?;
    let kind = reader.take(4).ok()?.try_into().ok()?;
    match size {
        1 => Some((kind, 16, reader.u64().ok()?)),
        size => Some((kind, 8, size.into())),
    }
}

fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = Box_<'_>> {
    std::iter::from_fn(move || {
        let (kind, start, size) = header(bytes)?;
        // A size of 0 means the rest.
        let size = if size == 0 { bytes.len() } else { usize::try_from(size).ok()? };
        let body = bytes.get(start..size.min(bytes.len()))?;
        bytes = bytes.get(size..).unwrap_or_default();
        Some(Box_ { kind, body })
    })
}

fn child<'a>(bytes: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(bytes, |bytes, kind| boxes(bytes).find(|found| found.kind == **kind).map(|found| found.body))
}

/// Reads the version and flags that start a "full" box.
fn full(body: &[u8]) -> Result<(u8, u32, Reader<'_>), DemuxError> {
    let mut reader = Reader(body);
    let word = reader.u32()?;
    Ok(((word >> 24) as u8, word & 0xff_ffff, reader))
}

/// The edit of the first sound track of a `moov` box's contents.
pub fn movie_edit(moov: &[u8]) -> Option<Edit> {
    let trak = sound_track(moov)?;
    let (timescale, _) = media_header(trak).ok()?;
    edit(moov, trak, timescale).ok()
}

fn sound_track(moov: &[u8]) -> Option<&[u8]> {
    boxes(moov)
        .filter(|found| &found.kind == b"trak")
        .map(|found| found.body)
        .find(|trak| child(trak, &[b"mdia", b"hdlr"]).and_then(|hdlr| hdlr.get(8..12)) == Some(b"soun"))
}

fn media_header(trak: &[u8]) -> Result<(u32, u64), DemuxError> {
    let mdhd = child(trak, &[b"mdia", b"mdhd"]).ok_or(DemuxError::Malformed("a track has no mdhd"))?;
    let (version, _, mut reader) = full(mdhd)?;
    let wide = version == 1;
    reader.sized(wide)?;
    reader.sized(wide)?;
    let timescale = reader.u32()?;
    if timescale == 0 {
        return Err(DemuxError::Malformed("a timescale of 0"));
    }
    Ok((timescale, reader.sized(wide)?))
}

fn movie_timescale(moov: &[u8]) -> Result<u32, DemuxError> {
    let mvhd = child(moov, &[b"mvhd"]).ok_or(DemuxError::Malformed("a movie has no mvhd"))?;
    let (version, _, mut reader) = full(mvhd)?;
    reader.sized(version == 1)?;
    reader.sized(version == 1)?;
    reader.u32()
}

fn edit(moov: &[u8], trak: &[u8], timescale: u32) -> Result<Edit, DemuxError> {
    let Some(elst) = child(trak, &[b"edts", b"elst"]) else { return Ok(Edit::default()) };
    let movie_timescale = movie_timescale(moov)?;
    let (version, _, mut reader) = full(elst)?;
    let wide = version == 1;
    let mut shift = Ticks::ZERO;
    for _ in 0..reader.u32()? {
        let length = Ticks::from_scale(reader.sized(wide)? as i64, movie_timescale);
        let media = reader.sized(wide)?;
        let media = if wide { media as i64 } else { i64::from(media as u32 as i32) };
        reader.u32()?;
        if media < 0 {
            // Silence before the track begins.
            shift += length;
            continue;
        }
        // Only one stretch of the track plays; more would be a cut of the recording.
        let duration = (length > Ticks::ZERO).then_some(length);
        return Ok(Edit { shift: shift - Ticks::from_scale(media, timescale), duration });
    }
    Ok(Edit { shift, duration: None })
}

impl Movie {
    /// Reads the contents of a `moov` box.
    pub fn parse(moov: &[u8]) -> Result<Self, DemuxError> {
        let trak = sound_track(moov).ok_or(DemuxError::Unsupported("there is no sound track".into()))?;
        let (version, _, mut tkhd) = full(child(trak, &[b"tkhd"]).ok_or(TRUNCATED)?)?;
        tkhd.sized(version == 1)?;
        tkhd.sized(version == 1)?;
        let track = tkhd.u32()?;
        let (timescale, _) = media_header(trak)?;
        let stsd = child(trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or(TRUNCATED)?;
        let entry = boxes(stsd.get(8..).ok_or(TRUNCATED)?).next().ok_or(TRUNCATED)?;
        let mut movie = Self {
            track,
            timescale,
            edit: edit(moov, trak, timescale)?,
            config: Arc::new(sample_entry(&entry)?),
            duration: None,
            default_duration: 0,
            default_size: 0,
        };
        let Some(mvex) = child(moov, &[b"mvex"]) else { return Ok(movie) };
        for found in boxes(mvex) {
            let (version, _, mut reader) = full(found.body)?;
            match &found.kind {
                b"mehd" => {
                    let length = reader.sized(version == 1)? as i64;
                    movie.duration = Some(Ticks::from_scale(length, movie_timescale(moov)?));
                }
                b"trex" if reader.u32()? == track => {
                    reader.u32()?;
                    movie.default_duration = reader.u32()?;
                    movie.default_size = reader.u32()?;
                }
                _ => {}
            }
        }
        Ok(movie)
    }
}

fn sample_entry(entry: &Box_) -> Result<DecoderConfig, DemuxError> {
    let mut reader = Reader(entry.body);
    reader.take(8)?;
    let version = reader.u16()?;
    reader.take(6)?;
    let channels = reader.u16()?;
    reader.take(6)?;
    let sample_rate = reader.u32()? >> 16;
    // QuickTime put more fields before the boxes.
    reader.take(match version {
        1 => 16,
        2 => 36,
        _ => 0,
    })?;
    let find = |kind| child(reader.0, &[kind]).ok_or(DemuxError::Malformed("the codec is not described"));
    let config =
        |codec, description: Vec<u8>| DecoderConfig { codec, sample_rate, channels, description: description.into() };
    match &entry.kind {
        b"Opus" => {
            let description = opus_head(find(b"dOps")?)?;
            Ok(DecoderConfig { sample_rate: 48_000, ..config(well_known::CODEC_ID_OPUS, description) })
        }
        b"fLaC" => {
            // After the version and the metadata block's header comes STREAMINFO.
            let info = find(b"dfLa")?.get(8..42).ok_or(TRUNCATED)?;
            Ok(config(well_known::CODEC_ID_FLAC, info.to_vec()))
        }
        b"mp4a" => {
            let (codec, description) = elementary_stream(find(b"esds")?)?;
            Ok(config(codec, description))
        }
        kind => Err(DemuxError::Unsupported(format!("sample entry {}", String::from_utf8_lossy(kind)))),
    }
}

/// Turns a `dOps` box into the `OpusHead` packet of RFC 7845, which has its bytes the other way.
fn opus_head(dops: &[u8]) -> Result<Vec<u8>, DemuxError> {
    let mut reader = Reader(dops);
    reader.u8()?;
    let mut head = b"OpusHead\x01".to_vec();
    head.push(reader.u8()?);
    head.extend(reader.u16()?.to_le_bytes());
    head.extend(reader.u32()?.to_le_bytes());
    head.extend(reader.u16()?.to_le_bytes());
    head.extend(reader.0);
    Ok(head)
}

/// The codec and its description from an `esds` box (ISO/IEC 14496-1, 7.2.6).
fn elementary_stream(esds: &[u8]) -> Result<(AudioCodecId, Vec<u8>), DemuxError> {
    fn descriptor<'a>(reader: &mut Reader<'a>) -> Result<(u8, Reader<'a>), DemuxError> {
        let tag = reader.u8()?;
        let mut length = 0;
        for _ in 0..4 {
            let byte = reader.u8()?;
            length = length << 7 | usize::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok((tag, Reader(reader.take(length.min(reader.0.len()))?)))
    }
    let (_, _, mut reader) = full(esds)?;
    let (_, mut stream) = descriptor(&mut reader)?;
    stream.u16()?;
    let flags = stream.u8()?;
    if flags & 0x80 != 0 {
        stream.u16()?;
    }
    if flags & 0x40 != 0 {
        let length = stream.u8()?;
        stream.take(length.into())?;
    }
    if flags & 0x20 != 0 {
        stream.u16()?;
    }
    let (_, mut decoder) = descriptor(&mut stream)?;
    let object = decoder.u8()?;
    decoder.take(12)?;
    match object {
        0x40 | 0x66..=0x68 => {
            let (_, specific) = descriptor(&mut decoder)?;
            Ok((well_known::CODEC_ID_AAC, specific.0.to_vec()))
        }
        0x69 | 0x6b => Ok((well_known::CODEC_ID_MP3, Vec::new())),
        other => Err(DemuxError::Unsupported(format!("MPEG-4 object type {other:#x}"))),
    }
}

/// Which parts of a file its segments are, from a `sidx` box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentIndex {
    pub timescale: u32,
    /// When the first segment starts.
    pub start: i64,
    /// How many bytes after the index the first segment is.
    pub first_offset: u64,
    /// The size in bytes and the duration of each segment.
    pub references: Vec<(u32, u32)>,
}

/// Reads the `sidx` box among some boxes.
pub fn segment_index(bytes: &[u8]) -> Result<SegmentIndex, DemuxError> {
    let sidx = child(bytes, &[b"sidx"]).ok_or(DemuxError::Malformed("there is no segment index"))?;
    let (version, _, mut reader) = full(sidx)?;
    reader.u32()?;
    let timescale = reader.u32()?;
    if timescale == 0 {
        return Err(DemuxError::Malformed("a timescale of 0"));
    }
    let start = reader.sized(version == 1)? as i64;
    let first_offset = reader.sized(version == 1)?;
    reader.u16()?;
    let count = reader.u16()?;
    let references = (0..count)
        .map(|_| {
            let size = reader.u32()?;
            let duration = reader.u32()?;
            reader.u32()?;
            if size >> 31 == 1 {
                return Err(DemuxError::Unsupported("an index of indexes".into()));
            }
            Ok((size, duration))
        })
        .collect::<Result<_, _>>()?;
    Ok(SegmentIndex { timescale, start, first_offset, references })
}

/// Where a fragment's samples are in the bytes that follow it.
struct Sample {
    offset: u64,
    size: u32,
    start: Ticks,
    duration: Ticks,
}

/// Reads fragmented MP4 as it arrives.
#[derive(Default)]
pub struct FragmentDemuxer {
    movie: Option<Movie>,
    /// Bytes of boxes that are not complete yet.
    pending: Vec<u8>,
    /// The samples of the last fragment, counted from the start of its `moof`.
    samples: Vec<Sample>,
    /// How far the next box is from that start.
    distance: u64,
    /// Where the last fragment ended, for those that do not say when they start.
    next_start: i64,
}

impl FragmentDemuxer {
    fn fragment(&mut self, moof: &[u8], size: u64) -> Result<(), DemuxError> {
        let movie = self.movie.as_ref().ok_or(DemuxError::Malformed("a fragment comes before its initialization"))?;
        self.samples.clear();
        self.distance = size;
        for traf in boxes(moof).filter(|found| &found.kind == b"traf") {
            let (_, flags, mut tfhd) = full(child(traf.body, &[b"tfhd"]).ok_or(TRUNCATED)?)?;
            if tfhd.u32()? != movie.track {
                continue;
            }
            // Counted from the start of a file that may not be here; every packager for streaming
            // counts from the moof instead.
            if flags & 0x1 != 0 {
                tfhd.u64()?;
            }
            if flags & 0x2 != 0 {
                tfhd.u32()?;
            }
            let duration = if flags & 0x8 != 0 { tfhd.u32()? } else { movie.default_duration };
            let size = if flags & 0x10 != 0 { tfhd.u32()? } else { movie.default_size };
            let mut time = match child(traf.body, &[b"tfdt"]) {
                Some(tfdt) => {
                    let (version, _, mut tfdt) = full(tfdt)?;
                    tfdt.sized(version == 1)? as i64
                }
                None => self.next_start,
            };
            let mut offset = self.distance + 8;
            for trun in boxes(traf.body).filter(|found| &found.kind == b"trun") {
                let (_, flags, mut trun) = full(trun.body)?;
                let count = trun.u32()?;
                if flags & 0x1 != 0 {
                    offset = u64::from(trun.u32()?);
                }
                if flags & 0x4 != 0 {
                    trun.u32()?;
                }
                for _ in 0..count {
                    let duration = if flags & 0x100 != 0 { trun.u32()? } else { duration };
                    let size = if flags & 0x200 != 0 { trun.u32()? } else { size };
                    if flags & 0x400 != 0 {
                        trun.u32()?;
                    }
                    let delay = if flags & 0x800 != 0 { trun.u32()? as i32 } else { 0 };
                    if size == 0 && duration == 0 {
                        return Err(DemuxError::Malformed("a sample without size or duration"));
                    }
                    let at = |time| Ticks::from_scale(time, movie.timescale);
                    let start = time + i64::from(delay);
                    self.samples.push(Sample {
                        offset,
                        size,
                        start: at(start) + movie.edit.shift,
                        duration: at(start + i64::from(duration)) - at(start),
                    });
                    offset += u64::from(size);
                    time += i64::from(duration);
                }
            }
            self.next_start = time;
        }
        Ok(())
    }

    fn media(&mut self, mdat: &[u8], header: usize, frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        let Some(movie) = &self.movie else {
            return Err(DemuxError::Malformed("data comes before its initialization"));
        };
        let body = self.distance + header as u64;
        for sample in &self.samples {
            // Samples may be spread over several mdat boxes.
            let Some(start) = sample.offset.checked_sub(body).and_then(|start| usize::try_from(start).ok()) else {
                continue;
            };
            let Some(data) = mdat.get(start..start + sample.size as usize) else { continue };
            frames.push(CodedFrame {
                start: sample.start,
                duration: sample.duration,
                data: data.into(),
                config: movie.config.clone(),
            });
        }
        Ok(())
    }
}

impl Demux for FragmentDemuxer {
    fn append(&mut self, bytes: &[u8], frames: &mut Vec<CodedFrame>) -> Result<(), DemuxError> {
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let mut rest = pending.as_slice();
        while let Some((kind, start, size)) = header(rest) {
            if !kind.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') || (size as usize) < start {
                return Err(DemuxError::Malformed("this is not a box"));
            }
            let Some(whole) = usize::try_from(size).ok().and_then(|size| rest.get(..size)) else { break };
            let body = &whole[start..];
            match &kind {
                b"moov" => {
                    self.movie = Some(Movie::parse(body)?);
                    self.samples.clear();
                    self.next_start = 0;
                }
                b"moof" => self.fragment(body, size)?,
                b"mdat" => {
                    self.media(body, start, frames)?;
                    self.distance += size;
                }
                _ => self.distance += size,
            }
            rest = &rest[whole.len()..];
        }
        self.pending = rest.to_vec();
        Ok(())
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.samples.clear();
    }

    fn duration(&self) -> Option<f64> {
        Some(self.movie.as_ref()?.duration?.seconds())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_be_bytes()).collect()
    }

    /// An initialization segment for Opus with 312 samples of lead-in.
    pub fn opus_init() -> Vec<u8> {
        let dops = boxed(b"dOps", &[0, 2, 1, 56, 0, 0, 0xbb, 0x80, 0, 0, 0]);
        let mut entry = vec![0; 28];
        entry[17] = 2;
        entry[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
        entry.extend(dops);
        let stsd = boxed(b"stsd", &[words(&[0, 1]), boxed(b"Opus", &entry)].concat());
        let minf = boxed(b"minf", &boxed(b"stbl", &stsd));
        let hdlr = boxed(b"hdlr", &[&words(&[0, 0])[..], b"soun", &[0; 13]].concat());
        let mdhd = boxed(b"mdhd", &words(&[0, 0, 0, 48_000, 0, 0]));
        let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat());
        let elst = boxed(b"edts", &boxed(b"elst", &words(&[0, 1, 0, 312, 1 << 16])));
        let trak = boxed(b"trak", &[boxed(b"tkhd", &words(&[7, 0, 0, 1])), mdia, elst].concat());
        let mvhd = boxed(b"mvhd", &words(&[0, 0, 0, 1000, 0]));
        let trex = boxed(b"trex", &words(&[0, 1, 1, 960, 0, 0]));
        let mvex = boxed(b"mvex", &[boxed(b"mehd", &words(&[0, 2500])), trex].concat());
        boxed(b"moov", &[mvhd, trak, mvex].concat())
    }

    /// A media segment with a frame for each byte of `data`, that byte four times.
    pub fn segment(time: u32, data: &[u8]) -> Vec<u8> {
        let tfhd = boxed(b"tfhd", &words(&[0x2_0000, 1]));
        let tfdt = boxed(b"tfdt", &words(&[0, time]));
        let sizes = vec![4; data.len()];
        let moof = |offset| {
            let trun = boxed(b"trun", &words(&[&[0x201, data.len() as u32, offset], &sizes[..]].concat()));
            boxed(b"moof", &boxed(b"traf", &[tfhd.clone(), tfdt.clone(), trun].concat()))
        };
        let moof = moof(moof(0).len() as u32 + 8);
        let mdat: Vec<u8> = data.iter().flat_map(|byte| [*byte; 4]).collect();
        [moof, boxed(b"mdat", &mdat)].concat()
    }

    #[test]
    fn frames_carry_their_time_without_the_lead_in() {
        let mut demuxer = FragmentDemuxer::default();
        let mut frames = Vec::new();
        demuxer.append(&opus_init(), &mut frames).unwrap();
        assert_eq!(demuxer.duration(), Some(2.5));
        demuxer.append(&segment(96_000, &[5, 6]), &mut frames).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].start, Ticks::from_scale(96_000 - 312, 48_000));
        assert_eq!(frames[1].start, frames[0].end());
        assert_eq!(*frames[1].data, [6; 4]);
        assert_eq!(&frames[0].config.description[..12], b"OpusHead\x01\x02\x38\x01");
    }

    #[test]
    fn segments_may_arrive_byte_by_byte() {
        let mut demuxer = FragmentDemuxer::default();
        let mut frames = Vec::new();
        for byte in [opus_init(), segment(0, &[1, 2, 3]), segment(2880, &[4])].concat() {
            demuxer.append(&[byte], &mut frames).unwrap();
        }
        assert_eq!(frames.iter().map(|frame| frame.data[0]).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    #[test]
    fn nonsense_is_refused_without_panicking() {
        let init = opus_init();
        for i in 0..init.len() {
            let mut broken = init.clone();
            broken[i] ^= 0xff;
            let _ = FragmentDemuxer::default().append(&broken, &mut Vec::new());
        }
        assert!(FragmentDemuxer::default().append(&[0, 0, 0, 9, 1, 2, 3, 4, 0], &mut Vec::new()).is_err());
        assert!(FragmentDemuxer::default().append(&segment(0, &[1]), &mut Vec::new()).is_err());
    }
}
