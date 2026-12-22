//! Plays test tones on a device without an output. In them, second `n` is a tone of
//! 300 + 200n Hz, so that what is heard tells which second of the media it is.

use std::{
    collections::HashMap,
    f32::consts::TAU,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use vinyl::{
    DefaultFetch, Device, Fetch, FetchError, Frame, Options, Player, PlayerEvent, PrefetchOptions, Request,
    TrackOptions,
};

const RATE: usize = 48_000;

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(name);
    vinyl_util::uri::from_path(&path.canonicalize().unwrap()).unwrap()
}

/// Reads files, slowly or not at all if asked to, and remembers which.
#[derive(Clone, Default)]
struct Network(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// Bytes a second.
    speed: Option<f64>,
    broken: Option<&'static str>,
    requests: HashMap<String, usize>,
}

impl Fetch for Network {
    fn fetch(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
        let name = request.uri.rsplit('/').next().unwrap().to_owned();
        let speed = {
            let mut state = self.0.lock().unwrap();
            *state.requests.entry(name.clone()).or_default() += 1;
            if state.broken.is_some_and(|broken| name.contains(broken)) {
                return Err(FetchError::permanent("it is broken"));
            }
            state.speed
        };
        let data = DefaultFetch::default().fetch(request)?;
        if let Some(speed) = speed {
            thread::sleep(Duration::from_secs_f64(data.len() as f64 / speed));
        }
        Ok(data)
    }
}

struct Rig {
    device: Device,
    player: Player,
    network: Network,
    seen: Vec<PlayerEvent>,
}

impl Rig {
    fn new(options: Options) -> Self {
        let (device, network) = (Device::offline(), Network::default());
        let player = Player::with(&device, options, network.clone());
        Self { device, player, network, seen: Vec::new() }
    }

    fn wait_for(&mut self, matches: impl Fn(&PlayerEvent) -> bool) {
        let start = Instant::now();
        while !self.seen.iter().any(&matches) {
            assert!(start.elapsed() < Duration::from_secs(5), "only {:?}", self.seen);
            self.seen.extend(self.player.wait(Duration::from_millis(5)));
        }
    }

    /// Listens for a while, some times faster than it would play.
    fn listen(&mut self, seconds: f64) -> Vec<Frame> {
        let mut heard = Vec::new();
        for _ in 0..(seconds * 100.0).round() as usize {
            let mut block = [[0.0; 2]; RATE / 100];
            self.device.render(&mut block, RATE as u32);
            heard.extend(block);
            thread::sleep(Duration::from_millis(2));
        }
        self.seen.extend(self.player.events());
        heard
    }

    fn requests(&self, name: &str) -> usize {
        let state = self.network.0.lock().unwrap();
        state.requests.iter().filter(|(other, _)| other.contains(name)).map(|(_, count)| count).sum()
    }
}

/// Which second of the media each half second of sound is from.
fn seconds(sound: &[Frame]) -> Vec<Option<usize>> {
    let level = |sound: &[Frame], tone: f32| {
        let (mut sine, mut cosine) = (0.0, 0.0);
        for (i, frame) in sound.iter().enumerate() {
            let angle = (i as f32 * tone / RATE as f32).fract() * TAU;
            sine += frame[0] * angle.sin();
            cosine += frame[0] * angle.cos();
        }
        2.0 * f32::hypot(sine, cosine) / sound.len() as f32
    };
    let parts = sound.as_chunks::<{ RATE / 2 }>().0.iter();
    parts.map(|part| (0..6).find(|second| level(part, 300.0 + 200.0 * *second as f32) > 0.2)).collect()
}

fn playing(event: &PlayerEvent) -> bool {
    *event == PlayerEvent::Playing
}

#[test]
fn a_queue_plays_through() {
    let mut rig = Rig::new(Options::default());
    let (first, second) = (fixture("dash/tone.mpd"), fixture("hls/tone.m3u8"));
    rig.player.load([first.clone(), second.clone()]);
    assert_eq!(rig.player.current().unwrap().uri, first);
    assert!(rig.player.has_next());
    rig.player.play();
    rig.wait_for(playing);
    assert_eq!(rig.player.duration(), Some(6.0));
    let heard = rig.listen(6.0);
    assert_eq!(seconds(&heard), (0..12).map(|i| Some(i / 2)).collect::<Vec<_>>());
    rig.seen.clear();
    rig.listen(0.02);
    rig.wait_for(|event| *event == PlayerEvent::TrackEnded(fixture("dash/tone.mpd")));
    rig.wait_for(playing);
    assert_eq!(rig.player.current().unwrap().uri, second);
    rig.seen.clear();
    let heard = rig.listen(5.8);
    let expected: Vec<_> = (0..11).map(|i| Some(i / 2)).collect();
    assert_eq!(seconds(&heard), expected);
    rig.listen(0.5);
    rig.wait_for(|event| *event == PlayerEvent::QueueEnded);
    assert!(!rig.seen.contains(&PlayerEvent::Waiting), "{:?}", rig.seen);
}

