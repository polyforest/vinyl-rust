use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

/// Wakes a thread that waits for work. A ring is kept until it is heard.
///
/// `std::thread::park` won't do: a thread that has to wait for a `LazyLock` or a `Once` parks too,
/// and takes a wake-up that was meant for its own loop.
#[derive(Clone, Default)]
pub struct Bell(Arc<(Mutex<bool>, Condvar)>);

impl Bell {
    pub fn ring(&self) {
        let (rung, heard) = &*self.0;
        *rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
        heard.notify_one();
    }

    /// Returns once it has rung since the last time, or after `timeout`.
    pub fn wait(&self, timeout: Option<Duration>) {
        let (rung, heard) = &*self.0;
        let own = rung.lock().unwrap_or_else(PoisonError::into_inner);
        let mut own = match timeout {
            Some(time) => heard.wait_timeout_while(own, time, |rung| !*rung).unwrap_or_else(PoisonError::into_inner).0,
            None => heard.wait_while(own, |rung| !*rung).unwrap_or_else(PoisonError::into_inner),
        };
        *own = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Instant};

    #[test]
    fn a_ring_waits_to_be_heard() {
        let bell = Bell::default();
        let (done, heard) = mpsc::channel();
        bell.ring();
        let own = bell.clone();
        thread::spawn(move || {
            // Whatever else parks this thread.
            thread::park_timeout(Duration::ZERO);
            own.wait(None);
            done.send(()).unwrap();
            own.wait(None);
            done.send(()).unwrap();
        });
        heard.recv_timeout(Duration::from_secs(5)).expect("the first ring");
        assert!(heard.recv_timeout(Duration::from_millis(30)).is_err(), "it only counts once");
        bell.ring();
        heard.recv_timeout(Duration::from_secs(5)).expect("the second ring");
        let start = Instant::now();
        bell.wait(Some(Duration::from_millis(10)));
        assert!(start.elapsed() >= Duration::from_millis(10));
    }
}
