//! Addresses of media: web addresses, and files as `file:` addresses.

use std::path::{Path, PathBuf};

use url::Url;

/// The address of a file. Relative paths count from the working directory. In a browser no file has
/// one.
pub fn from_path(path: &Path) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    return Url::from_file_path(std::path::absolute(path).ok()?).ok().map(String::from);
    #[cfg(target_arch = "wasm32")]
    return path.to_str().and(None);
}

/// The file that a `file:` address names.
pub fn to_path(uri: &str) -> Option<PathBuf> {
    let own = Url::parse(uri).ok().filter(|url| url.scheme() == "file")?;
    #[cfg(not(target_arch = "wasm32"))]
    return own.to_file_path().ok();
    #[cfg(target_arch = "wasm32")]
    return Some(own).and(None);
}

/// `reference` as seen from the document at `base`.
pub fn resolve(base: &str, reference: &str) -> String {
    match Url::parse(base) {
        Ok(base) => base.join(reference).map_or_else(|_| reference.to_owned(), String::from),
        Err(_) => reference.to_owned(),
    }
}

/// The path's file extension in lower case, without any query.
pub fn extension(uri: &str) -> Option<String> {
    let path = uri.split(['?', '#']).next()?;
    let name = path.rsplit(['/', '\\']).next()?;
    name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_resolve_next_to_their_manifest() {
        let base = "https://cdn.example/music/a/track.mpd?x=1";
        assert_eq!(resolve(base, "seg-1.m4s"), "https://cdn.example/music/a/seg-1.m4s");
        assert_eq!(resolve(base, "/b"), "https://cdn.example/b");
        assert_eq!(resolve(base, "file:///b"), "file:///b");
        assert_eq!(extension(base).as_deref(), Some("mpd"));
    }

    #[test]
    fn paths_survive_the_round_trip() {
        let path = std::env::temp_dir().join("Another App").join("100% é.mpd");
        let uri = from_path(&path).unwrap();
        assert_eq!(to_path(&uri).unwrap(), path);
        assert_eq!(to_path(&resolve(&uri, "init.mp4")).unwrap(), path.with_file_name("init.mp4"));
    }
}
