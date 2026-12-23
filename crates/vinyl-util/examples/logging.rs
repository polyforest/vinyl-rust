//! Several loggers, a console and a history: `cargo run --example logging`.
//! `RUST_LOG=warn,logging::till=trace` chooses what is logged.

use std::{env, error::Error, thread, time::Duration};
use vinyl_util::logging::{Console, Entry, History, Level, LevelFilter, Levels, Logger, log_timer};

/// Knows nothing of who listens: the `log` crate is enough.
mod till {
    pub fn pay(price: u32) {
        log::debug!("asked for {price}");
        if price > 20 {
            log::warn!("{price} is a lot");
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let logger = Logger::new(env::var("RUST_LOG").as_deref().unwrap_or("info").parse::<Levels>()?);
    // The console shows less than the history keeps.
    let console = logger.add(Console::new());
    console.set_level(LevelFilter::Info);
    let history = History::new(5, 1024);
    logger.add(history.clone());
    logger.add(|entry: &Entry| {
        if entry.level == Level::Error {
            println!("Somebody should look at this: {}", entry.text);
        }
    });
    logger.install()?;

    log::info!("levels: {}", logger.levels());
    till::pay(12);
    logger.named("logging::till").set_level(LevelFilter::Debug);
    till::pay(30);

    let clock = logger.named("clock");
    clock.set_level(LevelFilter::Debug);
    let done = clock.timer("slept");
    thread::spawn(|| log::info!(target: "clock::alarm", "from another thread")).join().expect("it only logs");
    thread::sleep(Duration::from_millis(20));
    done();
    log_timer("clock", "nothing")();
    log::error!("out of coffee");

    println!("\nThe last of it, with what the console left out:");
    for Entry { time, level, target, text, .. } in history.entries() {
        println!("{time} {level:5} {target}: {text}");
    }
    Ok(())
}
