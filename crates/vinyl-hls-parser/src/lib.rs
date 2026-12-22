//! Reads HLS playlists (RFC 8216): the main one, which lists variants, and media playlists, which
//! list segments.

use std::fmt;

use vinyl_util::ByteRange;

#[derive(Clone, Debug, PartialEq)]
pub enum Playlist {
    Main(MainPlaylist),
    Media(MediaPlaylist),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MainPlaylist {
    pub variants: Vec<Variant>,
    pub renditions: Vec<Rendition>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variant {
    pub uri: String,
    /// Bits a second at its peak.
    pub bandwidth: u64,
    pub codecs: Vec<String>,
    pub resolution: Option<(u32, u32)>,
    pub audio_group: Option<String>,
}

/// An alternative such as another language (`EXT-X-MEDIA`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rendition {
    /// `AUDIO`, `VIDEO`, `SUBTITLES` or `CLOSED-CAPTIONS`.
    pub kind: String,
    pub group: String,
    pub name: String,
    pub uri: Option<String>,
    pub language: Option<String>,
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaPlaylist {
    pub target_duration: f64,
    pub media_sequence: u64,
    /// No more segments will be added.
    pub ended: bool,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segment {
    pub uri: String,
    /// In seconds.
    pub duration: f64,
    pub range: Option<ByteRange>,
    /// Where its initialization segment is.
    pub map: Option<Map>,
    /// Timestamps or encoding may differ from the segment before.
    pub discontinuity: bool,
    pub encrypted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Map {
    pub uri: String,
    pub range: Option<ByteRange>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "invalid HLS playlist: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

pub fn parse(text: &str) -> Result<Playlist, ParseError> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty()).peekable();
    if !lines.next().is_some_and(|line| line.starts_with("#EXTM3U")) {
        return Err(ParseError("it does not start with #EXTM3U".into()));
    }
    let lines: Vec<&str> = lines.collect();
    let is_main = |line: &&str| line.starts_with("#EXT-X-STREAM-INF") || line.starts_with("#EXT-X-MEDIA:");
    if lines.iter().any(is_main) {
        main_playlist(&lines).map(Playlist::Main)
    } else {
        media_playlist(&lines).map(Playlist::Media)
    }
}

fn main_playlist(lines: &[&str]) -> Result<MainPlaylist, ParseError> {
    let mut playlist = MainPlaylist::default();
    let mut pending = None;
    for line in lines {
        if let Some(list) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attributes = Attributes::parse(list);
            pending = Some(Variant {
                uri: String::new(),
                bandwidth: attributes
                    .get("BANDWIDTH")
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| ParseError("a variant has no BANDWIDTH".into()))?,
                codecs: attributes
                    .get("CODECS")
                    .map_or_else(Vec::new, |codecs| codecs.split(',').map(|codec| codec.trim().to_owned()).collect()),
                resolution: attributes
                    .get("RESOLUTION")
                    .and_then(|size| size.split_once('x'))
                    .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?))),
                audio_group: attributes.owned("AUDIO"),
            });
        } else if let Some(list) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attributes = Attributes::parse(list);
            playlist.renditions.push(Rendition {
                kind: attributes.owned("TYPE").unwrap_or_default(),
                group: attributes.owned("GROUP-ID").unwrap_or_default(),
                name: attributes.owned("NAME").unwrap_or_default(),
                uri: attributes.owned("URI"),
                language: attributes.owned("LANGUAGE"),
                default: attributes.get("DEFAULT") == Some("YES"),
            });
        } else if !line.starts_with('#')
            && let Some(variant) = pending.take()
        {
            playlist.variants.push(Variant { uri: (*line).to_owned(), ..variant });
        }
    }
    Ok(playlist)
}

