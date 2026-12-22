/// A container that [`crate::SourceBuffer`] can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    Mp4,
    MpegTs,
    Adts,
}

/// Whether media of a type such as `audio/mp4; codecs="opus"` can play.
pub fn is_type_supported(mime: &str) -> bool {
    container(mime).is_some()
}

pub(crate) fn container(mime: &str) -> Option<Container> {
    let (essence, parameters) = mime.split_once(';').unwrap_or((mime, ""));
    let container = match essence.trim().to_ascii_lowercase().as_str() {
        "audio/mp4" | "video/mp4" => Container::Mp4,
        "video/mp2t" | "audio/mp2t" => Container::MpegTs,
        "audio/aac" => Container::Adts,
        _ => return None,
    };
    let codecs = (parameters.split(';'))
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("codecs"))
        .map(|(_, codecs)| codecs.trim().trim_matches('"').to_ascii_lowercase());
    // Without codecs the answer is the browser's "maybe".
    let supported = codecs.is_none_or(|codecs| {
        codecs.split(',').map(str::trim).any(|codec| match container {
            Container::Mp4 => {
                matches!(
                    codec,
                    "opus" | "mp4a.40.2" | "mp4a.40.02" | "mp4a.67" | "mp4a.6b" | "mp4a.69" | "mp3" | "flac"
                )
            }
            Container::MpegTs | Container::Adts => matches!(codec, "mp4a.40.2" | "mp4a.40.02" | "mp4a.67"),
        })
    });
    supported.then_some(container)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_decide() {
        assert!(is_type_supported("audio/mp4; codecs=\"Opus\""));
        assert!(is_type_supported("audio/mp4;codecs=mp4a.40.2"));
        assert!(is_type_supported("audio/mp4"));
        assert!(!is_type_supported("audio/mp4; codecs=\"ec-3\""));
        assert!(!is_type_supported("audio/webm; codecs=\"opus\""));
    }
}
