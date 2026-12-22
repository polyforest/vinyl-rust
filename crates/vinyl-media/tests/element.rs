//! Plays test tones on a device without an output. In them, second `n` is a tone of
//! 300 + 200n Hz, so that what is heard tells which second of the media it is.

use std::{
    f32::consts::TAU,
    fs::File,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use vinyl_media::{Device, Frame, MediaElement, MediaEvent};
use vinyl_mse::MediaSource;

const RATE: u32 = 48_000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(name)
}

struct Rig {
    device: Device,
    element: MediaElement,
    events: mpsc::Receiver<MediaEvent>,
    seen: Vec<MediaEvent>,
}

impl Rig {
    fn new() -> Self {
        let device = Device::offline();
        let (sender, events) = mpsc::channel();
        let element = MediaElement::new(&device, move |event| drop(sender.send(event)));
        Self { device, element, events, seen: Vec::new() }
    }

    fn file(name: &str) -> Self {
        let rig = Self::new();
        rig.element.set_file(File::open(fixture(name)).unwrap());
        rig
    }

    fn wait_for(&mut self, event: MediaEvent) {
        let start = Instant::now();
        while !self.seen.contains(&event) {
            assert!(start.elapsed() < Duration::from_secs(5), "no {event:?} in {:?}", self.seen);
            self.seen.extend(self.events.recv_timeout(Duration::from_millis(5)).ok());
        }
    }

    /// Listens for a while, some times faster than it would play.
    fn listen(&mut self, seconds: f64) -> Vec<Frame> {
        let mut heard = Vec::new();
        for _ in 0..(seconds * 100.0).round() as usize {
            let mut block = [[0.0; 2]; RATE as usize / 100];
            self.device.render(&mut block, RATE);
            heard.extend(block);
            thread::sleep(Duration::from_millis(2));
        }
        self.seen.extend(self.events.try_iter());
        heard
    }

    fn count(&self, event: &MediaEvent) -> usize {
        self.seen.iter().filter(|seen| *seen == event).count()
    }
}

/// How loud a tone is in some sound, where 0.35 is what the fixtures have.
fn level(sound: &[Frame], tone: f32) -> f32 {
    let (mut sine, mut cosine) = (0.0, 0.0);
    for (i, frame) in sound.iter().enumerate() {
        let angle = (i as f32 * tone / RATE as f32).fract() * TAU;
        sine += frame[0] * angle.sin();
        cosine += frame[0] * angle.cos();
    }
    2.0 * f32::hypot(sine, cosine) / sound.len() as f32
}

/// Which second of the media each half second of sound is from.
fn seconds(sound: &[Frame]) -> Vec<Option<usize>> {
    (sound.as_chunks::<{ RATE as usize / 2 }>().0.iter())
        .map(|part| (0..6).find(|second| level(part, 300.0 + 200.0 * *second as f32) > 0.2))
        .collect()
}

fn first_sound(sound: &[Frame]) -> usize {
    sound.iter().position(|frame| frame[0].abs() > 0.02).expect("there is sound")
}

/// The largest jump between two samples. The highest tone here changes by 0.06 at most.
fn roughest(sound: &[Frame]) -> f32 {
    sound.windows(2).map(|pair| (pair[1][0] - pair[0][0]).abs()).fold(0.0, f32::max)
}

#[test]
fn files_play_from_start_to_end() {
    for (name, exact) in [("tone.m4a", true), ("tone.mp3", false)] {
        let mut rig = Rig::file(name);
        rig.wait_for(MediaEvent::CanPlay);
        let duration = rig.element.duration().unwrap();
        assert!((duration - 6.0).abs() < if exact { 0.03 } else { 0.1 }, "{name}: {duration}");
        assert!(rig.element.paused());
        rig.element.play();
        rig.wait_for(MediaEvent::Playing);
        let heard = rig.listen(6.3);
        assert_eq!(seconds(&heard[..RATE as usize * 6]), (0..12).map(|i| Some(i / 2)).collect::<Vec<_>>(), "{name}");
        if exact {
            // The encoder's lead-in is cut: sound begins at once, after our own short delay.
            assert!(first_sound(&heard) < 60, "{}", first_sound(&heard));
        }
        rig.wait_for(MediaEvent::Ended);
        assert!(rig.element.ended() && rig.element.paused());
        assert_eq!(rig.count(&MediaEvent::Waiting), 0, "{:?}", rig.seen);
        assert!((rig.element.current_time() - duration).abs() < 0.01);
    }
}

