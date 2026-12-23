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

/// Gets media from wherever it is. Called from several threads, and may take its time. In a browser
/// it is called between frames, and a worker's may wait for a server.
pub trait Fetch: Send + Sync + 'static {
    fn fetch(&self, request: &Request) -> Result<Vec<u8>, FetchError>;
}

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
        #[cfg(target_arch = "wasm32")]
        return browser(request);
        #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
        if request.uri.starts_with("http:") || request.uri.starts_with("https:") {
            return self.http(request);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Err(FetchError::permanent(format!("{} is not an address this player can open", request.uri)))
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

/// Asks the server and waits for it, which only a worker may.
#[cfg(target_arch = "wasm32")]
fn browser(request: &Request) -> Result<Vec<u8>, FetchError> {
    use wasm_bindgen::JsValue;
    use web_sys::{XmlHttpRequest, XmlHttpRequestResponseType};

    let ask = || -> Result<_, JsValue> {
        let own = XmlHttpRequest::new()?;
        own.open_with_async("GET", &request.uri, false)?;
        own.set_response_type(XmlHttpRequestResponseType::Arraybuffer);
        if let Some(range) = request.range {
            own.set_request_header("Range", &format!("bytes={range}"))?;
        }
        own.send()?;
        Ok((own.status()?, own.response()?))
    };
    let (status, body) = ask().map_err(|error| FetchError::temporary(format!("{}: {error:?}", request.uri)))?;
    if !matches!(status, 200 | 206) {
        let message = format!("{}: status {status}", request.uri);
        return Err(FetchError { message, temporary: temporary(status) });
    }
    Ok(asked_for(js_sys::Uint8Array::new(&body).to_vec(), request.range.filter(|_| status == 200)))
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

#[cfg(not(target_arch = "wasm32"))]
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
        drop(jobs);
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.added.notify_one();
        #[cfg(target_arch = "wasm32")]
        {
            let shared = self.shared.clone();
            wasm_bindgen_futures::spawn_local(async move { shared.work().await });
        }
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

    /// Gets what a job asks for, unless that was cancelled. A failure that may pass is worth another
    /// try.
    fn try_once(&self, job: &Job, last: bool) -> Option<Fetched> {
        if job.cancelled.load(Relaxed) {
            return None;
        }
        let start = Instant::now();
        let result = self.fetch.fetch(&job.request);
        if !last && result.as_ref().is_err_and(|error| error.temporary) {
            return None;
        }
        let bytes = result.as_ref().map_or(0, Vec::len);
        Some(Fetched { result, transfer: Transfer { start, end: Instant::now(), bytes } })
    }

    /// Does the most urgent of the jobs.
    #[cfg(target_arch = "wasm32")]
    async fn work(&self) {
        // Frames go on between two of them.
        gloo_timers::future::TimeoutFuture::new(0).await;
        let job = {
            let mut jobs = self.lock();
            if jobs.closed { None } else { jobs.waiting.pop_front() }
        };
        let Some(job) = job else { return };
        let mut done = self.try_once(&job, false);
        if done.is_none() {
            gloo_timers::future::TimeoutFuture::new(RETRY_AFTER.as_millis() as u32).await;
            done = self.try_once(&job, true);
        }
        if let Some(own) = done {
            (job.done)(own);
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
            let mut done = self.try_once(&job, false);
            if done.is_none() && !job.cancelled.load(Relaxed) {
                thread::sleep(RETRY_AFTER);
                done = self.try_once(&job, true);
            }
            if let Some(own) = done {
                (job.done)(own);
            }
        }
    }
}
