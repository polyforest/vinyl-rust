//! The one logger that a process has for the `log` crate, so all of it is one test.

use log::{Level, LevelFilter};
use std::{
    panic,
    sync::{Arc, Mutex},
    thread,
};
use vinyl_util::logging::{Entry, History, Levels, Logger, log_timer};

mod engine {
    pub fn starts() {
        log::debug!("{} tracks", 3);
    }
}

#[test]
fn it_takes_what_the_log_crate_logs() {
    let logger = Logger::new("warn,logging::engine=debug".parse::<Levels>().unwrap());
    let history = History::default();
    let added = logger.add(history.clone());
    log::error!("too early");
    // Whichever of them it is called on.
    logger.named("any").install().unwrap();
    assert!(logger.install().is_err());
    let logged = || {
        let own: Vec<_> =
            history.entries().iter().map(|own| format!("{} {}: {}", own.level, own.target, own.text)).collect();
        history.clear();
        own
    };

    // A module's path is the name of its logger.
    engine::starts();
    log::info!("too much");
    log::warn!("low");
    log::error!(target: "game::save", "lost");
    assert_eq!(logged(), ["DEBUG logging::engine: 3 tracks", "WARN logging: low", "ERROR game::save: lost"]);
    assert!(log::log_enabled!(target: "logging::engine::queue", Level::Debug) && !log::log_enabled!(Level::Debug));
    log_timer("logging::engine", "loaded")();
    assert!(logged()[0].starts_with("DEBUG logging::engine: loaded "));
    log::error!(logger: logger.named("own"), "by itself");
    assert_eq!(logged(), ["ERROR own: by itself"]);

    // What nobody takes ends at the macros.
    assert_eq!(log::max_level(), LevelFilter::Debug);
    logger.named("game").set_level(LevelFilter::Trace);
    assert_eq!(log::max_level(), LevelFilter::Trace);
    added.set_level(LevelFilter::Info);
    assert_eq!(log::max_level(), LevelFilter::Info);
    logger.set_levels(LevelFilter::Error);
    assert_eq!(log::max_level(), LevelFilter::Error);
    engine::starts();
    assert!(logged().is_empty());

    // A panic is told while it happens, also that of a handler that holds a lock.
    let told = Arc::new(Mutex::new(Vec::new()));
    let (own, kept) = (history.clone(), told.clone());
    panic::set_hook(Box::new(move |info| {
        let why = info.payload().downcast_ref::<&str>().unwrap();
        log::error!("{why}");
        kept.lock().unwrap().push(own.entries().iter().any(|own| own.text == *why));
    }));
    let lock = Mutex::new(());
    let bad = logger.add(move |entry: &Entry| {
        let _own = lock.lock();
        if entry.text == "last words" {
            log::error!("before it");
            panic!("the handler broke");
        }
    });
    assert!(thread::spawn(|| log::error!("last words")).join().is_err());
    assert!(thread::spawn(|| panic!("the thread broke")).join().is_err());
    _ = panic::take_hook();
    assert_eq!(*told.lock().unwrap(), [true; 2]);
    let all = ["last words", "the handler broke", "before it", "the thread broke"];
    assert_eq!(logged(), all.map(|own| format!("ERROR logging: {own}")));
    bad.remove();
    added.remove();
    assert_eq!(log::max_level(), LevelFilter::Off);
    log::logger().flush();
}
