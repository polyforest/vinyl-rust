use std::{
    collections::VecDeque,
    fmt,
    io::{Read, Seek, SeekFrom},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
#[cfg(not(target_arch = "wasm32"))]
use std::{sync::Condvar, thread};

use vinyl_util::{ByteRange, uri};
use web_time::{Duration, Instant};

use crate::bandwidth::Transfer;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Request {
    pub uri: String,
    pub range: Option<ByteRange>,
}

/// Gets media from wherever it is.
pub trait Fetch: Send + Sync + 'static {
    /// Called from several threads, and may take its time.
    fn fetch(&self, request: &Request) -> Result<Vec<u8>, FetchError>;
    /// The same in a browser, where nothing else goes on while [`fetch`](Self::fetch) takes its time. Unless this is
    /// there too, what that returns.
    #[cfg(target_arch = "wasm32")]
    fn fetch_later(&self, request: &Request) -> Later {
        Box::pin(std::future::ready(self.fetch(request)))
    }
}

/// What arrives later in a browser.
#[cfg(target_arch = "wasm32")]
pub type Later = std::pin::Pin<Box<dyn Future<Output = Result<Vec<u8>, FetchError>>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    pub message: String,
    /// Whether another try may help.
    pub temporary: bool,
}

impl FetchError {
    pub fn permanent(message: impl Into<String>) -> Self {
        Self { message: message.into(), temporary: false }
    }

    pub fn temporary(message: impl Into<String>) -> Self {
        Self { message: message.into(), temporary: true }
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// Reads `file:` addresses, and `http:` and `https:` ones with the `http` feature.
#[derive(Default)]
pub struct DefaultFetch {
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    agent: std::sync::OnceLock<ureq::Agent>,
}

impl Fetch for DefaultFetch {
    fn fetch(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
        if let Some(path) = uri::to_path(&request.uri) {
            return read(&path, request.range)
                .map_err(|error| FetchError::permanent(format!("{}: {error}", path.display())));
        }
        #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
        if request.uri.starts_with("http:") || request.uri.starts_with("https:") {
            return self.http(request);
        }
        Err(FetchError::permanent(format!("{} is not an address this player can open", request.uri)))
    }
    #[cfg(target_arch = "wasm32")]
    fn fetch_later(&self, request: &Request) -> Later {
        Box::pin(browser::fetch(request.clone()))
    }
}

fn read(path: &std::path::Path, range: Option<ByteRange>) -> std::io::Result<Vec<u8>> {
    let Some(range) = range else { return std::fs::read(path) };
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(range.start))?;
    let mut bytes = Vec::new();
    let length = range.end.map_or(u64::MAX, |end| (end + 1).saturating_sub(range.start));
    file.take(length).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::{FetchError, Request, asked_for, temporary};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Headers, RequestInit, Response};

    #[wasm_bindgen]
    extern "C" {
        /// A page's or a worker's own.
        #[wasm_bindgen(js_name = fetch)]
        fn ask(address: &str, how: &RequestInit) -> js_sys::Promise;
    }

    pub async fn fetch(request: Request) -> Result<Vec<u8>, FetchError> {
        let failed = |error: JsValue| FetchError::temporary(format!("{}: {error:?}", request.uri));
        let how = RequestInit::new();
        if let Some(range) = request.range {
            let headers = Headers::new().map_err(failed)?;
            headers.set("Range", &format!("bytes={range}")).map_err(failed)?;
            how.set_headers(&headers);
        }
        let answer = JsFuture::from(ask(&request.uri, &how)).await.map_err(failed)?;
        let answer: Response = answer.unchecked_into();
        let status = answer.status();
        if !matches!(status, 200 | 206) {
            let message = format!("{}: status {status}", request.uri);
            return Err(FetchError { message, temporary: temporary(status) });
        }
        let body = JsFuture::from(answer.array_buffer().map_err(failed)?).await.map_err(failed)?;
        Ok(asked_for(js_sys::Uint8Array::new(&body).to_vec(), request.range.filter(|_| status == 200)))
    }
}

/// Whether to ask a server again that says so.
#[cfg(any(feature = "http", target_arch = "wasm32"))]
fn temporary(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..)
}

/// The part of a whole file that was asked for, as some servers ignore ranges.
#[cfg(any(feature = "http", target_arch = "wasm32"))]
fn asked_for(whole: Vec<u8>, range: Option<ByteRange>) -> Vec<u8> {
    let Some(range) = range else { return whole };
    let end = range.end.map_or(whole.len(), |end| whole.len().min(end as usize + 1));
    whole.get(range.start as usize..end).unwrap_or_default().to_vec()
}

