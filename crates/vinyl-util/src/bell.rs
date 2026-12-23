use std::{io, time::Duration};

#[cfg(not(target_arch = "wasm32"))]
pub use native::Bell;
#[cfg(target_arch = "wasm32")]
pub use web::Bell;

/// What a loop that attends to a [`Bell`] does after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    /// Goes on once it rings.
    Ring,
    /// Goes on once it rings, or after this long.
    Within(Duration),
    Stop,
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::{Then, io};
    use std::{
        sync::{Arc, Condvar, Mutex, PoisonError},
        thread::Builder,
        time::Duration,
    };

    /// Wakes a loop that waits for work. A ring is kept until it is heard.
    ///
    /// `std::thread::park` won't do: a thread that has to wait for a `LazyLock` or a `Once` parks
    /// too, and takes a wake-up that was meant for its own loop.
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
                Some(time) => {
                    heard.wait_timeout_while(own, time, |rung| !*rung).unwrap_or_else(PoisonError::into_inner).0
                }
                None => heard.wait_while(own, |rung| !*rung).unwrap_or_else(PoisonError::into_inner),
            };
            *own = false;
        }

        /// Takes a step now and whenever it rings, until a step says to stop: on a thread of this
        /// name, or in a browser as a task of the page. `begin` makes the steps there.
        pub fn attend<S: FnMut() -> Then>(
            &self,
            name: &str,
            begin: impl FnOnce() -> S + Send + 'static,
        ) -> io::Result<()> {
            let own = self.clone();
            let run = move || {
                let mut step = begin();
                loop {
                    match step() {
                        Then::Ring => own.wait(None),
                        Then::Within(time) => own.wait(Some(time)),
                        Then::Stop => return,
                    }
                }
            };
            Builder::new().name(name.into()).spawn(run)?;
            Ok(())
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::{Then, io};
    use gloo_timers::future::TimeoutFuture;
    use std::{
        future::poll_fn,
        pin::pin,
        sync::{Arc, Mutex, PoisonError},
        task::{Poll, Waker},
    };

    #[derive(Default)]
    struct State {
        rung: bool,
        waits: Option<Waker>,
    }

    /// Wakes a loop that waits for work. A ring is kept until it is heard.
    #[derive(Clone, Default)]
    pub struct Bell(Arc<Mutex<State>>);

    impl Bell {
        pub fn ring(&self) {
            let waits = {
                let mut own = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                own.rung = true;
                own.waits.take()
            };
            if let Some(own) = waits {
                own.wake();
            }
        }

        async fn heard(&self, milliseconds: Option<u32>) {
            let mut timer = milliseconds.map(TimeoutFuture::new);
            poll_fn(|cx| {
                let mut own = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                if std::mem::take(&mut own.rung) {
                    return Poll::Ready(());
                }
                own.waits = Some(cx.waker().clone());
                drop(own);
                timer.as_mut().map_or(Poll::Pending, |own| pin!(own).poll(cx))
            })
            .await;
        }

        /// Takes a step now and whenever it rings, until a step says to stop: on a thread of this
        /// name, or in a browser as a task of the page. `begin` makes the steps there.
        pub fn attend<S: FnMut() -> Then + 'static>(
            &self,
            _name: &str,
            begin: impl FnOnce() -> S + Send + 'static,
        ) -> io::Result<()> {
            let own = self.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let mut step = begin();
                loop {
                    match step() {
                        Then::Ring => own.heard(None).await,
                        Then::Within(time) => own.heard(Some(time.as_millis() as u32)).await,
                        Then::Stop => return,
                    }
                }
            });
            Ok(())
        }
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

    #[test]
    fn a_loop_goes_on_when_it_rings_or_time_is_up() {
        let bell = Bell::default();
        let (done, heard) = mpsc::channel();
        let steps = [Then::Within(Duration::from_millis(5)), Then::Ring, Then::Stop];
        let begin = move || {
            let mut steps = steps.into_iter();
            move || {
                let own = steps.next().unwrap();
                done.send(own).unwrap();
                own
            }
        };
        bell.attend("steps", begin).unwrap();
        let next = || heard.recv_timeout(Duration::from_millis(500));
        assert_eq!([next(), next()], [Ok(steps[0]), Ok(steps[1])]);
        assert!(next().is_err(), "it waits for the ring");
        bell.ring();
        assert_eq!(next(), Ok(Then::Stop));
        assert_eq!(next(), Err(mpsc::RecvTimeoutError::Disconnected));
    }
}
