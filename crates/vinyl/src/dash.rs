//! Turns DASH manifests into timelines.

use std::sync::Arc;

use vinyl_mpd_parser::{ContentType, Manifest, Period, Representation, SegmentUrl, Segments, Timing, fill_template};
use vinyl_mse::is_type_supported;
use vinyl_util::{ByteRange, uri::resolve};

use crate::{
    fetch::Request,
    timeline::{Encoding, Index, Placement, Quality, Segment, Timeline},
};

pub(crate) fn timeline(uri: &str, manifest: &Manifest) -> Result<Timeline, String> {
    if manifest.dynamic {
        return Err("live DASH is not supported".into());
    }
    let base = rebase(uri, &manifest.base_urls);
    let periods = (manifest.periods.iter())
        .map(|period| {
            let encodings = encodings(&rebase(&base, &period.base_urls), period)?;
            Ok(crate::timeline::Period {
                start: period.start,
                end: period.end.ok_or("the manifest does not say how long it is")?,
                encodings,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Timeline { periods, duration: manifest.duration })
}

fn rebase(base: &str, urls: &[String]) -> String {
    urls.first().map_or_else(|| base.to_owned(), |url| resolve(base, url))
}

fn encodings(base: &str, period: &Period) -> Result<Vec<Encoding>, String> {
    let mut encodings = Vec::new();
    let sets = period.adaptation_sets.iter().enumerate();
    for (group, set) in sets.filter(|(_, set)| !set.protected) {
        // Sets that may be switched between count as one.
        let group = (period.adaptation_sets.iter())
            .position(|other| other.id.as_ref().is_some_and(|id| set.switching_ids.contains(id)))
            .map_or(group, |other| other.min(group));
        let base = rebase(base, &set.base_urls);
        for representation in set.representations.iter().filter(|other| other.content_type == ContentType::Audio) {
            let mime = match &representation.codecs {
                Some(codecs) => format!("{}; codecs=\"{codecs}\"", representation.mime_type),
                None => representation.mime_type.clone(),
            };
            if !is_type_supported(&mime) {
                log::info!("skipping {}, which is {mime}", representation.id);
                continue;
            }
            let quality = Quality {
                id: representation.id.clone(),
                bandwidth: representation.bandwidth,
                codecs: representation.codecs.clone(),
                sample_rate: representation.sample_rate,
                mime,
                group,
            };
            let index = index(&rebase(&base, &representation.base_urls), period, representation)?;
            encodings.push(Encoding { quality, index });
        }
    }
    // One group plays: that of the first set, as the manifest's author ordered them.
    if let Some(first) = encodings.iter().map(|encoding| encoding.quality.group).min() {
        encodings.retain(|encoding| encoding.quality.group == first);
    }
    encodings.sort_by_key(|encoding| std::cmp::Reverse(encoding.quality.bandwidth));
    Ok(encodings)
}

fn index(base: &str, period: &Period, representation: &Representation) -> Result<Index, String> {
    let fill = |pattern: &str, number, time| {
        resolve(base, &fill_template(pattern, &representation.id, representation.bandwidth, number, time))
    };
    let locate = |url: &SegmentUrl, number, time| Request {
        uri: url.url.as_ref().map_or_else(|| base.to_owned(), |url| fill(url, number, time)),
        range: url.range,
    };
    let (segment_base, times, media): (_, _, Box<dyn Fn(usize, i64) -> Request>) = match &representation.segments {
        Segments::Template { base: segment_base, media, start_number, timing } => {
            let times = times(timing, segment_base, period, None)?;
            let media = move |i: usize, time| Request { uri: fill(media, start_number + i as u64, time), range: None };
            (segment_base, times, Box::new(media))
        }
        Segments::List { base: segment_base, urls, timing } => {
            let times = times(timing, segment_base, period, Some(urls.len()))?;
            (segment_base, times, Box::new(move |i, time| locate(&urls[i], i as u64, time)))
        }
        Segments::Indexed { base: segment_base, index_range } => {
            let initialization = segment_base.initialization.as_ref().map(|url| locate(url, 0, 0));
            return Ok(indexed(base, period, segment_base, *index_range, initialization));
        }
        Segments::Whole => return Err(format!("{} has no segments", representation.id)),
    };
    let initialization = segment_base.initialization.as_ref().map(|url| locate(url, 0, 0));
    let clock = Clock::new(period, segment_base.presentation_time_offset, segment_base.timescale);
    let segments = times
        .windows(2)
        .enumerate()
        .map(|(i, times)| clock.segment(times[0], times[1], media(i, times[0]), initialization.clone()));
    Ok(Index::Known(segments.filter(|segment| segment.end > segment.start).collect()))
}

/// Turns media times into those of the presentation.
struct Clock {
    offset: f64,
    timescale: f64,
    start: f64,
    end: f64,
}

impl Clock {
    fn new(period: &Period, media_start: i64, timescale: u32) -> Self {
        let timescale = f64::from(timescale);
        let offset = period.start - media_start as f64 / timescale;
        Self { offset, timescale, start: period.start, end: period.end.unwrap_or(f64::INFINITY) }
    }

    fn segment(&self, from: i64, to: i64, media: Request, initialization: Option<Request>) -> Segment {
        let at = |time: i64| time as f64 / self.timescale + self.offset;
        Segment {
            start: at(from).max(self.start),
            end: at(to).min(self.end),
            media,
            initialization,
            placement: Placement::Offset(self.offset),
        }
    }
}

/// When each segment starts, in units of the timescale, and at last when the final one ends.
fn times(
    timing: &Timing,
    base: &vinyl_mpd_parser::SegmentBase,
    period: &Period,
    count: Option<usize>,
) -> Result<Vec<i64>, String> {
    // The end of the period in media time.
    let end = period
        .end
        .map(|end| base.presentation_time_offset + ((end - period.start) * f64::from(base.timescale)).round() as i64);
    /// More would be a mistake, or an attempt to exhaust memory.
    const MOST: usize = 1_000_000;
    let mut times = Vec::new();
    match timing {
        Timing::Fixed(duration) => {
            let duration = i64::try_from(*duration).map_err(|error| error.to_string())?;
            let end = end.ok_or("the manifest does not say how long it is")?;
            let mut time = base.presentation_time_offset;
            while time < end && count.is_none_or(|count| times.len() < count) && times.len() < MOST {
                times.push(time);
                time += duration;
            }
            times.push(time.min(end));
        }
        Timing::Timeline(runs) => {
            let mut time = 0;
            for (i, run) in runs.iter().enumerate() {
                time = run.start.unwrap_or(time);
                let duration = i64::try_from(run.duration.max(1)).map_err(|error| error.to_string())?;
                let until = runs.get(i + 1).and_then(|next| next.start).or(end);
                let mut repeats = 0;
                while times.len() < MOST
                    && if run.repeat < 0 { until.is_some_and(|until| time < until) } else { repeats <= run.repeat }
                {
                    times.push(time);
                    time = time.saturating_add(duration);
                    repeats += 1;
                }
            }
            times.push(time);
        }
    }
    Ok(times)
}

/// A single file, whose `sidx` box lists the segments.
fn indexed(
    base: &str,
    period: &Period,
    segment_base: &vinyl_mpd_parser::SegmentBase,
    range: ByteRange,
    initialization: Option<Request>,
) -> Index {
    let request = Request { uri: base.to_owned(), range: Some(range) };
    let (uri, period, media_start) = (base.to_owned(), period.clone(), segment_base.presentation_time_offset);
    let after = range.end.map_or(0, |end| end + 1);
    let parse = move |bytes: &[u8]| {
        let index = vinyl_mse::demux::segment_index(bytes).map_err(|error| error.to_string())?;
        let clock = Clock::new(&period, media_start, index.timescale);
        let mut at = after + index.first_offset;
        let mut time = index.start;
        let segments = index.references.iter().map(|&(size, duration)| {
            let media = Request { uri: uri.clone(), range: Some(ByteRange::of_length(at, size.into())) };
            at += u64::from(size);
            time += i64::from(duration);
            clock.segment(time - i64::from(duration), time, media, initialization.clone())
        });
        Ok(segments.collect())
    };
    Index::Remote { request, parse: Arc::new(parse) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::segment_at;

    fn segments(inner: &str) -> Vec<Segment> {
        let xml = format!(
            r#"<MPD mediaPresentationDuration="PT15S"><Period duration="PT5S"/><Period>
               <BaseURL>music/</BaseURL><AdaptationSet contentType="audio">
               <Representation id="a" bandwidth="1" mimeType="audio/mp4" codecs="opus">{inner}
               </Representation></AdaptationSet></Period></MPD>"#
        );
        let manifest = vinyl_mpd_parser::parse(&xml).unwrap();
        let timeline = timeline("https://example.com/a/track.mpd", &manifest).unwrap();
        assert_eq!(timeline.duration, Some(15.0));
        let Index::Known(segments) = &timeline.periods[1].encodings[0].index else { panic!("not known") };
        segments.clone()
    }

    #[test]
    fn fixed_durations_fill_the_period() {
        let segments = segments(
            r#"<SegmentTemplate timescale="10" duration="40" presentationTimeOffset="20" startNumber="5"
               initialization="i.mp4" media="$Number$.m4s"/>"#,
        );
        let spans: Vec<_> = segments.iter().map(|segment| (segment.start, segment.end)).collect();
        assert_eq!(spans, [(5.0, 9.0), (9.0, 13.0), (13.0, 15.0)]);
        assert_eq!(segments[1].media.uri, "https://example.com/a/music/6.m4s");
        assert_eq!(segments[1].initialization.as_ref().unwrap().uri, "https://example.com/a/music/i.mp4");
        // Media time 2 s is where the period starts, at 5 s.
        assert_eq!(segments[0].placement, Placement::Offset(3.0));
        assert_eq!(segment_at(&segments, 5.0), Some(0));
        assert_eq!(segment_at(&segments, 8.9999), Some(1));
        assert_eq!(segment_at(&segments, 15.0), None);
    }

    #[test]
    fn a_negative_repeat_goes_on_to_the_end() {
        let segments = segments(
            r#"<SegmentTemplate timescale="1" media="$Time$"><SegmentTimeline><S t="0" d="1" r="1"/>
               <S d="3" r="-1"/></SegmentTimeline></SegmentTemplate>"#,
        );
        let uris: Vec<_> = segments.iter().map(|segment| segment.media.uri.rsplit('/').next().unwrap()).collect();
        assert_eq!(uris, ["0", "1", "2", "5", "8"]);
        assert_eq!(segments[4].end, 15.0);
    }
}
