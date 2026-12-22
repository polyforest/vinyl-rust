//! Plays a file: `cargo run --example play -- <file> [volume] [seconds]`.

use std::{error::Error, fs::File, sync::mpsc, time::Duration};

use vinyl_media::{Device, MediaElement, MediaEvent};

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let file = File::open(arguments.next().ok_or("which file?")?)?;
    let volume = arguments.next().map_or(Ok(1.0), |volume| volume.parse())?;
    let seconds = arguments.next().map_or(Ok(f64::MAX), |seconds| seconds.parse())?;
    let (sender, events) = mpsc::channel();
    let element = MediaElement::new(&Device::open(), move |event| drop(sender.send(event)));
    element.set_volume(volume);
    element.set_file(file);
    element.play();
    while element.current_time() < seconds {
        match events.recv_timeout(Duration::from_secs(5))? {
            MediaEvent::Ended => break,
            MediaEvent::Error(error) => return Err(error.into()),
            event => println!("{event:?} at {:.3} of {:?}", element.current_time(), element.duration()),
        }
    }
    Ok(())
}