#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
impl DefaultFetch {
    fn http(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
        let agent = self.agent.get_or_init(|| {
            ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_recv_response(Some(Duration::from_secs(20)))
                .timeout_recv_body(Some(Duration::from_secs(60)))
                .build()
                .into()
        });
        let mut get = agent.get(&request.uri);
        if let Some(range) = request.range {
            get = get.header("Range", format!("bytes={range}"));
        }
        let failed = |error: ureq::Error| match error {
            ureq::Error::StatusCode(status) => {
                FetchError { message: format!("{}: status {status}", request.uri), temporary: temporary(status) }
            }
            error => FetchError::temporary(format!("{}: {error}", request.uri)),
        };
        let mut response = get.call().map_err(failed)?;
        let whole = response.status() == 200;
        let bytes = response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(failed)?;
        Ok(asked_for(bytes, request.range.filter(|_| whole)))
    }
}

/// Fetches in the background, urgent requests first.
pub(crate) struct Fetcher {
    shared: Arc<Queue>,
}

struct Queue {
    jobs: Mutex<Jobs>,
    #[cfg(not(target_arch = "wasm32"))]
    added: Condvar,
    fetch: Arc<dyn Fetch>,
}

#[derive(Default)]
struct Jobs {
    waiting: VecDeque<Job>,
    closed: bool,
    /// How many are done at the moment.
    #[cfg(target_arch = "wasm32")]
    busy: usize,
}

struct Job {
    request: Request,
    cancelled: Arc<AtomicBool>,
    done: Box<dyn FnOnce(Fetched) + Send>,
}

pub(crate) struct Fetched {
    pub result: Result<Vec<u8>, FetchError>,
    pub transfer: Transfer,
}

/// Dropping it cancels the request, if it has not begun.
pub(crate) struct Pending(Arc<AtomicBool>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// How many are done at the same time.
const WORKERS: usize = 4;
/// "One max retry is sufficient to get the most out of retries", as Vinyl has it.
const RETRY_AFTER: Duration = Duration::from_secs(1);

impl Fetcher {
    #[cfg(target_arch = "wasm32")]
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        Self { shared: Arc::new(Queue { jobs: Mutex::default(), fetch }) }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        let shared = Arc::new(Queue { jobs: Mutex::default(), added: Condvar::new(), fetch });
        for _ in 0..WORKERS {
            let shared = shared.clone();
            let spawned = thread::Builder::new().name("vinyl fetch".into()).spawn(move || shared.work());
            if let Err(error) = spawned {
                log::error!("media cannot be fetched: {error}");
            }
        }
        Self { shared }
    }

    /// `done` runs on a thread of the fetcher, or in a browser once this has returned.
    pub fn start(&self, request: Request, urgent: bool, done: impl FnOnce(Fetched) + Send + 'static) -> Pending {
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = Job { request, cancelled: cancelled.clone(), done: Box::new(done) };
        let mut jobs = self.shared.lock();
        if urgent {
            jobs.waiting.push_front(job);
        } else {
            jobs.waiting.push_back(job);
        }
        #[cfg(target_arch = "wasm32")]
        if jobs.busy < WORKERS {
            jobs.busy += 1;
            let shared = self.shared.clone();
            wasm_bindgen_futures::spawn_local(async move { shared.work().await });
        }
        drop(jobs);
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.added.notify_one();
        Pending(cancelled)
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.added.notify_all();
    }
}

impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a job is told of its request. A failure that may pass is worth another try.
    fn answer(start: Instant, result: Result<Vec<u8>, FetchError>, last: bool) -> Option<Fetched> {
        if !last && result.as_ref().is_err_and(|error| error.temporary) {
            return None;
        }
        let bytes = result.as_ref().map_or(0, Vec::len);
        Some(Fetched { result, transfer: Transfer { start, end: Instant::now(), bytes } })
    }

    /// Does one job after the other, until there are none.
    #[cfg(target_arch = "wasm32")]
    async fn work(&self) {
        use gloo_timers::future::TimeoutFuture;
        loop {
            // What is asked for together is done by its urgency.
            TimeoutFuture::new(0).await;
            let job = {
                let mut jobs = self.lock();
                let next = if jobs.closed { None } else { jobs.waiting.pop_front() };
                let Some(job) = next else {
                    jobs.busy -= 1;
                    return;
                };
                job
            };
            for last in [false, true] {
                if last && !job.cancelled.load(Relaxed) {
                    TimeoutFuture::new(RETRY_AFTER.as_millis() as u32).await;
                }
                if job.cancelled.load(Relaxed) {
                    break;
                }
                let start = Instant::now();
                let result = self.fetch.fetch_later(&job.request).await;
                if let Some(own) = Self::answer(start, result, last) {
                    (job.done)(own);
                    break;
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn work(&self) {
        loop {
            let job = {
                let mut jobs = self.lock();
                loop {
                    if jobs.closed {
                        return;
                    }
                    if let Some(job) = jobs.waiting.pop_front() {
                        break job;
                    }
                    jobs = self.added.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                }
            };
            for last in [false, true] {
                if last && !job.cancelled.load(Relaxed) {
                    thread::sleep(RETRY_AFTER);
                }
                if job.cancelled.load(Relaxed) {
                    break;
                }
                let start = Instant::now();
                if let Some(own) = Self::answer(start, self.fetch.fetch(&job.request), last) {
                    (job.done)(own);
                    break;
                }
            }
        }
    }
}
