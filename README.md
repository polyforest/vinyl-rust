# vinyl-rust

[Vinyl](https://github.com/amazonmusic/vinyl), Amazon Music's adaptive streaming player, ported to
native Rust. It plays DASH, HLS and plain files without a browser: Symphonia decodes, CPAL plays.
Based on Vinyl (Apache-2.0, see `LICENSE`).

| Crate              | What it holds                                                              |
| ------------------ | -------------------------------------------------------------------------- |
| `vinyl`            | The player: queue, prefetching, adaptive quality, loudness                 |
| `vinyl-media`      | `MediaElement`, the browser's `<audio>` for native, and the output device  |
| `vinyl-mse`        | Media Source Extensions: `MediaSource`, `SourceBuffer`, demuxing, decoding |
| `vinyl-mpd-parser` | DASH manifests                                                             |
| `vinyl-hls-parser` | HLS playlists                                                              |
| `vinyl-util`       | Exact media time, ranges, addresses                                        |

```sh
cargo run --release --example play -- track.mpd song.m4a
```

## What plays

- Containers: fragmented MP4, MPEG-TS and raw AAC in streams; MP4, MP3, FLAC and WAV as files.
- Codecs: Opus, AAC-LC, MP3, FLAC.
- Sound is trimmed to the sample by edit lists, so tracks loop without a gap.

## Differences from Vinyl

- Sound only. There is no video, text, advertising or DRM.
- On-demand media only; live manifests are refused.
- Appending to a `SourceBuffer` finishes before it returns, so there is no `updateend`.
- `playback_rate` changes the pitch as well.
- Media can come from anywhere through the `Fetch` trait. The `http` feature, on by default, adds
  web addresses.

## Tests

`cargo test --workspace` plays the tones in `fixtures/` on a device without an output and listens to
what comes out. No sound card is needed.
