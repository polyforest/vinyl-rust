//! Plays files and addresses after each other: `cargo run --example play -- <file or address>...`.
//! `--volume 0.5`, `--seconds 10` to stop early, `--from 30` to start later.

use std::{error::Error, path::Path, time::Duration};

use vinyl::{Device, Player, PlayerEvent, TrackOptions};

fn main() -> Result<(), Box<dyn Error>> {
    let mut tracks = Vec::new();
    let (mut volume, mut seconds, mut from) = (1.0, f64::MAX, 0.0);
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().unwrap_or_default().parse::<f64>();
        match argument.as_str() {
            "--volume" => volume = value()? as f32,
            "--seconds" => seconds = value()?,
            "--from" => from = value()?,
            address if address.contains("://") => tracks.push(TrackOptions::new(address)),
            path => tracks.push(TrackOptions::new(vinyl_util::uri::from_path(Path::new(path)).ok_or("not a path")?)),
        }
    }
    if let Some(first) = tracks.first_mut() {
        first.start_time = from;
    }
    let player = Player::new(&Device::open());
    player.set_volume(volume);
    player.load(tracks);
    player.play();
    while player.current_time() < seconds {
        match player.wait(Duration::from_millis(100)) {
            Some(PlayerEvent::QueueEnded) => break,
            Some(PlayerEvent::Error { message, .. }) => return Err(message.into()),
            Some(PlayerEvent::TimeUpdate) | None => {}
            Some(event) => println!("{:7.3} of {:?}: {event:?}", player.current_time(), player.duration()),
        }
    }
    Ok(())
}
