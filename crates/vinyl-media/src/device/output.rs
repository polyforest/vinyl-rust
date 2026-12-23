//! The system's output, through CPAL.

use super::Shared;
use cpal::{
    ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{Arc, Weak, mpsc},
    thread,
    time::Duration,
};

/// Plays what the device renders until that is dropped, and starts over whenever `reopened` says so.
pub fn open(shared: &Arc<Shared>, reopened: mpsc::Receiver<()>) {
    let shared = Arc::downgrade(shared);
    let spawned = thread::Builder::new().name("audio device".into()).spawn(move || hold(&shared, &reopened));
    if let Err(error) = spawned {
        log::error!("there will be no sound: {error}");
    }
}

/// Keeps a stream open until the device is dropped.
fn hold(shared: &Weak<Shared>, reopened: &mpsc::Receiver<()>) {
    let mut complained = false;
    loop {
        let stream = match stream(shared) {
            Ok(stream) => {
                complained = false;
                Some(stream)
            }
            Err(error) => {
                if !std::mem::replace(&mut complained, true) {
                    log::warn!("no sound output: {error}");
                }
                None
            }
        };
        let message = match stream {
            Some(_) => reopened.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            None => reopened.recv_timeout(Duration::from_secs(2)),
        };
        if matches!(message, Err(mpsc::RecvTimeoutError::Disconnected)) {
            return;
        }
        drop(stream);
        while reopened.try_recv().is_ok() {}
    }
}

fn stream(shared: &Weak<Shared>) -> Result<Stream, cpal::Error> {
    let device =
        cpal::default_host().default_output_device().ok_or_else(|| cpal::Error::from(ErrorKind::DeviceNotAvailable))?;
    let config = device.default_output_config()?;
    log::info!("sound output: {device}, {} Hz, {} channels", config.sample_rate(), config.channels());
    let format = config.sample_format();
    let config = config.config();
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, shared),
        SampleFormat::I16 => build::<i16>(&device, config, shared),
        SampleFormat::I24 => build::<cpal::I24>(&device, config, shared),
        SampleFormat::I32 => build::<i32>(&device, config, shared),
        SampleFormat::F64 => build::<f64>(&device, config, shared),
        SampleFormat::U8 => build::<u8>(&device, config, shared),
        SampleFormat::U16 => build::<u16>(&device, config, shared),
        SampleFormat::I8 => build::<i8>(&device, config, shared),
        _ => Err(ErrorKind::UnsupportedConfig.into()),
    }?;
    stream.play()?;
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: &Weak<Shared>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels.max(1));
    let rate = config.sample_rate;
    let (mixing, failing) = (shared.clone(), shared.clone());
    let mut block = [[0.0; 2]; 256];
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            let Some(shared) = mixing.upgrade() else { return out.fill(T::from_sample(0.0)) };
            for out in out.chunks_mut(block.len() * channels) {
                let block = &mut block[..out.len() / channels];
                shared.render(block, rate);
                for (out, frame) in out.chunks_exact_mut(channels).zip(block) {
                    match out {
                        [mono] => *mono = T::from_sample((frame[0] + frame[1]) / 2.0),
                        [left, right, rest @ ..] => {
                            *left = T::from_sample(frame[0]);
                            *right = T::from_sample(frame[1]);
                            rest.fill(T::from_sample(0.0));
                        }
                        [] => {}
                    }
                }
            }
        },
        move |error| match error.kind() {
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => log::info!("sound output: {error}"),
            ErrorKind::Xrun => log::debug!("sound output: {error}"),
            _ => {
                log::warn!("sound output: {error}");
                if let Some(reopen) = failing.upgrade().and_then(|shared| shared.reopen.clone()) {
                    let _ = reopen.send(());
                }
            }
        },
        None,
    )
}
