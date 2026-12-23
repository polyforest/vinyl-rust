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
| `vinyl-util`       | Exact media time, ranges, addresses, the bell that wakes a loop, logging   |

```sh
cargo run --release -p vinyl --example play -- track.mpd song.m4a
```

## Using it

Released crates are on the [releases page](https://github.com/polyforest/vinyl-rust/releases), and cargo gets
them from there by itself. Say once in `.cargo/config.toml` where their index is:

```toml
[registries.vinyl-rust]
index = "sparse+https://polyforest.github.io/vinyl-rust/"
```

and then in `Cargo.toml`:

```toml
[dependencies]
vinyl = { version = "0.1", registry = "vinyl-rust" }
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

## Logging

All crates log through the [`log`](https://docs.rs/log) crate, so any logger will do. `vinyl-util`
has Vinyl's own, with loggers that have levels of their own, handlers and a rolling history:

```rust
use vinyl_util::logging::{Console, Entry, History, LevelFilter, Levels, Logger};

let logger = Logger::new("warn,vinyl*=info,vinyl::engine=trace".parse::<Levels>()?);
logger.add(Console::new());
let history = History::new(400, 256 * 1024);
logger.add(history.clone());
logger.add(|entry: &Entry| send(entry.time, &entry.text));
logger.install()?;

logger.named("vinyl::engine").set_level(LevelFilter::Debug);
for entry in history.entries() { /* what led to it */ }
```

- The target of a record, which is the path of its module by default, names its logger. `vinyl` is
  also for `vinyl::engine`, but not for `vinyl_media`; `vinyl*` is for both. (In `env_logger` every
  name works as if it ended with `*`.) The longest name counts.
- `RUST_LOG` isn't read by itself: parse it, or whatever else has the levels.
- What a handler logs goes to the other handlers. A handler has a level of its own if `add(…)` is
  followed by `.set_level(…)`.
- Without `install`, a logger can be used by itself: `logger.named("vinyl").info("ready")`.

`cargo run --example logging` shows it, and `cargo bench --bench logging` measures what it costs.

## Browsers

Everything builds for `wasm32-unknown-unknown` too. Loops that have a thread natively are tasks
there, so nothing waits for anything but the server, which only a worker may do. There is no output
device: make a `Device::offline()` and play what its `render` makes, from an audio worklet for
example.

```sh
cargo clippy --workspace --lib --target wasm32-unknown-unknown
```

## Tests

`cargo test --workspace` plays the tones in `fixtures/` on a device without an output and listens to
what comes out. No sound card is needed.

## Releasing

Raise `version` in `Cargo.toml`, also where `[workspace.dependencies]` ask for these crates, and commit it with
`Cargo.lock`. Once CI passes on `main`, push a tag with the version, such as `v0.2.0`. The
[release workflow](.github/workflows/release.yml) tests and packs the crates, and adds them to the index on the
`crates` branch.