fn media_playlist(lines: &[&str]) -> Result<MediaPlaylist, ParseError> {
    let mut playlist = MediaPlaylist::default();
    let mut next = Segment::default();
    let mut range: Option<(u64, Option<u64>)> = None;
    // Where the last range of the same file ended.
    let mut end = 0;
    for line in lines {
        let (tag, value) = line.split_once(':').unwrap_or((line, ""));
        match tag {
            "#EXTINF" => {
                let duration = value.split(',').next().unwrap_or_default().trim();
                next.duration =
                    duration.parse().map_err(|_| ParseError(format!("\"{duration}\" is not a duration")))?;
            }
            "#EXT-X-TARGETDURATION" => playlist.target_duration = value.parse().unwrap_or(0.0),
            "#EXT-X-MEDIA-SEQUENCE" => playlist.media_sequence = value.parse().unwrap_or(0),
            "#EXT-X-ENDLIST" => playlist.ended = true,
            "#EXT-X-DISCONTINUITY" => next.discontinuity = true,
            "#EXT-X-BYTERANGE" => range = byte_range(value),
            "#EXT-X-MAP" => {
                let attributes = Attributes::parse(value);
                let range = attributes.get("BYTERANGE").and_then(byte_range);
                next.map = Some(Map {
                    uri: attributes.owned("URI").unwrap_or_default(),
                    range: range.map(|(length, start)| ByteRange::of_length(start.unwrap_or(0), length)),
                });
            }
            "#EXT-X-KEY" => next.encrypted = Attributes::parse(value).get("METHOD") != Some("NONE"),
            _ if line.starts_with('#') => {}
            _ => {
                next.uri = (*line).to_owned();
                next.range = range.take().map(|(length, start)| {
                    let same = playlist.segments.last().is_some_and(|last| last.uri == next.uri);
                    let start = start.unwrap_or(if same { end } else { 0 });
                    end = start + length;
                    ByteRange::of_length(start, length)
                });
                // The map and the key hold until the next ones.
                let following = Segment { map: next.map.clone(), encrypted: next.encrypted, ..Segment::default() };
                playlist.segments.push(std::mem::replace(&mut next, following));
            }
        }
    }
    Ok(playlist)
}

/// `length[@start]`
fn byte_range(text: &str) -> Option<(u64, Option<u64>)> {
    let (length, start) = text.trim().split_once('@').unwrap_or((text.trim(), ""));
    Some((length.parse().ok()?, start.parse().ok()))
}

/// `NAME=value,NAME="quoted, value"`
struct Attributes<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Attributes<'a> {
    fn parse(mut text: &'a str) -> Self {
        let mut found = Vec::new();
        while let Some((name, rest)) = text.split_once('=') {
            let (value, rest) = match rest.strip_prefix('"') {
                Some(quoted) => {
                    let (value, rest) = quoted.split_once('"').unwrap_or((quoted, ""));
                    (value, rest.trim_start_matches(','))
                }
                None => rest.split_once(',').unwrap_or((rest, "")),
            };
            found.push((name.trim(), value));
            text = rest;
        }
        Self(found)
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.0.iter().find(|(key, _)| *key == name).map(|(_, value)| *value)
    }

    fn owned(&self, name: &str) -> Option<String> {
        self.get(name).map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_playlist_lists_variants() {
        let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"hi\",NAME=\"English, stereo\",\
                    DEFAULT=YES,URI=\"en.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=128000,\
                    CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=640x360,AUDIO=\"hi\"\nlow.m3u8\n";
        let Playlist::Main(main) = parse(text).unwrap() else { panic!("not a main playlist") };
        let variant = &main.variants[0];
        assert_eq!((variant.uri.as_str(), variant.bandwidth), ("low.m3u8", 128_000));
        assert_eq!(variant.codecs, ["avc1.4d401f", "mp4a.40.2"]);
        assert_eq!(variant.resolution, Some((640, 360)));
        assert_eq!(main.renditions[0].name, "English, stereo");
        assert!(main.renditions[0].default);
    }

    #[test]
    fn segments_keep_their_map_and_run_on_in_a_file() {
        let text = "#EXTM3U\r\n#EXT-X-TARGETDURATION:4\r\n#EXT-X-MAP:URI=\"a.mp4\",\
                    BYTERANGE=\"100@0\"\r\n#EXTINF:4.0,\r\n#EXT-X-BYTERANGE:50@100\r\na.mp4\r\n\
                    #EXTINF:3.5,\r\n#EXT-X-BYTERANGE:20\r\na.mp4\r\n#EXT-X-ENDLIST\r\n";
        let Playlist::Media(media) = parse(text).unwrap() else { panic!("not a media playlist") };
        assert!(media.ended);
        assert_eq!(media.segments[0].range, Some(ByteRange::new(100, 149)));
        assert_eq!(media.segments[1].range, Some(ByteRange::new(150, 169)));
        assert_eq!(media.segments[1].duration, 3.5);
        assert_eq!(media.segments[1].map, media.segments[0].map);
        assert_eq!(media.segments[0].map.as_ref().unwrap().range, Some(ByteRange::new(0, 99)));
    }

    #[test]
    fn other_text_is_refused() {
        assert!(parse("<MPD/>").is_err());
        assert!(parse("#EXTM3U\n#EXTINF:x,\na.ts").is_err());
    }
}
