use std::sync::{Arc, Mutex, PoisonError, mpsc};

#[cfg(not(target_arch = "wasm32"))]
mod output;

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
    #[cfg_attr(target_arch = "wasm32", expect(dead_code, reason = "nothing is opened there"))]
    reopen: Option<mpsc::Sender<()>>,
}

#[derive(Default)]
struct Mixer {
    voices: Vec<Box<dyn Render>>,
}

impl Device {
    /// Opens the default output in the background. If there is none, it waits for one.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open() -> Self {
        let (reopen, reopened) = mpsc::channel();
        let device = Self::new(Some(reopen));
        output::open(&device.0, reopened);
        device
    }

    /// A device without an output, whose sound is only made by [`Self::render`]. In a browser the
    /// page plays that, from an audio worklet for example.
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