#[test]
fn a_track_loops_without_a_gap() {
    let mut rig = Rig::new(Options::default());
    rig.player.set_looping(true);
    rig.player.load([TrackOptions { start_time: 4.5, ..fixture("dash/tone.mpd").into() }]);
    rig.player.play();
    rig.wait_for(playing);
    let heard = rig.listen(3.0);
    assert_eq!(seconds(&heard), [4, 5, 5, 0, 0, 1].map(Some));
    for (i, part) in heard[4800..].as_chunks::<480>().0.iter().enumerate() {
        let loudest = part.iter().map(|frame| frame[0].abs()).fold(0.0, f32::max);
        assert!(loudest > 0.25, "{i}: {loudest}");
    }
    assert!(rig.seen.contains(&PlayerEvent::Looped));
}

#[test]
fn a_slow_network_lowers_the_quality() {
    let options =
        Options { prefetch: PrefetchOptions { active: 1.0, ..PrefetchOptions::default() }, ..Options::default() };
    let mut rig = Rig::new(options);
    // The better quality needs 8000 bytes a second. Playback runs about four times as fast.
    rig.network.0.lock().unwrap().speed = Some(20_000.0);
    rig.player.load([fixture("dash/tone.mpd")]);
    rig.player.play();
    rig.wait_for(playing);
    assert_eq!(rig.player.current_time(), 0.0);
    rig.network.0.lock().unwrap().speed = Some(6_000.0);
    rig.listen(1.0);
    let start = Instant::now();
    while rig.player.quality().is_none_or(|quality| quality.id != "1") {
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", rig.seen);
        rig.listen(0.02);
    }
    assert!(rig.seen.iter().any(|event| matches!(event, PlayerEvent::QualityChange(_))));
}

#[test]
fn seeking_goes_where_it_is_told() {
    let mut rig = Rig::new(Options::default());
    for name in ["dash/tone.mpd", "hls/tone.m3u8"] {
        rig.player.load([fixture(name)]);
        rig.player.play();
        rig.seen.clear();
        rig.wait_for(playing);
        rig.listen(0.2);
        for target in [4.5, 1.0, 3.0] {
            rig.player.seek(target);
            assert_eq!(rig.player.current_time(), target);
            rig.seen.clear();
            rig.wait_for(|event| *event == PlayerEvent::Seeked);
            let heard = rig.listen(0.55);
            // The old sound fades out first.
            assert_eq!(seconds(&heard[RATE / 50..]), [Some(target as usize)], "{name} at {target}");
        }
    }
    // Everything was fetched once, however often it was played.
    assert_eq!((rig.requests("seg-0-5"), rig.requests("tone-2")), (1, 1));
}

#[test]
fn what_is_there_plays_before_what_is_missing() {
    let mut rig = Rig::new(Options::default());
    rig.network.0.lock().unwrap().broken = Some("-3.m4s");
    rig.player.load([fixture("dash/tone.mpd")]);
    rig.player.play();
    rig.wait_for(|event| matches!(event, PlayerEvent::Error { .. }));
    assert!(rig.requests("-3.m4s") <= 2);
    let heard = rig.listen(2.0);
    assert_eq!(seconds(&heard), [0, 0, 1, 1].map(Some));
    rig.network.0.lock().unwrap().broken = None;
    rig.player.reset();
    rig.seen.clear();
    rig.wait_for(playing);
    assert_eq!(seconds(&rig.listen(1.0)[RATE / 50..]), [Some(2)]);
}

#[test]
fn a_missing_track_reports_and_the_next_can_play() {
    let mut rig = Rig::new(Options::default());
    rig.player.load(["file:///nowhere/a.mpd".to_owned(), "file:///nowhere/b.m4a".to_owned(), fixture("tone.m4a")]);
    rig.player.play();
    for name in ["a.mpd", "b.m4a"] {
        rig.wait_for(|event| matches!(event, PlayerEvent::Error { uri, .. } if uri.ends_with(name)));
        rig.player.next();
    }
    rig.wait_for(playing);
    assert_eq!(seconds(&rig.listen(1.0)), [Some(0), Some(0)]);
    rig.player.unload();
    rig.listen(0.05);
    assert!(rig.listen(0.1).iter().all(|frame| *frame == [0.0; 2]));
    assert!(rig.player.current().is_none());
}

/// Serves the fixtures, ranges included.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap().split(' ').nth(1).unwrap().to_owned();
                lines.by_ref().take_while(|line| !line.is_empty()).for_each(drop);
                let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(&path[1..]);
                let (status, body) = match std::fs::read(file) {
                    Ok(body) => ("200 OK", body),
                    Err(_) => ("404 Not Found", Vec::new()),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            });
        }
    });
    format!("http://{address}/")
}

#[test]
fn web_addresses_play() {
    let server = serve();
    let device = Device::offline();
    let network = Network::default();
    let player = Player::new(&device);
    let mut rig = Rig { device, player, network, seen: Vec::new() };
    for name in ["dash/tone.mpd", "tone.m4a"] {
        rig.player.load([format!("{server}{name}")]);
        rig.player.play();
        rig.seen.clear();
        rig.wait_for(playing);
        assert_eq!(seconds(&rig.listen(1.02)[RATE / 50..]), [Some(0), Some(0)], "{name}");
    }
    rig.player.load([format!("{server}nothing.mpd")]);
    rig.wait_for(|event| matches!(event, PlayerEvent::Error { message, .. } if message.contains("404")));
}
