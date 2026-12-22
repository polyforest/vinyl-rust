//! Turns HLS playlists into timelines.

use std::sync::Arc;

use vinyl_hls_parser::{MainPlaylist, MediaPlaylist, Playlist};
use vinyl_mse::is_type_supported;
use vinyl_util::uri::{extension, resolve};

use crate::{
    fetch::Request,
    timeline::{Encoding, Index, Period, Placement, Quality, Segment, Timeline},
};

pub(crate) fn timeline(uri: &str, playlist: &Playlist) -> Result<Timeline, String> {
    let encodings = match playlist {
        Playlist::Main(main) => variants(uri, main),
        Playlist::Media(media) => {
            let segments = segments(uri, media)?;
            let quality = Quality { id: uri.to_owned(), mime: mime(&segments, None), ..Quality::default() };
            vec![Encoding { quality, index: Index::Known(segments) }]
        }
    };
    let duration = match &encodings[..] {
        [Encoding { index: Index::Known(segments), .. }] => segments.last().map(|segment| segment.end),
        _ => None,
    };
    Ok(Timeline { periods: vec![Period { start: 0.0, end: f64::INFINITY, encodings }], duration })
}

fn variants(uri: &str, main: &MainPlaylist) -> Vec<Encoding> {
    let mut encodings: Vec<Encoding> = Vec::new();
    for variant in &main.variants {
        let sound = |codec: &&String| !["avc", "hvc", "hev", "vp0", "av0"].iter().any(|video| codec.starts_with(video));
        let codec = variant.codecs.iter().find(sound).cloned();
        // Sound may be in a playlist of its own, which several variants share.
        let rendition = (main.renditions.iter())
            .filter(|rendition| rendition.kind == "AUDIO" && variant.audio_group.as_ref() == Some(&rendition.group))
            .filter(|rendition| rendition.uri.is_some())
            .max_by_key(|rendition| rendition.default);
        let playlist = rendition.and_then(|rendition| rendition.uri.as_ref()).unwrap_or(&variant.uri);
        let playlist = resolve(uri, playlist);
        if encodings.iter().any(|encoding| encoding.quality.id == playlist) {
            continue;
        }
        let mime = codec.as_ref().map_or("audio/mp4".into(), |codec| format!("audio/mp4; codecs=\"{codec}\""));
        if !is_type_supported(&mime) {
            log::info!("skipping {playlist}, which is {mime}");
            continue;
        }
        let base = playlist.clone();
        let parse = move |bytes: &[u8]| {
            let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
            match vinyl_hls_parser::parse(text).map_err(|error| error.to_string())? {
                Playlist::Media(media) => segments(&base, &media),
                Playlist::Main(_) => Err("a variant leads to another main playlist".to_owned()),
            }
        };
        encodings.push(Encoding {
            quality: Quality {
                id: playlist.clone(),
                bandwidth: variant.bandwidth,
                codecs: codec,
                sample_rate: None,
                mime,
                group: 0,
            },
            index: Index::Remote { request: Request { uri: playlist, range: None }, parse: Arc::new(parse) },
        });
    }
    encodings.sort_by_key(|encoding| std::cmp::Reverse(encoding.quality.bandwidth));
    encodings
}

/// The container is only known from the segments.
pub(crate) fn mime(segments: &[Segment], codecs: Option<&str>) -> String {
    let first = segments.first();
    let container = if first.is_some_and(|segment| segment.initialization.is_some()) {
        "audio/mp4"
    } else if first.and_then(|segment| extension(&segment.media.uri)).as_deref() == Some("aac") {
        "audio/aac"
    } else {
        "video/mp2t"
    };
    codecs.map_or_else(|| container.to_owned(), |codecs| format!("{container}; codecs=\"{codecs}\""))
}

fn segments(uri: &str, playlist: &MediaPlaylist) -> Result<Vec<Segment>, String> {
    if !playlist.ended {
        return Err("live HLS is not supported".into());
    }
    let mut start = 0.0;
    (playlist.segments.iter())
        .map(|segment| {
            if segment.encrypted {
                return Err("encrypted HLS is not supported".into());
            }
            let from = start;
            start += segment.duration;
            Ok(Segment {
                start: from,
                end: start,
                media: Request { uri: resolve(uri, &segment.uri), range: segment.range },
                initialization: (segment.map.as_ref())
                    .map(|map| Request { uri: resolve(uri, &map.uri), range: map.range }),
                placement: Placement::Follow { discontinuity: segment.discontinuity },
            })
        })
        .collect()
}
