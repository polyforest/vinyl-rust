use std::{
    collections::VecDeque,
    fmt,
    io::{Read, Seek, SeekFrom},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use vinyl_util::{ByteRange, uri};

use crate::bandwidth::Transfer;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Request {
    pub uri: String,
    pub range: Option<ByteRange>,
}

/// Gets media from wherever it is. Called from several threads, and may take its time.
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
    #[cfg(feature = "http")]
    agent: std::sync::OnceLock<ureq::Agent>,
}

impl Fetch for DefaultFetch {
    fn fetch(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
        if let Some(path) = uri::to_path(&request.uri) {
            return read(&path, request.range)
                .map_err(|error| FetchError::permanent(format!("{}: {error}", path.display())));
        }
        #[cfg(feature = "http")]
        if request.uri.starts_with("http:") || request.uri.starts_with("https:") {
            return self.http(request);
        }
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

#[cfg(feature = "http")]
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
            ureq::Error::StatusCode(status) => FetchError {
                message: format!("{}: status {status}", request.uri),
                temporary: matches!(status, 408 | 429 | 500..),
            },
            error => FetchError::temporary(format!("{}: {error}", request.uri)),
        };
        let mut response = get.call().map_err(failed)?;
        let whole = response.status() == 200;
        let bytes = response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(failed)?;
        Ok(match request.range {
            // Some servers ignore ranges.
            Some(range) if whole => {
                let end = range.end.map_or(bytes.len(), |end| bytes.len().min(end as usize + 1));
                bytes.get(range.start as usize..end).unwrap_or_default().to_vec()
            }
            _ => bytes,
        })
    }
}

/// Fetches in the background, urgent requests first.
pub(crate) struct Fetcher {
    shared: Arc<Queue>,
}

struct Queue {
    jobs: Mutex<Jobs>,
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

const WORKERS: usize = 4;
/// "One max retry is sufficient to get the most out of retries", as Vinyl has it.
const RETRY_AFTER: Duration = Duration::from_secs(1);

impl Fetcher {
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

    /// `done` runs on a thread of the fetcher.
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
        self.shared.added.notify_one();
        Pending(cancelled)
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.added.notify_all();
    }
}

impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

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
            if job.cancelled.load(Relaxed) {
                continue;
            }
            let mut start = Instant::now();
            let mut result = self.fetch.fetch(&job.request);
            if result.as_ref().is_err_and(|error| error.temporary) {
                thread::sleep(RETRY_AFTER);
                if job.cancelled.load(Relaxed) {
                    continue;
                }
                start = Instant::now();
                result = self.fetch.fetch(&job.request);
            }
            let bytes = result.as_ref().map_or(0, Vec::len);
            (job.done)(Fetched { result, transfer: Transfer { start, end: Instant::now(), bytes } });
        }
    }
}
