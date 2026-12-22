//! Reads MPEG-DASH manifests (ISO/IEC 23009-1): the parts that players of on-demand media need.
//!
//! What a period or an adaptation set says about segments is already merged into each
//! [`Representation`], and so are the attributes they share.

mod duration;

use std::fmt;

use roxmltree::{Document, Node};
use vinyl_util::ByteRange;

pub use duration::parse_duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// A live manifest changes over time (`type="dynamic"`).
    pub dynamic: bool,
    /// How long the whole presentation lasts, in seconds.
    pub duration: Option<f64>,
    pub min_buffer_time: f64,
    pub base_urls: Vec<String>,
    pub periods: Vec<Period>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Period {
    pub id: Option<String>,
    /// In seconds from the start of the presentation.
    pub start: f64,
    /// Unknown at the live edge.
    pub end: Option<f64>,
    pub base_urls: Vec<String>,
    pub adaptation_sets: Vec<AdaptationSet>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdaptationSet {
    pub id: Option<String>,
    pub language: Option<String>,
    pub base_urls: Vec<String>,
    /// Sets the player may change to in the middle (`adaptation-set-switching`).
    pub switching_ids: Vec<String>,
    /// Content is encrypted.
    pub protected: bool,
    pub representations: Vec<Representation>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Representation {
    pub id: String,
    /// Bits a second.
    pub bandwidth: u64,
    pub content_type: ContentType,
    pub mime_type: String,
    pub codecs: Option<String>,
    pub sample_rate: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub base_urls: Vec<String>,
    pub segments: Segments,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentType {
    Audio,
    Video,
    Text,
    Other,
}

/// Where a representation's segments are.
#[derive(Clone, Debug, PartialEq)]
pub enum Segments {
    /// Addresses made from a pattern.
    Template { base: SegmentBase, media: String, start_number: u64, timing: Timing },
    /// One address after another.
    List { base: SegmentBase, urls: Vec<SegmentUrl>, timing: Timing },
    /// A single file with an index inside.
    Indexed { base: SegmentBase, index_range: ByteRange },
    /// A single file.
    Whole,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentBase {
    pub timescale: u32,
    /// The media time, in units of the timescale, at which the period starts.
    pub presentation_time_offset: i64,
    /// Where the initialization segment is; the pattern of a template is not filled in yet.
    pub initialization: Option<SegmentUrl>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentUrl {
    pub url: Option<String>,
    pub range: Option<ByteRange>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Timing {
    /// Every segment lasts this long, in units of the timescale.
    Fixed(u64),
    /// Start and duration of runs of segments.
    Timeline(Vec<Run>),
}

/// Segments of equal length after each other (`S`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub start: Option<i64>,
    pub duration: u64,
    /// How many more follow the first. Negative: until the next run or the end of the period.
    pub repeat: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "invalid DASH manifest: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

fn error(message: impl Into<String>) -> ParseError {
    ParseError(message.into())
}

pub fn parse(xml: &str) -> Result<Manifest, ParseError> {
    let document = Document::parse(xml).map_err(|cause| error(cause.to_string()))?;
    let mpd = document.root_element();
    if mpd.tag_name().name() != "MPD" {
        return Err(error("the root element is not MPD"));
    }
    let duration = seconds(mpd, "mediaPresentationDuration")?;
    let nodes: Vec<Node> = children(mpd, "Period").collect();
    let mut periods: Vec<Period> = Vec::with_capacity(nodes.len());
    let mut next_start = 0.0;
    for (i, &node) in nodes.iter().enumerate() {
        let start = seconds(node, "start")?.unwrap_or(next_start);
        let end = match (seconds(node, "duration")?, nodes.get(i + 1)) {
            (Some(length), _) => Some(start + length),
            (None, Some(&next)) => seconds(next, "start")?,
            (None, None) => duration,
        };
        next_start = end.unwrap_or(start);
        periods.push(period(node, start, end)?);
    }
    Ok(Manifest {
        dynamic: mpd.attribute("type") == Some("dynamic"),
        duration: duration.or_else(|| periods.last()?.end),
        min_buffer_time: seconds(mpd, "minBufferTime")?.unwrap_or(0.0),
        base_urls: base_urls(mpd),
        periods,
    })
}

fn period(node: Node, start: f64, end: Option<f64>) -> Result<Period, ParseError> {
    let adaptation_sets =
        children(node, "AdaptationSet").map(|set| adaptation_set(node, set)).collect::<Result<_, _>>()?;
    Ok(Period { id: owned(node, "id"), start, end, base_urls: base_urls(node), adaptation_sets })
}

fn adaptation_set(period: Node, node: Node) -> Result<AdaptationSet, ParseError> {
    let representations = children(node, "Representation")
        .map(|representation| self::representation([representation, node, period]))
        .collect::<Result<Vec<_>, _>>()?;
    let switching_ids = children(node, "SupplementalProperty")
        .filter(|property| property.attribute("schemeIdUri") == Some("urn:mpeg:dash:adaptation-set-switching:2016"))
        .filter_map(|property| property.attribute("value"))
        .flat_map(|ids| ids.split(',').map(|id| id.trim().to_owned()))
        .collect();
    let protected = node.descendants().any(|child| child.tag_name().name() == "ContentProtection");
    Ok(AdaptationSet {
        id: owned(node, "id"),
        language: owned(node, "lang"),
        base_urls: base_urls(node),
        switching_ids,
        protected,
        representations,
    })
}

/// `lineage` is the representation, then its adaptation set, then its period.
fn representation(lineage: [Node; 3]) -> Result<Representation, ParseError> {
    let [node, set, _] = lineage;
    let shared = |name| node.attribute(name).or_else(|| set.attribute(name));
    let mime_type = shared("mimeType").unwrap_or_default().to_owned();
    let kind = shared("contentType").or_else(|| mime_type.split('/').next());
    Ok(Representation {
        id: node.attribute("id").ok_or_else(|| error("a Representation has no id"))?.to_owned(),
        bandwidth: number(node, "bandwidth")?.unwrap_or(0),
        content_type: match kind {
            Some("audio") => ContentType::Audio,
            Some("video") => ContentType::Video,
            Some("text") => ContentType::Text,
            _ => ContentType::Other,
        },
        mime_type,
        codecs: shared("codecs").map(str::to_owned),
        sample_rate: shared("audioSamplingRate").and_then(|rate| rate.parse().ok()),
        width: shared("width").and_then(|width| width.parse().ok()),
        height: shared("height").and_then(|height| height.parse().ok()),
        base_urls: base_urls(node),
        segments: segments(lineage)?,
    })
}

/// The same element at every level, the most specific first.
struct Inherited<'a, 'input>(Vec<Node<'a, 'input>>);

impl<'a, 'input> Inherited<'a, 'input> {
    fn find(lineage: [Node<'a, 'input>; 3], name: &str) -> Option<Self> {
        let found: Vec<_> = lineage.into_iter().filter_map(|node| children(node, name).next()).collect();
        (!found.is_empty()).then_some(Self(found))
    }

    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.0.iter().find_map(|node| node.attribute(name))
    }

    fn number<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>, ParseError> {
        self.0.iter().find(|node| node.has_attribute(name)).map_or(Ok(None), |&node| number(node, name))
    }

    fn child(&self, name: &str) -> Option<Node<'a, 'input>> {
        self.0.iter().find_map(|&node| children(node, name).next())
    }

    fn base(&self) -> Result<SegmentBase, ParseError> {
        let element = self.child("Initialization").map(|node| url(node, "sourceURL", "range"));
        let attribute =
            self.attribute("initialization").map(|pattern| SegmentUrl { url: Some(pattern.to_owned()), range: None });
        let timescale = self.number("timescale")?.unwrap_or(1);
        if timescale == 0 {
            return Err(error("timescale is 0"));
        }
        Ok(SegmentBase {
            timescale,
            presentation_time_offset: self.number("presentationTimeOffset")?.unwrap_or(0),
            initialization: element.or(attribute),
        })
    }

    fn timing(&self) -> Result<Timing, ParseError> {
        if let Some(timeline) = self.child("SegmentTimeline") {
            let runs = children(timeline, "S").map(|run| {
                Ok(Run {
                    start: number(run, "t")?,
                    duration: number(run, "d")?.ok_or_else(|| error("S has no duration"))?,
                    repeat: number(run, "r")?.unwrap_or(0),
                })
            });
            return Ok(Timing::Timeline(runs.collect::<Result<_, _>>()?));
        }
        match self.number("duration")? {
            Some(0) | None => Err(error("segments have neither a duration nor a timeline")),
            Some(duration) => Ok(Timing::Fixed(duration)),
        }
    }
}

fn segments(lineage: [Node; 3]) -> Result<Segments, ParseError> {
    if let Some(list) = Inherited::find(lineage, "SegmentList") {
        let urls: Vec<_> = (list.0.iter())
            .map(|&node| children(node, "SegmentURL").map(|node| url(node, "media", "mediaRange")))
            .map(Iterator::collect::<Vec<_>>)
            .find(|urls| !urls.is_empty())
            .ok_or_else(|| error("a SegmentList has no segments"))?;
        return Ok(Segments::List { base: list.base()?, urls, timing: list.timing()? });
    }
    if let Some(template) = Inherited::find(lineage, "SegmentTemplate") {
        let media = template.attribute("media").ok_or_else(|| error("SegmentTemplate has no media"))?;
        return Ok(Segments::Template {
            base: template.base()?,
            media: media.to_owned(),
            start_number: template.number("startNumber")?.unwrap_or(1),
            timing: template.timing()?,
        });
    }
    let Some(single) = Inherited::find(lineage, "SegmentBase") else { return Ok(Segments::Whole) };
    let index = single.attribute("indexRange").and_then(ByteRange::parse);
    Ok(match index {
        Some(index_range) => Segments::Indexed { base: single.base()?, index_range },
        None => Segments::Whole,
    })
}

fn url(node: Node, url: &str, range: &str) -> SegmentUrl {
    SegmentUrl { url: owned(node, url), range: node.attribute(range).and_then(ByteRange::parse) }
}

fn children<'a, 'input>(node: Node<'a, 'input>, name: &str) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children().filter(move |child| child.tag_name().name() == name)
}

fn base_urls(node: Node) -> Vec<String> {
    children(node, "BaseURL").filter_map(|url| Some(url.text()?.trim().to_owned())).collect()
}

fn owned(node: Node, name: &str) -> Option<String> {
    node.attribute(name).map(str::to_owned)
}

fn number<T: std::str::FromStr>(node: Node, name: &str) -> Result<Option<T>, ParseError> {
    let Some(value) = node.attribute(name) else { return Ok(None) };
    value.trim().parse().map(Some).map_err(|_| error(format!("{name}=\"{value}\" is not a number")))
}

fn seconds(node: Node, name: &str) -> Result<Option<f64>, ParseError> {
    let Some(value) = node.attribute(name) else { return Ok(None) };
    parse_duration(value).map(Some).ok_or_else(|| error(format!("{name}=\"{value}\" is not a duration")))
}

/// Fills in the pattern of a [`Segments::Template`]: `$RepresentationID$`, `$Number$`, `$Time$`,
/// `$Bandwidth$` and widths such as `$Number%05d$`.
pub fn fill_template(pattern: &str, id: &str, bandwidth: u64, number: u64, time: i64) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut parts = pattern.split('$');
    out.push_str(parts.next().unwrap_or_default());
    while let Some(name) = parts.next() {
        let (name, format) = name.split_once('%').unwrap_or((name, ""));
        let width: usize = format.trim_end_matches('d').parse().unwrap_or(1);
        match name {
            "" => out.push('$'),
            "RepresentationID" => out.push_str(id),
            "Number" => out.push_str(&format!("{number:0width$}")),
            "Bandwidth" => out.push_str(&format!("{bandwidth:0width$}")),
            "Time" => out.push_str(&format!("{time:0width$}")),
            other => out.push_str(&format!("${other}$")),
        }
        out.push_str(parts.next().unwrap_or_default());
    }
    out
}

#[cfg(test)]
mod tests;
