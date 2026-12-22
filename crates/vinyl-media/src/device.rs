use std::{
    sync::{Arc, Mutex, PoisonError, Weak, mpsc},
    thread,
    time::Duration,
};

use cpal::{
    ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

/// Left and right.
pub type Frame = [f32; 2];

/// Something that makes sound. It runs where a delay is audible: no locks, files or allocation.
pub trait Render: Send {
    /// Adds sound to `out`, which plays at `rate` frames a second. Returns whether to go on.
    fn render(&mut self, out: &mut [Frame], rate: u32) -> bool;
}

/// Where sound comes out: the system's default output, whichever that is at the time. Clones are
/// the same device. It closes with the last of them.
#[derive(Clone)]
pub struct Device(Arc<Shared>);

struct Shared {
    /// Voices that have yet to join the mixer.
    joining: Mutex<Vec<Box<dyn Render>>>,
    /// Voices that are done, to be freed where that may take time.
    done: Mutex<Vec<Box<dyn Render>>>,
    mixer: Mutex<Mixer>,
    /// Tells the thread that holds the stream to open it again, or to stop when it hangs up.
    reopen: Option<mpsc::Sender<()>>,
}

#[derive(Default)]
struct Mixer {
    voices: Vec<Box<dyn Render>>,
}

impl Device {
    /// Opens the default output in the background. If there is none, it waits for one.
    pub fn open() -> Self {
        let (reopen, reopened) = mpsc::channel();
        let device = Self::new(Some(reopen));
        let shared = Arc::downgrade(&device.0);
        let spawned = thread::Builder::new().name("audio device".into()).spawn(move || hold(&shared, &reopened));
        if let Err(error) = spawned {
            log::error!("there will be no sound: {error}");
        }
        device
    }

    /// A device without an output, whose sound is only made by [`Self::render`].
    pub fn offline() -> Self {
        Self::new(None)
    }

    fn new(reopen: Option<mpsc::Sender<()>>) -> Self {
        // Joining must not allocate later.
        let voices = Vec::with_capacity(64);
        Self(Arc::new(Shared {
            joining: Mutex::default(),
            done: Mutex::new(Vec::with_capacity(64)),
            mixer: Mutex::new(Mixer { voices }),
            reopen,
        }))
    }

    pub fn add(&self, voice: impl Render + 'static) {
        lock(&self.0.done).clear();
        lock(&self.0.joining).push(Box::new(voice));
    }

    /// Makes the next sound, replacing what is in `out`.
    pub fn render(&self, out: &mut [Frame], rate: u32) {
        self.0.render(out, rate);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn render(&self, out: &mut [Frame], rate: u32) {
        out.fill([0.0; 2]);
        // Only taken by another stream, while one replaces the other.
        let Ok(mut mixer) = self.mixer.try_lock() else { return };
        if let Ok(mut joining) = self.joining.try_lock() {
            mixer.voices.append(&mut joining);
        }
        let mut i = 0;
        while i < mixer.voices.len() {
            if mixer.voices[i].render(out, rate) {
                i += 1;
            } else if let Ok(mut done) = self.done.try_lock() {
                done.push(mixer.voices.swap_remove(i));
            } else {
                i += 1;
            }
        }
        for sample in out.as_flattened_mut() {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}

/// Keeps a stream open until the device is dropped.
fn hold(shared: &Weak<Shared>, reopened: &mpsc::Receiver<()>) {
    let mut complained = false;
    loop {
        let stream = match open(shared) {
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

fn open(shared: &Weak<Shared>) -> Result<Stream, cpal::Error> {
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
