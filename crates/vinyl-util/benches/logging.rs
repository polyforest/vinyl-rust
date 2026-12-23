//! What an entry costs: `cargo bench -p vinyl-util --bench logging 2>/dev/null`.

use std::{
    env,
    error::Error,
    fs,
    hint::black_box,
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Instant,
};
use vinyl_util::logging::{Console, Entry, History, LevelFilter, Levels, Logger};

/// Nanoseconds that each of `count` takes, at the best of ten times.
fn measure(name: &str, count: u32, log: impl Fn(u32)) {
    let time = |_| {
        let start = Instant::now();
        (0..count).for_each(|i| log(black_box(i)));
        start.elapsed().as_secs_f64() * 1e9 / f64::from(count)
    };
    println!("{:8.1} ns  {name}", (0..10).map(time).fold(f64::MAX, f64::min));
}

fn main() -> Result<(), Box<dyn Error>> {
    let info = |i| log::info!("{i} of {} tracks", 12);
    measure("no logger", 1_000_000, info);

    // As many names as a game has.
    let levels: Levels = "info,wgpu*=warn,naga=warn,symphonia*=error,cosmic_text=warn,vinyl::engine=debug".parse()?;
    let logger = Logger::new(levels);
    logger.install()?;
    let nobody = logger.add(|entry: &Entry| _ = black_box(entry));
    measure("disabled everywhere", 1_000_000, |i| log::trace!("{i} of {} tracks", 12));
    measure("disabled for its logger", 1_000_000, |i| log::debug!("{i} of {} tracks", 12));
    measure("a closure that does nothing", 100_000, info);
    measure("the same, from a text that is there", 100_000, |_| log::info!("tracks"));
    let named = logger.named("vinyl::engine");
    measure("the same, from a named logger", 100_000, |i| named.info(format_args!("{i} of {} tracks", 12)));
    nobody.remove();

    let history = History::new(400, 256 * 1024);
    let kept = logger.add(history.clone());
    measure("the history", 100_000, info);
    let done = AtomicBool::new(false);
    thread::scope(|others| {
        (0..3).for_each(|_| {
            drop(others.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    info(0)
                }
            }))
        });
        measure("the history, while three more threads log", 100_000, info);
        done.store(true, Ordering::Relaxed);
    });
    measure("a snapshot of its 400 entries", 1000, |_| _ = black_box(history.entries()));
    kept.set_level(LevelFilter::Off);

    let path = env::temp_dir().join(format!("vinyl-logging-{}.log", std::process::id()));
    let file = fs::File::create(&path)?;
    let written = logger.add(move |entry: &Entry| _ = (&file).write_all(format!("{entry}\n").as_bytes()));
    measure("a file", 10_000, info);
    written.remove();
    fs::remove_file(path)?;

    logger.add(Console::new());
    measure("the console, wherever that goes", 10_000, info);
    Ok(())
}