#[test]
fn it_loops_without_a_gap() {
    let mut rig = Rig::file("tone.m4a");
    rig.element.set_looping(true);
    rig.wait_for(MediaEvent::CanPlay);
    rig.element.seek(4.5);
    rig.element.play();
    rig.wait_for(MediaEvent::Playing);
    let heard = rig.listen(3.0);
    assert_eq!(seconds(&heard), [4, 5, 5, 0, 0, 1].map(Some));
    // Every hundredth of a second is as loud as the others, also where it starts over.
    for (i, part) in heard[4800..].as_chunks::<480>().0.iter().enumerate() {
        let loudest = part.iter().map(|frame| frame[0].abs()).fold(0.0, f32::max);
        assert!(loudest > 0.25, "{i}: {loudest}");
    }
    assert!((rig.element.current_time() - 1.5).abs() < 0.05, "{}", rig.element.current_time());
    assert_eq!((rig.count(&MediaEvent::Looped), rig.count(&MediaEvent::Ended)), (1, 0));
}

#[test]
fn seeking_and_pausing_do_not_click() {
    let mut rig = Rig::file("tone.m4a");
    rig.element.play();
    rig.wait_for(MediaEvent::Playing);
    let mut heard = rig.listen(0.25);
    rig.element.seek(3.0);
    assert!(rig.element.seeking());
    assert_eq!(rig.element.current_time(), 3.0);
    rig.wait_for(MediaEvent::Seeked);
    let after = rig.listen(0.75);
    assert_eq!(seconds(&after[RATE as usize / 4..]), [Some(3)]);
    heard.extend(after);
    rig.element.pause();
    rig.wait_for(MediaEvent::Pause);
    heard.extend(rig.listen(0.1));
    let time = rig.element.current_time();
    let silence = rig.listen(0.2);
    assert!(silence.iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(rig.element.current_time(), time);
    assert!(roughest(&heard) < 0.08, "{}", roughest(&heard));
}

#[test]
fn volume_changes_smoothly() {
    let mut rig = Rig::file("tone.m4a");
    rig.element.play();
    rig.wait_for(MediaEvent::Playing);
    rig.listen(0.1);
    rig.element.set_volume(0.5);
    let heard = rig.listen(0.5);
    assert!(roughest(&heard) < 0.08);
    assert!((level(&heard[4800..], 300.0) - 0.177).abs() < 0.02);
    rig.element.set_muted(true);
    rig.listen(0.02);
    assert!(rig.listen(0.1).iter().all(|frame| *frame == [0.0; 2]));
    assert!(rig.element.current_time() > 0.6);
}

#[test]
fn segments_play_as_they_arrive() {
    let mut rig = Rig::new();
    let source = MediaSource::new();
    rig.element.set_source(&source);
    rig.element.play();
    let mut buffer = source.add_source_buffer("audio/mp4; codecs=\"opus\"").unwrap();
    let read = |name: &str| std::fs::read(fixture("dash").join(name)).unwrap();
    buffer.append(&read("init-0.mp4")).unwrap();
    rig.wait_for(MediaEvent::Waiting);
    buffer.append(&read("seg-0-1.m4s")).unwrap();
    rig.wait_for(MediaEvent::Playing);
    let mut heard = rig.listen(0.5);
    // Another quality takes over in the middle.
    buffer.append(&read("init-1.mp4")).unwrap();
    buffer.append(&read("seg-1-2.m4s")).unwrap();
    heard.extend(rig.listen(1.5));
    assert_eq!(seconds(&heard), [0, 0, 1, 1].map(Some));
    assert!(roughest(&heard[..95_000]) < 0.08, "{}", roughest(&heard[..95_000]));
    // Nothing more came, so it waits where it is.
    rig.listen(0.2);
    assert!(rig.element.waiting());
    rig.seen.clear();
    for i in 3..=7 {
        buffer.append(&read(&format!("seg-1-{i}.m4s"))).unwrap();
    }
    source.end_of_stream();
    rig.wait_for(MediaEvent::Playing);
    let heard = rig.listen(4.3);
    assert_eq!(seconds(&heard[..RATE as usize * 3]), [2, 2, 3, 3, 4, 4].map(Some));
    rig.wait_for(MediaEvent::Ended);
}

#[test]
fn broken_files_say_so() {
    let mut rig = Rig::new();
    rig.element.set_file(std::io::Cursor::new(vec![7; 5000]));
    let start = Instant::now();
    while rig.element.error().is_none() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    }
    rig.listen(0.05);
    assert!(rig.seen.iter().any(|event| matches!(event, MediaEvent::Error(_))));
}
