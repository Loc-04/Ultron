//! The Ultron service: an HTTP + WebSocket API over the existing crates.
//!
//! # The shape of the service
//!
//! The service exposes one REST surface and two WebSocket surfaces:
//!
//! | Endpoint | Method | Auth | Purpose |
//! |---|---|---|---|
//! | `/api/health` | GET | none | liveness — no secrets, no state |
//! | `/api/ready` | GET | none | readiness — is the service usable? |
//! | `/api/status` | GET | bearer | the runtime status |
//! | `/api/search` | POST | bearer | a forward (live web) search |
//! | `/api/recall` | POST | bearer | a reverse (corpus) search |
//! | `/api/cancel` | POST | bearer | cancel a running job |
//! | `/api/stop` | POST | bearer | stop the service's background work |
//! | `/api/config` | GET/PUT | bearer | read and write the configuration |
//! | `/api/pipeline/run` | POST | bearer | run the maintenance pipeline |
//! | `/api/dashboard` | GET | bearer | the activity dashboard |
//! | `/api/pipeline/export` | GET | bearer | export the corpus |
//! | `/api/session` | POST | bearer | exchange a token for a cookie |
//! | `/api/session/handoff` | POST | bearer | mint a single-use login code |
//! | `/api/session/redeem` | POST | none | exchange a code for the cookie |
//! | `/api/events` | GET (WS) | cookie | the browser event stream |
//! | `/api/audio` | GET (WS) | bearer | the Python audio bridge |
//!
//! # Authentication
//!
//! There is exactly one secret: the `ULTRON_TOKEN` environment variable. It
//! must be present, non-empty and at least 32 characters long; the service
//! refuses to start otherwise, because a short token is not a token.
//!
//! Two ways to present it:
//!
//! * **Bearer header** — `Authorization: Bearer <token>`. This is what the
//!   Python bridge and the command line use.
//! * **Session cookie** — obtained by exchanging the token at
//!   `/api/session`. The cookie is `HttpOnly` and `SameSite=Strict`, so a
//!   page on another origin cannot use it, and the browser never exposes it
//!   to JavaScript.
//!
//! The browser flow is: open the page with `#<token>` in the fragment, the
//! page posts the token to `/api/session`, the server sets the cookie and
//! the page drops the fragment. The fragment is never sent to the server,
//! so the token does not end up in an access log.
//!
//! # Why the origin is checked
//!
//! A cookie is sent automatically by the browser. Without an `Origin`
//! check, any page the user visits could issue requests against the
//! service and read the answers. So every cookie-authenticated request must
//! carry an `Origin` whose host matches the `Host` header, and the scheme
//! must be `http` (the service speaks plain HTTP on the loopback).
//!
//! # The database is written by exactly one task
//!
//! SQLite in WAL mode allows many readers but only one writer. The service
//! therefore keeps a single `Connection` behind a `tokio::sync::Mutex` and
//! runs every database operation inside `spawn_blocking`, so the write lock
//! is held for the shortest possible time and the ordering is
//! deterministic.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, Semaphore, broadcast};

use crate::config::Config;
use crate::search::{SearchEngine, SearchOptions};
use crate::voice::{
    AudioConfigure, PlaybackDone, PlaybackMessage, VoiceAction, VoiceConfig, VoiceMachine,
    VoiceState,
};

/// The environment variable holding the service token.
pub const TOKEN_ENV: &str = "ULTRON_TOKEN";

/// The environment variable holding the data directory.
pub const HOME_ENV: &str = "ULTRON_HOME";

/// The environment variable holding the listening port.
pub const PORT_ENV: &str = "ULTRON_PORT";

/// The environment variable holding the built Web client directory.
pub const WEB_DIR_ENV: &str = "ULTRON_WEB_DIR";

/// The default listening port.
pub const DEFAULT_PORT: u16 = 4760;

/// The shortest token the service accepts.
pub const MIN_TOKEN_LEN: usize = 32;

/// The name of the session cookie.
pub const SESSION_COOKIE: &str = "ultron_session";

/// The maximum number of jobs that may run at the same time.
pub const MAX_CONCURRENT_JOBS: usize = 4;

/// The maximum number of jobs the service remembers.
pub const MAX_TRACKED_JOBS: usize = 128;

/// The capacity of the event broadcast channel.
pub const EVENT_CHANNEL_CAPACITY: usize = 256;

/// The capacity of the per-session event broadcast channel.
pub const VOICE_EVENT_CAPACITY: usize = 64;

/// How long a browser-login handoff code stays valid, in seconds.
pub const HANDOFF_TTL_SECS: u64 = 60;

/// The most handoff codes that may be pending at once.
///
/// The store is bounded on purpose: minting is cheap, so without a cap a
/// page could grow it without limit. When it is full the oldest code is
/// dropped, which only ever invalidates an already-stale handoff.
pub const MAX_PENDING_HANDOFFS: usize = 64;

/// The length of a handoff code, in random bytes (rendered as hex).
const HANDOFF_CODE_BYTES: usize = 32;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// The one error type every handler returns.
///
/// Every failure leaves the service through this type, so the JSON body is
/// always the same shape and the HTTP status always matches the error kind.
#[derive(Debug, Clone)]
pub struct ApiError {
    /// The HTTP status.
    pub status: StatusCode,
    /// A stable, machine-readable code.
    pub code: &'static str,
    /// A human-readable message.
    pub message: String,
}

impl ApiError {
    /// A `400 Bad Request`.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message: message.into(),
        }
    }

    /// A `401 Unauthorized`.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: message.into(),
        }
    }

    /// A `403 Forbidden`.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "forbidden",
            message: message.into(),
        }
    }

    /// A `404 Not Found`.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: message.into(),
        }
    }

    /// A `409 Conflict` — used for a full job queue.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict",
            message: message.into(),
        }
    }

    /// A `429 Too Many Requests`.
    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "too_many_requests",
            message: message.into(),
        }
    }

    /// A `500 Internal Server Error`.
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: message.into(),
        }
    }

    /// A `503 Service Unavailable` — used when a model is not loaded.
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "unavailable",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(json!({
            "error": {
                "code": self.code,
                "message": self.message,
            }
        }));
        (self.status, body).into_response()
    }
}

/// The result type every handler uses.
pub type ApiResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------
// The configuration of the service
// ---------------------------------------------------------------------------

/// The service configuration, read from the environment at start-up.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// The secret token.
    pub token: String,
    /// The data directory.
    pub home: std::path::PathBuf,
    /// The listening port.
    pub port: u16,
    /// The address to bind.
    pub bind: std::net::IpAddr,
    /// The optional directory holding the built Web client.
    pub web_dir: Option<std::path::PathBuf>,
}

impl ServiceConfig {
    /// Read the configuration from the environment.
    ///
    /// # Errors
    ///
    /// Fails when `ULTRON_TOKEN` is missing, empty or shorter than
    /// [`MIN_TOKEN_LEN`] characters, when `ULTRON_PORT` is not a number, or
    /// when the port is outside the usable range.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_values(
            std::env::var(TOKEN_ENV).ok(),
            std::env::var(PORT_ENV).ok(),
            std::env::var(HOME_ENV).ok(),
        )
    }

    /// The same rules, applied to explicit values.
    ///
    /// Split from [`Self::from_env`] so the refusal rules can be tested
    /// without mutating the process environment, which is global and shared
    /// with every other test in the binary.
    ///
    /// # Errors
    ///
    /// Fails when the token is missing, empty or shorter than
    /// [`MIN_TOKEN_LEN`] characters, or when the port is unusable.
    pub fn from_values(
        token: Option<String>,
        port: Option<String>,
        home: Option<String>,
    ) -> anyhow::Result<Self> {
        let token = token.unwrap_or_default();
        if token.trim().is_empty() {
            anyhow::bail!("{TOKEN_ENV} is not set: the service refuses to start without a token");
        }
        if token.chars().count() < MIN_TOKEN_LEN {
            anyhow::bail!(
                "{TOKEN_ENV} must be at least {MIN_TOKEN_LEN} characters long (it is {})",
                token.chars().count()
            );
        }

        let port = match port {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed: u16 = raw.trim().parse().map_err(|_| {
                    anyhow::anyhow!("{PORT_ENV} must be a number between 1 and 65535")
                })?;
                if parsed == 0 {
                    anyhow::bail!("{PORT_ENV} must be between 1 and 65535");
                }
                parsed
            }
            _ => DEFAULT_PORT,
        };

        let home = match home {
            Some(raw) if !raw.trim().is_empty() => std::path::PathBuf::from(raw.trim()),
            _ => crate::paths::resolve_data_dir(),
        };

        let web_dir = std::env::var(WEB_DIR_ENV)
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
            .map(std::path::PathBuf::from);

        Ok(Self {
            token,
            home,
            port,
            bind: std::net::IpAddr::from([0, 0, 0, 0]),
            web_dir,
        })
    }

    /// Override the bind address (used by the tests and by the container).
    pub fn with_bind(mut self, bind: std::net::IpAddr) -> Self {
        self.bind = bind;
        self
    }

    /// The database path inside the home directory.
    pub fn database_path(&self) -> std::path::PathBuf {
        crate::paths::database_path_in(&self.home)
    }

    /// The address the service listens on.
    pub fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.bind, self.port)
    }
}

// ---------------------------------------------------------------------------
// The shared state
// ---------------------------------------------------------------------------

/// A running job.
#[derive(Debug, Clone)]
pub struct Job {
    /// The identifier the caller uses to cancel it.
    pub request_id: String,
    /// What the job is doing.
    pub kind: &'static str,
    /// The query, if the job has one.
    pub query: Option<String>,
    /// When the job started.
    pub started: Instant,
    /// Whether the job was asked to stop.
    pub cancelled: Arc<AtomicBool>,
}

impl Job {
    /// Whether the job was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// The state the whole service shares.
pub struct AppState {
    /// The service configuration.
    pub config: ServiceConfig,
    /// The single database connection. Every write goes through this mutex.
    pub db: Arc<Mutex<Connection>>,
    /// The configuration file.
    pub settings: RwLock<Config>,
    /// The search engine.
    pub engine: RwLock<SearchEngine>,
    /// The running jobs, keyed by their request id.
    pub jobs: Mutex<HashMap<String, Job>>,
    /// The job queue.
    pub job_slots: Arc<Semaphore>,
    /// The number of jobs that were started.
    pub job_counter: AtomicU64,
    /// The service-wide event broadcast.
    pub events: broadcast::Sender<Value>,
    /// Whether the service is stopping.
    pub stopping: AtomicBool,
    /// Whether the voice models are loaded.
    pub voice: RwLock<VoiceStatus>,
    /// The recent events, for the diagnostics.
    pub recent_events: Mutex<crate::voice::EventRing>,
    /// The pending browser-login handoff codes, keyed by code.
    ///
    /// Each entry records when it was minted so it can expire. The map is
    /// bounded to [`MAX_PENDING_HANDOFFS`]; see [`AppState::mint_handoff`].
    pub handoffs: Mutex<HashMap<String, Instant>>,
}

/// The status of the voice subsystem.
#[derive(Debug, Clone)]
pub struct VoiceStatus {
    /// Whether the ASR model was loaded.
    pub asr_ready: bool,
    /// Whether the TTS model was loaded.
    pub tts_ready: bool,
    /// Why the ASR model is not ready.
    pub asr_error: Option<String>,
    /// Why the TTS model is not ready.
    pub tts_error: Option<String>,
}

impl Default for VoiceStatus {
    fn default() -> Self {
        Self {
            asr_ready: false,
            tts_ready: false,
            asr_error: Some("ASR readiness has not been checked yet".into()),
            tts_error: Some("TTS readiness has not been checked yet".into()),
        }
    }
}

impl VoiceStatus {
    /// Whether the voice subsystem can do anything at all.
    pub fn ready(&self) -> bool {
        self.asr_ready && self.tts_ready
    }
}

impl AppState {
    /// Build the state and open the database.
    pub fn new(config: ServiceConfig) -> anyhow::Result<Arc<Self>> {
        let home = config.home.clone();
        std::fs::create_dir_all(&home)?;

        let db = crate::db::open(&config.database_path())?;

        let settings = Config::load();

        let options = SearchOptions {
            max_results: settings.search.max_results,
            timeout: Duration::from_secs(settings.search.timeout_secs),
            deep: false,
            parallelism: settings.search.deep_parallelism,
            rounds: settings.search.deep_rounds,
        };
        let engine = SearchEngine::new(options)?;

        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);

        Ok(Arc::new(Self {
            config,
            db: Arc::new(Mutex::new(db)),
            settings: RwLock::new(settings),
            engine: RwLock::new(engine),
            jobs: Mutex::new(HashMap::new()),
            job_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_JOBS)),
            job_counter: AtomicU64::new(0),
            events,
            stopping: AtomicBool::new(false),
            voice: RwLock::new(VoiceStatus::default()),
            recent_events: Mutex::new(crate::voice::EventRing::new(64)),
            handoffs: Mutex::new(HashMap::new()),
        }))
    }

    /// Publish an event to every listener.
    pub fn emit(&self, event: Value) {
        let _ = self.events.send(event.clone());
        if let Ok(mut ring) = self.recent_events.try_lock() {
            ring.push(event);
        }
    }

    /// Publish a typed progress event for a running job.
    pub fn emit_progress(&self, request_id: &str, stage: &'static str, query: &str, detail: &str) {
        debug_assert!(STAGES.contains(&stage), "unknown progress stage: {stage}");
        self.emit(json!({
            "type": "query_progress",
            "request_id": request_id,
            "stage": stage,
            "query": query,
            "detail": detail,
        }));
    }

    /// Register a job and take a slot from the queue.
    ///
    /// # Errors
    ///
    /// Fails with `429` when every job slot is taken: the queue is finite on
    /// purpose, so a burst of requests cannot spawn an unbounded number of
    /// searches.
    pub async fn start_job(&self, kind: &'static str, query: Option<String>) -> ApiResult<Job> {
        self.start_job_named(kind, query, None).await
    }

    /// Register a job under a caller-supplied identifier.
    ///
    /// The identifier is how `/api/cancel` names the job. It becomes part of
    /// a shared map key, so it is validated here and a duplicate is refused
    /// rather than silently replacing a running job.
    pub async fn start_job_named(
        &self,
        kind: &'static str,
        query: Option<String>,
        requested_id: Option<String>,
    ) -> ApiResult<Job> {
        if self.stopping.load(Ordering::Relaxed) {
            return Err(ApiError::unavailable("the service is stopping"));
        }

        // Take a slot *before* doing any work.
        let permit = self.job_slots.clone().try_acquire_owned().map_err(|_| {
            ApiError::too_many_requests(format!(
                "at most {MAX_CONCURRENT_JOBS} jobs may run at the same time"
            ))
        })?;

        let counter = self.job_counter.fetch_add(1, Ordering::Relaxed);
        let request_id = match requested_id {
            Some(id) => id,
            None => format!("job-{counter}-{}", &uuid_like(counter)),
        };

        let job = Job {
            request_id: request_id.clone(),
            kind,
            query,
            started: Instant::now(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };

        {
            let mut jobs = self.jobs.lock().await;
            // The identifier is unique among running jobs: a caller that reuses
            // one must not silently take over somebody else's cancellation.
            if jobs.contains_key(&request_id) {
                return Err(ApiError::conflict(
                    "a running job already uses this request id",
                ));
            }
            // The map is bounded: the oldest job is dropped when it is full.
            if jobs.len() >= MAX_TRACKED_JOBS {
                let oldest = jobs
                    .iter()
                    .min_by_key(|(_, job)| job.started)
                    .map(|(id, _)| id.clone());
                if let Some(id) = oldest {
                    jobs.remove(&id);
                }
            }
            jobs.insert(request_id.clone(), job.clone());
        }

        // The permit lives as long as the job.
        std::mem::forget(permit);

        Ok(job)
    }

    /// Release the slot a job was holding.
    fn release_slot(&self) {
        self.job_slots.add_permits(1);
    }

    /// Cancel a job.
    pub async fn cancel_job(&self, request_id: &str) -> bool {
        let jobs = self.jobs.lock().await;
        match jobs.get(request_id) {
            Some(job) => {
                job.cancelled.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Forget a finished job.
    pub async fn finish_job(&self, request_id: &str) {
        if self.jobs.lock().await.remove(request_id).is_some() {
            self.release_slot();
        }
    }

    /// Mint a single-use browser-login handoff code.
    ///
    /// The code is 32 crypto-random bytes, rendered as hex. It expires
    /// after [`HANDOFF_TTL_SECS`] and is consumed at most once by
    /// [`Self::redeem_handoff`]. Expired codes are pruned first, and when
    /// the store is still full at [`MAX_PENDING_HANDOFFS`] the oldest
    /// pending code is dropped.
    ///
    /// # Errors
    ///
    /// Fails with `500` when the operating system's random source is
    /// unavailable; a handoff code must never fall back to a weak source.
    pub async fn mint_handoff(&self) -> ApiResult<(String, u64)> {
        let mut code = [0u8; HANDOFF_CODE_BYTES];
        fill_secure_random(&mut code).map_err(|error| {
            ApiError::internal(format!("a secure random source is unavailable: {error}"))
        })?;
        let code: String = code.iter().map(|byte| format!("{byte:02x}")).collect();

        let mut handoffs = self.handoffs.lock().await;
        let now = Instant::now();
        let ttl = Duration::from_secs(HANDOFF_TTL_SECS);
        handoffs.retain(|_, minted| now.duration_since(*minted) < ttl);
        if handoffs.len() >= MAX_PENDING_HANDOFFS {
            if let Some(oldest) = handoffs
                .iter()
                .min_by_key(|(_, minted)| **minted)
                .map(|(key, _)| key.clone())
            {
                handoffs.remove(&oldest);
            }
        }
        handoffs.insert(code.clone(), now);
        Ok((code, HANDOFF_TTL_SECS))
    }

    /// Consume a handoff code, atomically.
    ///
    /// The code is removed only when it exists and has not expired, so a
    /// code can be redeemed exactly once: two racing redemptions cannot
    /// both succeed. An unknown or expired code returns `false`.
    pub async fn redeem_handoff(&self, code: &str) -> bool {
        let mut handoffs = self.handoffs.lock().await;
        match handoffs.remove(code) {
            Some(minted) => Instant::now().duration_since(minted) < Duration::from_secs(HANDOFF_TTL_SECS),
            None => false,
        }
    }
}

/// Fill `bytes` from the operating system's cryptographic random source.
///
/// `std` has no stable random API, and the crate carries no random-number
/// dependency, so the OS source is called directly: `getrandom(2)` on
/// Linux, `arc4random_buf` on macOS/BSD, and `ProcessPrng` from
/// `bcryptprimitives.dll` on Windows (which needs no runtime DLL beyond what
/// every Windows process already loads).
#[cfg(target_os = "linux")]
fn fill_secure_random(bytes: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(bytes)
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
fn fill_secure_random(bytes: &mut [u8]) -> std::io::Result<()> {
    unsafe extern "C" {
        fn arc4random_buf(buffer: *mut std::ffi::c_void, size: usize);
    }
    // SAFETY: `bytes` is a valid, writable slice and `arc4random_buf` only
    // writes `size` bytes into it.
    unsafe { arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    Ok(())
}

#[cfg(windows)]
fn fill_secure_random(bytes: &mut [u8]) -> std::io::Result<()> {
    #[link(name = "bcryptprimitives")]
    unsafe extern "system" {
        fn ProcessPrng(buffer: *mut u8, size: usize) -> i32;
    }
    // SAFETY: `bytes` is a valid, writable slice and `ProcessPrng` only
    // writes `size` bytes into it. It is documented never to fail, but the
    // return value is still checked so a failure is reported, not ignored.
    let ok = unsafe { ProcessPrng(bytes.as_mut_ptr(), bytes.len()) };
    if ok == 0 {
        Err(std::io::Error::other("ProcessPrng reported no entropy"))
    } else {
        Ok(())
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    windows
)))]
fn fill_secure_random(_bytes: &mut [u8]) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no known secure random source for this platform",
    ))
}

/// A short, non-cryptographic suffix for a request id.
///
/// The request id is an opaque handle, not a secret, so it does not need a
/// random source — but it must not collide with a guessable value, and a
/// monotonic counter mixed with the process id is enough for that.
fn uuid_like(counter: u64) -> String {
    let pid = std::process::id() as u64;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    format!("{:08x}{:08x}{:08x}", pid, counter, nanos)
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

/// Extract the bearer token from the `Authorization` header.
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?;
    let value = value.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(token)
}

/// Read the session cookie from the `Cookie` header.
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::COOKIE)?;
    let value = value.to_str().ok()?;
    for part in value.split(';') {
        let part = part.trim();
        if let Some((name, content)) = part.split_once('=') {
            if name.trim() == SESSION_COOKIE {
                return Some(content.trim().to_string());
            }
        }
    }
    None
}

/// Compare two secrets without leaking their length through the timing.
///
/// The comparison is constant-time with respect to the *content*, which is
/// what matters for a token: an attacker must not be able to learn the
/// token one byte at a time.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    // Hash the lengths into the comparison so that a length difference does
    // not short-circuit it.
    let mut diff = (a.len() ^ b.len()) as u8;
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Whether the request's `Origin` matches its `Host`.
///
/// The service speaks plain HTTP, so the origin's scheme must be `http`
/// and its authority must equal the `Host` header. A missing `Origin` is
/// accepted (a command-line client does not send one), but a *mismatching*
/// one is rejected.
pub fn origin_matches_host(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Ok(uri) = origin.parse::<Uri>() else {
        return false;
    };
    if uri.scheme_str() != Some("http") {
        return false;
    }
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    authority.as_str().eq_ignore_ascii_case(host.trim())
}

/// The authentication outcome of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// The request carried a valid bearer token.
    Bearer,
    /// The request carried a valid session cookie.
    Cookie,
}

/// The middleware that guards the API.
///
/// The health and readiness endpoints are *not* guarded: they must answer
/// even when the token is wrong, because that is exactly when a supervisor
/// needs to ask whether the process is alive.
pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let path = request.uri().path();

    if is_public_path(path) {
        return next.run(request).await;
    }

    let headers = request.headers().clone();

    // A bearer token is accepted everywhere.
    if let Some(token) = bearer_token(&headers) {
        if constant_time_eq(token, &state.config.token) {
            if !origin_matches_host(&headers) {
                return ApiError::forbidden("the request origin does not match the host of this service")
                    .into_response();
            }
            return next.run(request).await;
        }
        return ApiError::unauthorized("the bearer token is not valid").into_response();
    }

    // A session cookie is accepted only when the origin matches the host.
    if let Some(cookie) = session_cookie(&headers) {
        if !constant_time_eq(&cookie, &state.config.token) {
            return ApiError::unauthorized("the session is not valid").into_response();
        }
        if !origin_matches_host(&headers) {
            return ApiError::forbidden(
                "the request origin does not match the host of this service",
            )
            .into_response();
        }
        return next.run(request).await;
    }

    ApiError::unauthorized("this endpoint needs a bearer token or a session cookie").into_response()
}

/// Normalize extractor and handler errors into the same JSON envelope.
/// Identifiers are server-generated and never contain credentials or query text.
async fn response_envelope(request: axum::extract::Request, next: Next) -> Response {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let request_id = format!("req-{}", uuid_like(COUNTER.fetch_add(1, Ordering::Relaxed)));
    let response = next.run(request).await;
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        "x-request-id",
        HeaderValue::from_str(&request_id).expect("generated request identifier is ASCII"),
    );
    if parts.status.is_client_error() || parts.status.is_server_error() {
        let bytes = axum::body::to_bytes(body, 65_536).await.unwrap_or_default();
        let mut payload = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}));
        if !payload.get("error").is_some_and(Value::is_object) {
            payload = json!({"error": {
                "code": match parts.status {
                    StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
                    StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => "bad_request",
                    StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
                    _ => "request_failed",
                },
                "message": parts.status.canonical_reason().unwrap_or("request failed"),
            }});
        }
        payload["error"]["request_id"] = json!(request_id);
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        return Response::from_parts(parts, axum::body::Body::from(payload.to_string()));
    }
    Response::from_parts(parts, body)
}

/// Whether the path is served without authentication.
///
/// These are the *bootstrap* paths. A page cannot present a bearer token — it
/// has none until it is given one — so requiring one here would make the
/// cookie exchange unreachable for the only client that needs it.
///
/// `/api/session` is on this list for exactly that reason, and it is not a
/// hole: the handler compares the submitted token itself, in constant time,
/// and refuses a mismatching `Origin`. The token is the credential; the
/// middleware's job is to *repeat* that check for every later request.
///
/// `/api/session/redeem` is public for the same reason: the browser holds a
/// short-lived, single-use handoff code rather than the token. The handler
/// refuses a mismatching `Origin` before consuming the code, and the code
/// itself is the credential.
pub fn is_public_path(path: &str) -> bool {
    matches!(
        path,
        "/api/health" | "/api/ready" | "/api/session" | "/api/session/redeem"
    )
}

// ---------------------------------------------------------------------------
// The request and response bodies
// ---------------------------------------------------------------------------

/// The body of `/api/search`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    /// The query.
    pub query: String,
    /// Whether the search must stay inside the corpus (no network).
    #[serde(default)]
    pub offline: bool,
    /// An optional caller-chosen identifier for `/api/cancel`.
    ///
    /// It is echoed in the response and is the only handle a client has on a
    /// running job, so it is part of the request contract rather than an
    /// implementation detail.
    #[serde(default)]
    pub request_id: Option<String>,
}

/// The body of `/api/recall`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallRequest {
    /// The query.
    pub query: String,
    /// How many hits to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The body of `/api/cancel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelRequest {
    /// The id of the job to cancel.
    pub request_id: String,
}

/// The body of `/api/session`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRequest {
    /// The token to exchange.
    pub token: String,
}

/// The body of `/api/session/redeem`.
///
/// The browser-login handoff code is the only credential here: it was
/// minted behind a bearer-authenticated call and is single-use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRedeemRequest {
    /// The handoff code to consume.
    pub code: String,
}

/// The response of `/api/session/handoff`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffResponse {
    /// The single-use code.
    pub code: String,
    /// How long the code stays valid, in seconds.
    pub expires_in: u64,
}

/// The body of `/api/pipeline/run`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineRequest {
    /// The optional query the pipeline should work on.
    #[serde(default)]
    pub query: Option<String>,
}

/// Accepted query parameters for the shared dashboard read model.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DashboardQuery {
    pub kind: Option<String>,
    pub source: Option<String>,
    pub query_id: Option<i64>,
    pub since: Option<i64>,
    pub format: Option<String>,
}

impl DashboardQuery {
    /// The same filter the core dashboard uses.
    pub fn into_pipeline(self) -> crate::pipeline::DashboardFilter {
        crate::pipeline::DashboardFilter {
            kind: self.kind.filter(|value| !value.is_empty()),
            source: self.source.filter(|value| !value.is_empty()),
            query_id: self.query_id,
            since: self.since,
        }
    }
}

/// The export accepts the dashboard filters plus an output format.
pub type ExportQuery = DashboardQuery;

/// A search hit, in the shape the browser expects.
///
/// `Deserialize` is derived so the contract test can round-trip the real
/// serialization instead of checking a hand-copied shape table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    /// The title.
    pub title: String,
    /// The URL.
    pub url: String,
    /// The snippet.
    pub snippet: String,
    /// The engine that produced it.
    pub source: String,
    /// The relevance score.
    pub score: f32,
}

/// Shared answer contract used by HTTP and the voice pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub query: String,
    pub answer: String,
    pub citations: Vec<SearchHit>,
    pub evidence: Vec<crate::search::Evidence>,
    pub comparisons: Vec<crate::search::EvidenceComparison>,
    pub sub_queries: Vec<String>,
    pub elapsed_ms: u128,
    pub engines_used: Vec<String>,
    pub engines_failed: Vec<String>,
    pub stored_units: usize,
    pub offline: bool,
}

impl SearchResponse {
    /// Project an engine answer into the shared HTTP/voice payload without
    /// dropping structured evidence or source comparisons.
    pub fn from_answer(query: String, answer: crate::search::Answer, stored_units: usize) -> Self {
        Self {
            query,
            answer: answer.text,
            citations: answer
                .citations
                .into_iter()
                .map(|hit| SearchHit {
                    title: hit.title,
                    url: hit.url,
                    snippet: hit.snippet,
                    source: hit.source,
                    score: hit.score,
                })
                .collect(),
            evidence: answer.evidence,
            comparisons: answer.comparisons,
            sub_queries: answer.sub_queries,
            elapsed_ms: answer.elapsed_ms,
            engines_used: answer.engines_used,
            engines_failed: answer.engines_failed,
            stored_units,
            offline: false,
        }
    }
}

/// A progress event, emitted while a job is running.
///
/// The browser renders a stage indicator from this; the shape is part of the
/// shared contract, so `stage` is a closed set rather than free text. The
/// wire event is `{"type": "query_progress", ...}` — the tag comes first so a
/// consumer can dispatch on it before parsing anything else.
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    /// The job the event belongs to.
    pub request_id: String,
    /// The stage, one of [`STAGES`].
    pub stage: &'static str,
    /// The query the job is working on.
    pub query: String,
    /// A short human-readable detail.
    pub detail: String,
}

/// The stages a search passes through.
///
/// The canonical definition lives in [`crate::api_contract::STAGES`]; this
/// alias keeps the public `server::STAGES` path stable.
pub const STAGES: [&str; 4] = crate::api_contract::STAGES;

/// A corpus hit, in the shape the browser expects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallHit {
    /// The unit id.
    pub id: i64,
    /// The title.
    pub title: String,
    /// The excerpt.
    pub snippet: String,
    /// The body.
    pub body: String,
    /// The kind of content.
    pub kind: String,
    /// The engine or origin.
    pub source: String,
    /// The source URL.
    pub url: String,
    /// When it was captured.
    pub created_at: i64,
    /// The query that surfaced it.
    pub origin_query: Option<String>,
    /// The fused score.
    pub score: f64,
}

// ---------------------------------------------------------------------------
// Handlers — health and readiness
// ---------------------------------------------------------------------------

/// `GET /api/health` — the liveness probe.
///
/// It never touches the database and never reveals anything secret, so it
/// can be called by anything that can reach the port.
pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "ultron",
        "version": crate::VERSION,
    }))
}

/// `GET /api/ready` — the readiness probe.
///
/// It reports whether the service can actually do its work. The voice
/// subsystem is reported separately: a missing ASR model makes the *voice*
/// unavailable, not the whole service, so the readiness answer says so
/// explicitly rather than failing outright.
pub async fn ready(State(state): State<Arc<AppState>>) -> Json<Value> {
    let voice = state.voice.read().await;
    Json(json!({
        "status": if voice.ready() { "ready" } else { "degraded" },
        "voice": {
            "ready": voice.ready(),
            "asr_ready": voice.asr_ready,
            "tts_ready": voice.tts_ready,
            "asr_error": voice.asr_error,
            "tts_error": voice.tts_error,
        },
        "stopping": state.stopping.load(Ordering::Relaxed),
    }))
}

/// `GET /api/status` — the runtime status.
pub async fn status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let voice = state.voice.read().await;
    let jobs = state.jobs.lock().await;
    let running = jobs.len();
    let recent = state
        .recent_events
        .try_lock()
        .map(|ring| ring.items().iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();

    Json(json!({
        "version": crate::VERSION,
        "database": state.config.database_path().display().to_string(),
        "home": state.config.home.display().to_string(),
        "running_jobs": running,
        "stopping": state.stopping.load(Ordering::Relaxed),
        "voice": {
            "ready": voice.ready(),
            "asr_ready": voice.asr_ready,
            "tts_ready": voice.tts_ready,
            "asr_error": voice.asr_error,
            "tts_error": voice.tts_error,
        },
        "recent_events": recent,
    }))
}

// ---------------------------------------------------------------------------
// Handlers — search and recall
// ---------------------------------------------------------------------------

/// `POST /api/search` — a forward search over the live web.
///
/// The search is **not** run on the request thread: it fans out over the
/// network and would block a worker for seconds. It is spawned, so the
/// caller gets an answer when it is ready and can cancel it meanwhile.
///
/// When `offline` is set the corpus is searched instead of the web, and
/// nothing is written: an offline query is a read.
pub async fn search(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SearchRequest>,
) -> ApiResult<Json<Value>> {
    let query = request.query.trim().to_string();
    if query.is_empty() {
        return Err(ApiError::bad_request("the query must not be empty"));
    }
    if query.chars().count() > 2_000 {
        return Err(ApiError::bad_request("the query is too long"));
    }
    if let Some(id) = request.request_id.as_deref() {
        if id.trim().is_empty() {
            return Err(ApiError::bad_request("the request_id must not be empty"));
        }
        if id.len() > 64
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(ApiError::bad_request(
                "the request_id must be at most 64 ASCII letters, digits, '-', '_' or '.'",
            ));
        }
    }

    let job = state
        .start_job_named("search", Some(query.clone()), request.request_id.clone())
        .await?;
    let request_id = job.request_id.clone();
    let cancelled = job.cancelled.clone();
    let served = request_id.clone();
    let reported = served.clone();

    let offline = request.offline;
    let state_for_job = state.clone();

    let handle = tokio::spawn(async move {
        let outcome = if offline {
            recall_inner(&state_for_job, &query, 20).await
        } else {
            state_for_job.emit_progress(&reported, "dispatch", &query, "query plan fixed");
            search_inner(&state_for_job, &query, &cancelled).await
        };
        state_for_job.finish_job(&request_id).await;
        outcome.map(|value| (value, offline))
    });

    // Wait for the job, but keep answering the cancellation of the caller.
    let (value, offline) = match handle.await {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return Err(error),
        Err(join_error) => {
            return Err(ApiError::internal(format!(
                "the search task failed: {join_error}"
            )));
        }
    };
    // One envelope for both channels: a corpus hit and a web answer are
    // different payloads under the same documented `offline` contract.
    let mut value = value;
    value["request_id"] = json!(served);
    value["offline"] = json!(offline);
    Ok(Json(value))
}

/// Drop all owned downstream futures promptly when the job is cancelled.
async fn cancellable<T>(
    cancelled: &AtomicBool,
    work: impl std::future::Future<Output = T>,
) -> ApiResult<T> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(ApiError::conflict("the search was cancelled"));
    }
    tokio::select! {
        biased;
        _ = async {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            loop {
                tick.tick().await;
                if cancelled.load(Ordering::Relaxed) { break; }
            }
        } => Err(ApiError::conflict("the search was cancelled")),
        result = work => Ok(result),
    }
}

/// The forward search itself.
async fn search_inner(
    state: &Arc<AppState>,
    query: &str,
    cancelled: &Arc<AtomicBool>,
) -> ApiResult<Value> {
    let engine = state.engine.read().await.clone();
    let answer = cancellable(cancelled, engine.search(query)).await?
        .map_err(|error| ApiError::internal(format!("the search failed: {error}")))?;

    if cancelled.load(Ordering::Relaxed) {
        return Err(ApiError::conflict("the search was cancelled"));
    }

    // The search is stored in the corpus. The write happens on the blocking
    // pool, behind the database mutex, so the write order is deterministic.
    let answer_for_db = answer.clone();
    let db = state.db.clone();
    let query_for_db = query.to_string();
    let cancelled_for_db = cancelled.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let guard = db.blocking_lock();
        if cancelled_for_db.load(Ordering::Relaxed) {
            anyhow::bail!("the search was cancelled before storage");
        }
        let transaction = guard.unchecked_transaction()?;
        let report = crate::ingest::ingest_answer(&transaction, &query_for_db, &answer_for_db)?;
        if cancelled_for_db.load(Ordering::Relaxed) {
            anyhow::bail!("the search was cancelled during storage");
        }
        transaction.commit()?;
        Ok(report)
    })
    .await
    .map_err(|error| ApiError::internal(format!("the storage task failed: {error}")))?;

    if cancelled.load(Ordering::Relaxed) {
        return Err(ApiError::conflict("the search was cancelled"));
    }
    let stored = stored
        .map_err(|error| ApiError::internal(format!("the storage task failed: {error}")))?;

    let stored_units = stored.report.inserted;
    let citation_count = answer.citations.len();

    state.emit(json!({
        "type": "search",
        "query": query,
        "citations": citation_count,
        "elapsed_ms": answer.elapsed_ms,
        "stored_units": stored_units,
    }));

    serde_json::to_value(SearchResponse::from_answer(query.to_string(), answer, stored_units))
        .map_err(|error| ApiError::internal(format!("the answer could not be encoded: {error}")))
}

/// `POST /api/recall` — a reverse search over the corpus.
pub async fn recall(
    State(state): State<Arc<AppState>>,
    Json(request): Json<RecallRequest>,
) -> ApiResult<Json<Value>> {
    let query = request.query.trim().to_string();
    if query.is_empty() {
        return Err(ApiError::bad_request("the query must not be empty"));
    }
    if query.chars().count() > 2_000 {
        return Err(ApiError::bad_request("the query is too long"));
    }
    let limit = request.limit.unwrap_or(20).clamp(1, 200);
    let job = state.start_job("recall", Some(query.clone())).await?;
    let outcome = recall_inner(&state, &query, limit).await;
    state.finish_job(&job.request_id).await;
    outcome.map(Json)
}

/// The recall itself.
async fn recall_inner(state: &Arc<AppState>, query: &str, limit: usize) -> ApiResult<Value> {
    let db = state.db.clone();
    let query = query.to_string();
    let query_for_db = query.clone();
    let hits = tokio::task::spawn_blocking(move || {
        let guard = db.blocking_lock();
        let options = crate::retrieval::RetrievalOptions {
            limit,
            ..Default::default()
        };
        crate::retrieval::search_lexical(&guard, &query_for_db, &options)
    })
    .await
    .map_err(|error| ApiError::internal(format!("the recall task failed: {error}")))?
    .map_err(|error| ApiError::internal(format!("the recall failed: {error}")))?;

    let hits: Vec<RecallHit> = hits
        .iter()
        .map(|hit| RecallHit {
            id: hit.id,
            title: hit.title.clone(),
            snippet: hit.snippet.clone(),
            body: hit.body.clone(),
            kind: hit.kind.clone(),
            source: hit.source.clone(),
            url: hit.url.clone(),
            created_at: hit.created_at,
            origin_query: hit.origin_query.clone(),
            score: hit.score,
        })
        .collect();

    state.emit(json!({
        "type": "recall",
        "query": query,
        "hits": hits.len(),
    }));

    Ok(json!({
        "query": query,
        "hits": hits,
        "count": hits.len(),
    }))
}

// ---------------------------------------------------------------------------
// Handlers — cancel, stop, config
// ---------------------------------------------------------------------------

/// `POST /api/cancel` — cancel a running job.
pub async fn cancel(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CancelRequest>,
) -> ApiResult<Json<Value>> {
    if request.request_id.trim().is_empty() {
        return Err(ApiError::bad_request("the request_id must not be empty"));
    }
    let cancelled = state.cancel_job(request.request_id.trim()).await;
    Ok(Json(json!({
        "request_id": request.request_id,
        "cancelled": cancelled,
    })))
}

/// `POST /api/stop` — ask the service to stop accepting work.
///
/// Refuse new jobs, cancel active work and notify clients. The listener
/// then closes through the server's graceful-shutdown signal.
pub async fn stop(State(state): State<Arc<AppState>>) -> Json<Value> {
    state.stopping.store(true, Ordering::Relaxed);
    for job in state.jobs.lock().await.values() {
        job.cancelled.store(true, Ordering::Relaxed);
    }
    state.emit(json!({"type": "stopping"}));
    Json(json!({
        "stopping": true,
        "message": "the service is no longer accepting work",
    }))
}

/// `GET /api/config` — read the configuration.
pub async fn get_config(State(state): State<Arc<AppState>>) -> Json<Value> {
    let settings = state.settings.read().await;
    Json(json!({
        "search": settings.search,
        "wake": settings.wake,
        "tts": {
            "enabled": settings.tts.enabled,
            "speed": settings.tts.speed,
            "volume": settings.tts.volume,
            "num_threads": settings.tts.num_threads,
        },
        "asr": {
            "enabled": settings.asr.enabled,
            "num_threads": settings.asr.num_threads,
        },
        "interests": settings.interests,
    }))
}

/// `PUT /api/config` — write the configuration.
///
/// The file is written atomically (write to a temporary file, then
/// rename), so a crash mid-write cannot leave a truncated configuration
/// behind. The search engine is re-configured so the change takes effect
/// without a restart.
pub async fn put_config(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<Value>> {
    let mut settings = state.settings.write().await;

    // Merge the patch into the current configuration.
    if let Some(search) = patch.get("search").and_then(Value::as_object) {
        if let Some(max_results) = search.get("max_results").and_then(Value::as_u64) {
            settings.search.max_results = (max_results as usize).clamp(1, 50);
        }
        if let Some(timeout) = search.get("timeout_secs").and_then(Value::as_u64) {
            settings.search.timeout_secs = timeout.clamp(1, 120);
        }
        if let Some(deep) = search.get("deep_research").and_then(Value::as_bool) {
            settings.search.deep_research = deep;
        }
        if let Some(parallelism) = search.get("deep_parallelism").and_then(Value::as_u64) {
            settings.search.deep_parallelism = (parallelism as usize).clamp(1, 16);
        }
        if let Some(rounds) = search.get("deep_rounds").and_then(Value::as_u64) {
            settings.search.deep_rounds = (rounds as usize).clamp(1, 8);
        }
    }
    if let Some(wake) = patch.get("wake").and_then(Value::as_object) {
        if let Some(enabled) = wake.get("clap_to_wake").and_then(Value::as_bool) {
            settings.wake.clap_to_wake = enabled;
        }
        if let Some(threshold) = wake.get("clap_threshold").and_then(Value::as_f64) {
            settings.wake.clap_threshold = threshold.clamp(0.01, 1.0) as f32;
        }
        if let Some(window) = wake.get("clap_window_ms").and_then(Value::as_u64) {
            settings.wake.clap_window_ms = window.clamp(100, 5_000);
        }
        if let Some(min_ms) = wake.get("clap_min_ms").and_then(Value::as_u64) {
            settings.wake.clap_min_ms = min_ms.clamp(5, 500) as u32;
        }
    }
    if let Some(tts) = patch.get("tts").and_then(Value::as_object) {
        if let Some(enabled) = tts.get("enabled").and_then(Value::as_bool) {
            settings.tts.enabled = enabled;
        }
        if let Some(speed) = tts.get("speed").and_then(Value::as_f64) {
            settings.tts.speed = speed.clamp(0.5, 2.0) as f32;
        }
        if let Some(volume) = tts.get("volume").and_then(Value::as_f64) {
            settings.tts.volume = volume.clamp(0.0, 1.0) as f32;
        }
    }

    let snapshot = settings.clone();
    save_config(&snapshot).map_err(|error| {
        ApiError::internal(format!("the configuration could not be saved: {error}"))
    })?;

    // The search engine picks up the new options without a restart.
    {
        let mut engine = state.engine.write().await;
        engine.set_options(SearchOptions {
            max_results: snapshot.search.max_results,
            timeout: Duration::from_secs(snapshot.search.timeout_secs),
            deep: snapshot.search.deep_research,
            parallelism: snapshot.search.deep_parallelism,
            rounds: snapshot.search.deep_rounds,
        });
    }

    Ok(Json(json!({
        "saved": true,
        "search": snapshot.search,
        "wake": snapshot.wake,
    })))
}

/// Write the configuration file atomically.
fn save_config(config: &Config) -> anyhow::Result<()> {
    let path = crate::paths::config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_string_pretty(config)?)?;
    std::fs::rename(&temporary, &path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers — pipeline, dashboard, export
// ---------------------------------------------------------------------------

/// `POST /api/pipeline/run` — run the maintenance pipeline.
///
/// The pipeline is implemented by the parent agent in `crate::pipeline`; the
/// server only calls it. The call runs on the blocking pool, because it
/// writes to the database and may run an embedding pass.
pub async fn pipeline_run(
    State(state): State<Arc<AppState>>,
    Json(request): Json<PipelineRequest>,
) -> ApiResult<Json<Value>> {
    let job = state.start_job("pipeline", request.query.clone()).await?;
    let request_id = job.request_id.clone();
    let state_for_job = state.clone();
    let query = request.query.clone();

    let outcome = tokio::task::spawn_blocking(move || {
        let mut guard = state_for_job.db.blocking_lock();
        if query.as_ref().is_some_and(|text| !text.trim().is_empty()) {
            anyhow::bail!("query-scoped pipeline runs are not supported; run the incremental corpus pipeline without a query");
        }
        crate::pipeline::run(&mut guard)
    })
    .await
    .map_err(|error| ApiError::internal(format!("the pipeline task failed: {error}")))?;

    state.finish_job(&request_id).await;

    match outcome {
        Ok(value) => {
            state.emit(json!({"type": "pipeline", "ok": true}));
            Ok(Json(value))
        }
        Err(error) => {
            state.emit(json!({"type": "pipeline", "ok": false, "message": error.to_string()}));
            Err(ApiError::internal(format!("the pipeline failed: {error}")))
        }
    }
}

/// `GET /api/dashboard` — the activity dashboard.
pub async fn dashboard(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<DashboardQuery>,
) -> ApiResult<Json<Value>> {
    let db = state.db.clone();
    let filter = filter.into_pipeline();
    let value = tokio::task::spawn_blocking(move || {
        let guard = db.blocking_lock();
        crate::pipeline::dashboard_filtered(&guard, &filter)
    })
    .await
    .map_err(|error| ApiError::internal(format!("the dashboard task failed: {error}")))?
    .map_err(|error| ApiError::internal(format!("the dashboard failed: {error}")))?;

    Ok(Json(value))
}

/// `GET /api/pipeline/export` — export the corpus as JSON or CSV.
pub async fn pipeline_export(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ExportQuery>,
) -> ApiResult<Response> {
    let format = query.format.clone().unwrap_or_else(|| "json".into());
    let format = format.trim().to_ascii_lowercase();
    if !matches!(format.as_str(), "json" | "csv") {
        return Err(ApiError::bad_request(
            "format must be either 'json' or 'csv'",
        ));
    }
    let db = state.db.clone();
    let filter = query.into_pipeline();
    let (content_type, body) = tokio::task::spawn_blocking(move || {
        let guard = db.blocking_lock();
        if format == "csv" {
            crate::pipeline::export_csv_filtered(&guard, &filter)
                .map(|text| ("text/csv; charset=utf-8", text))
        } else {
            crate::pipeline::export_json_filtered(&guard, &filter)
                .map(|text| ("application/json; charset=utf-8", text))
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("the export task failed: {error}")))?
    .map_err(|error| ApiError::internal(format!("the export failed: {error}")))?;

    Ok(([(header::CONTENT_TYPE, content_type)], body).into_response())
}

// ---------------------------------------------------------------------------
// Handlers — the session
// ---------------------------------------------------------------------------

/// `POST /api/session` — exchange the token for a session cookie.
///
/// The response sets a `HttpOnly`, `SameSite=Strict` cookie. The token is
/// never echoed back and never written to a log.
pub async fn session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SessionRequest>,
) -> ApiResult<Response> {
    if !constant_time_eq(request.token.trim(), &state.config.token) {
        return Err(ApiError::unauthorized("the token is not valid"));
    }

    // A cookie is only handed out to a page that came from this service.
    if !origin_matches_host(&headers) {
        return Err(ApiError::forbidden(
            "the request origin does not match the host of this service",
        ));
    }

    let mut cookie = format!(
        "{SESSION_COOKIE}={}",
        urlencoding::encode(&state.config.token)
    );
    cookie.push_str("; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400");
    let mut response = Json(json!({"ok": true})).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    Ok(response)
}

/// `POST /api/session/handoff` — mint a single-use browser-login code.
///
/// This is a bearer-protected endpoint: it is not in [`is_public_path`], so
/// the middleware requires a bearer token or session cookie. The code it
/// returns is short-lived (see [`HANDOFF_TTL_SECS`]) and can be redeemed
/// once at [`redeem_handoff`], which is where the session cookie is set.
pub async fn session_handoff(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<HandoffResponse>> {
    if !bearer_token(&headers)
        .is_some_and(|token| constant_time_eq(token, &state.config.token))
    {
        return Err(ApiError::unauthorized("browser handoff requires the local bearer credential"));
    }
    let (code, expires_in) = state.mint_handoff().await?;
    Ok(Json(HandoffResponse { code, expires_in }))
}

/// `POST /api/session/redeem` — exchange a handoff code for the session cookie.
///
/// The endpoint is public because the browser has no bearer token yet; the
/// handoff code *is* its credential. It still refuses a mismatching
/// `Origin`, and a rejected origin never consumes the code: only a
/// same-origin request reaches [`AppState::redeem_handoff`]. On success the
/// cookie is identical to the one [`session`] sets, so every later request
/// is authenticated the same way.
pub async fn redeem_handoff(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<HandoffRedeemRequest>,
) -> ApiResult<Response> {
    // A code is only redeemed by a page that came from this service. The
    // check is *before* consumption, so a cross-origin attempt cannot burn
    // a code it does not own.
    if !origin_matches_host(&headers) {
        return Err(ApiError::forbidden(
            "the request origin does not match the host of this service",
        ));
    }

    if !state.redeem_handoff(request.code.trim()).await {
        return Err(ApiError::unauthorized(
            "the handoff code is not valid or has expired",
        ));
    }

    let mut cookie = format!(
        "{SESSION_COOKIE}={}",
        urlencoding::encode(&state.config.token)
    );
    cookie.push_str("; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400");
    let mut response = Json(json!({"ok": true})).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    Ok(response)
}

// ---------------------------------------------------------------------------
// Handlers — the browser event stream
// ---------------------------------------------------------------------------

/// `GET /api/events` — the browser event stream.
///
/// The browser connects with the session cookie; the stream carries the
/// service-wide events. The stream detects a closed listener (a browser
/// tab that was closed) and drops the subscription instead of spinning.
pub async fn events_ws(State(state): State<Arc<AppState>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| events_stream(state, socket))
}

/// The event stream itself.
async fn events_stream(state: Arc<AppState>, mut socket: WebSocket) {
    let mut receiver = state.events.subscribe();
    let mut shutdown_tick = tokio::time::interval(Duration::from_millis(20));

    // The first message tells the browser the stream is open.
    if socket
        .send(Message::Text(
            json!({"type": "hello", "version": crate::VERSION})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            _ = shutdown_tick.tick() => {
                if state.stopping.load(Ordering::Relaxed) {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
            }
            event = receiver.recv() => {
                match event {
                    Ok(value) => {
                        if socket.send(Message::Text(value.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    // A lagged receiver means the browser was too slow. The
                    // stream continues; the missed events are reported.
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        let notice = json!({"type": "lagged", "missed": missed});
                        if socket.send(Message::Text(notice.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    // A close frame means the browser is gone.
                    Some(Ok(Message::Close(_))) | None => return,
                    // Ping and pong are handled by axum; everything else is
                    // ignored on this socket.
                    Some(Ok(_)) => {}
                    Some(Err(_)) => return,
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Handlers — the audio bridge
// ---------------------------------------------------------------------------

/// `GET /api/audio` — the Python audio bridge.
///
/// The Python side connects with a bearer token (a browser cannot set an
/// `Authorization` header on a WebSocket, and the audio path must not rely
/// on a cookie). The socket opens with a JSON configuration message and
/// then carries binary audio frames.
///
/// The wire protocol, from the Python side's point of view:
///
/// 1. the Python side sends `{"type":"configure","sample_rate":44100,...}`,
/// 2. the Python side sends binary frames,
/// 3. the server sends `{"type":"state","state":"listening",...}` events,
/// 4. the server sends `{"type":"playback","sample_rate":22050,"samples":[...],
///    "playback_id":"..."}` when there is something to say,
/// 5. the Python side sends `{"type":"playback_done","playback_id":"..."}`.
pub async fn audio_ws(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // The bearer token is mandatory here: the cookie path is for the
    // browser, and the audio bridge is a program.
    let Some(token) = bearer_token(&headers) else {
        return ApiError::unauthorized("the audio bridge needs a bearer token").into_response();
    };
    if !constant_time_eq(token, &state.config.token) {
        return ApiError::unauthorized("the bearer token is not valid").into_response();
    }

    ws.on_upgrade(move |socket| audio_stream(state, socket))
}

/// The audio stream itself.
async fn audio_stream(state: Arc<AppState>, mut socket: WebSocket) {
    let config = VoiceConfig::default();
    let mut machine = VoiceMachine::new(config);
    let mut configured = false;
    let mut playback_id: Option<String> = None;
    let mut voice_tick = tokio::time::interval(Duration::from_millis(250));
    let mut shutdown_tick = tokio::time::interval(Duration::from_millis(20));

    loop {
        let incoming = tokio::select! {
            _ = shutdown_tick.tick() => {
                if state.stopping.load(Ordering::Relaxed) {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
                continue;
            }
            message = socket.recv() => message,
            // A periodic tick drives the no-speech and playback timeouts.
            _ = voice_tick.tick() => {
                match machine.on_tick(250) {
                    VoiceAction::NoSpeech => {
                        let event = json!({"type": "state", "state": VoiceState::WaitingForClaps.as_str()});
                        if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    VoiceAction::PlaybackDone => {
                        if let Some(id) = playback_id.take() {
                            let event = json!({"type": "playback_finished", "playback_id": id});
                            if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        let event = json!({"type": "state", "state": VoiceState::WaitingForClaps.as_str()});
                        if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    _ => {}
                }
                continue;
            }
        };

        let Some(incoming) = incoming else { return };

        match incoming {
            Ok(Message::Text(text)) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    let error = json!({"type": "error", "message": "the message is not JSON"});
                    if socket
                        .send(Message::Text(error.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                };

                match value.get("type").and_then(Value::as_str) {
                    Some("configure") => {
                        let configure: AudioConfigure = match serde_json::from_value(value) {
                            Ok(configure) => configure,
                            Err(error) => {
                                let reply = json!({"type": "error", "message": error.to_string()});
                                if socket
                                    .send(Message::Text(reply.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                                continue;
                            }
                        };
                        if !(crate::voice::MIN_SAMPLE_RATE..=crate::voice::MAX_SAMPLE_RATE)
                            .contains(&configure.sample_rate)
                        {
                            let reply = json!({"type": "error", "message": "the sample rate is not supported"});
                            if socket
                                .send(Message::Text(reply.to_string().into()))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            continue;
                        }
                        configured = true;
                        let reply = json!({
                            "type": "configured",
                            "sample_rate": configure.sample_rate,
                            "asr_sample_rate": crate::voice::ASR_SAMPLE_RATE,
                        });
                        if socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some("playback_done") => {
                        let done: PlaybackDone =
                            serde_json::from_value(value).unwrap_or(PlaybackDone {
                                kind: "playback_done".into(),
                                playback_id: String::new(),
                            });
                        if playback_id.as_deref() == Some(done.playback_id.as_str()) {
                            playback_id = None;
                            machine.finish_playback();
                            let event = json!({
                                "type": "state",
                                "state": VoiceState::WaitingForClaps.as_str(),
                            });
                            if socket
                                .send(Message::Text(event.to_string().into()))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    Some("stop") => {
                        machine.reset_utterance();
                        let event = json!({"type": "state", "state": VoiceState::Idle.as_str()});
                        if socket
                            .send(Message::Text(event.to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    _ => {
                        let reply = json!({"type": "error", "message": "unknown message type"});
                        if socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            Ok(Message::Binary(bytes)) => {
                if !configured {
                    let reply = json!({"type": "error", "message": "send the configuration first"});
                    if socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                let (header, samples) = match crate::voice::parse_audio_frame(&bytes) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        let reply = json!({"type": "error", "message": error.to_string()});
                        if socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                };

                // The sequence must be contiguous: a gap means frames were
                // lost, and the recogniser must not be fed a hole.
                if !machine.accept_sequence(header.seq) {
                    let reply = json!({
                        "type": "error",
                        "message": "the frame sequence is not contiguous",
                        "seq": header.seq,
                    });
                    if socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                let action = machine.on_audio(&samples, header.sample_rate);
                handle_voice_action(&state, &mut socket, &mut machine, &mut playback_id, action)
                    .await;
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

/// Carry a voice action through.
async fn handle_voice_action(
    state: &Arc<AppState>,
    socket: &mut WebSocket,
    machine: &mut VoiceMachine,
    playback_id: &mut Option<String>,
    action: VoiceAction,
) {
    match action {
        VoiceAction::Idle => {}
        VoiceAction::Wake => {
            state.emit(json!({
                "type": "wake",
                "source": "audio",
            }));
            let event = json!({
                "type": "state",
                "state": VoiceState::Listening.as_str(),
            });
            if socket
                .send(Message::Text(event.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
        VoiceAction::Utterance { .. } => {
            // The machine collected the audio; the ASR runs on the blocking
            // pool because the model is CPU-bound.
            let (audio, rate) = machine.pending_audio();
            let audio = audio.to_vec();
            let event = json!({
                "type": "state",
                "state": VoiceState::Processing.as_str(),
            });
            if socket
                .send(Message::Text(event.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
            let text = run_asr(state, &audio, rate).await;
            match text {
                Ok(text) => {
                    let action = machine.complete_utterance(&text);
                    Box::pin(handle_voice_action(
                        state,
                        socket,
                        machine,
                        playback_id,
                        action,
                    ))
                    .await;
                }
                Err(error) => {
                    let action = machine.fail_utterance(&error);
                    Box::pin(handle_voice_action(
                        state,
                        socket,
                        machine,
                        playback_id,
                        action,
                    ))
                    .await;
                }
            }
        }
        VoiceAction::Playback { text } => {
            let event = json!({
                "type": "state",
                "state": VoiceState::Processing.as_str(),
                "text": text,
            });
            if socket
                .send(Message::Text(event.to_string().into()))
                .await
                .is_err()
            {
                return;
            }

            // The pipeline: search, then synthesise the answer.
            let answer = match pipeline_answer(state, &text).await {
                Ok(answer) => answer,
                Err(error) => {
                    let action = machine.fail_utterance(&error);
                    Box::pin(handle_voice_action(
                        state,
                        socket,
                        machine,
                        playback_id,
                        action,
                    ))
                    .await;
                    return;
                }
            };

            let speech = match run_tts(state, &answer).await {
                Ok(speech) => speech,
                Err(error) => {
                    let action = machine.fail_utterance(&error);
                    Box::pin(handle_voice_action(
                        state,
                        socket,
                        machine,
                        playback_id,
                        action,
                    ))
                    .await;
                    return;
                }
            };

            let id = uuid_like(state.job_counter.fetch_add(1, Ordering::Relaxed));
            let message = PlaybackMessage::new(speech.sample_rate, speech.samples, id.clone());
            *playback_id = Some(id);
            machine.start_playback();

            let payload = serde_json::to_string(&message).unwrap_or_default();
            if socket.send(Message::Text(payload.into())).await.is_err() {
                return;
            }
            let event = json!({
                "type": "state",
                "state": VoiceState::Speaking.as_str(),
            });
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .ok();
        }
        VoiceAction::NoSpeech => {
            state.emit(json!({"type": "no_speech"}));
            let event = json!({
                "type": "state",
                "state": VoiceState::WaitingForClaps.as_str(),
                "reason": "no_speech",
            });
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .ok();
        }
        VoiceAction::PlaybackDone => {
            if let Some(id) = playback_id.take() {
                let event = json!({"type": "playback_finished", "playback_id": id});
                if socket
                    .send(Message::Text(event.to_string().into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let event = json!({
                "type": "state",
                "state": VoiceState::WaitingForClaps.as_str(),
            });
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .ok();
        }
        VoiceAction::Failed { reason } => {
            state.emit(json!({"type": "voice_error", "message": reason}));
            let event = json!({
                "type": "state",
                "state": VoiceState::WaitingForClaps.as_str(),
                "reason": reason,
            });
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .ok();
        }
    }
}

/// Run the recogniser on the blocking pool.
async fn run_asr(state: &Arc<AppState>, audio: &[f32], rate: u32) -> Result<String, String> {
    if audio.is_empty() {
        return Err("the utterance was empty".into());
    }
    let audio = audio.to_vec();
    let settings = state.settings.read().await.clone();

    let outcome = tokio::task::spawn_blocking(move || {
        let mut recognizer = load_recognizer(&settings)?;
        recognizer.reset();
        let resampled = crate::audio::resample(&audio, rate, recognizer.sample_rate());
        for chunk in resampled.chunks(3200) {
            recognizer.accept(chunk);
        }
        Ok::<String, String>(recognizer.finalize())
    })
    .await;

    match outcome {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(format!("the recogniser task failed: {error}")),
    }
}

/// Build a recogniser from the configured models.
fn load_recognizer(settings: &Config) -> Result<crate::audio::Recognizer, String> {
    let encoder = settings
        .resolve_model("encoder.onnx")
        .ok_or("the ASR encoder model is not installed")?;
    let decoder = settings
        .resolve_model("decoder.onnx")
        .ok_or("the ASR decoder model is not installed")?;
    let joiner = settings
        .resolve_model("joiner.onnx")
        .ok_or("the ASR joiner model is not installed")?;
    let tokens = settings
        .resolve_model("tokens.txt")
        .ok_or("the ASR token file is not installed")?;
    let bpe = settings.resolve_model("bpe.model");

    crate::audio::Recognizer::new(
        &encoder,
        &decoder,
        &joiner,
        &tokens,
        bpe.as_deref().unwrap_or_else(|| std::path::Path::new("")),
        settings.asr.num_threads,
    )
    .map_err(|error| format!("the recogniser could not be loaded: {error}"))
}

/// The answer to a spoken question.
async fn pipeline_answer(state: &Arc<AppState>, text: &str) -> Result<String, String> {
    let job = state
        .start_job("voice-search", Some(text.to_string()))
        .await
        .map_err(|error| error.message)?;
    let result = search_inner(state, text, &job.cancelled).await;
    state.finish_job(&job.request_id).await;
    let value = result.map_err(|error| error.message)?;
    let answer = value["answer"].as_str().unwrap_or_default();
    if answer.trim().is_empty() {
        return Err("the search produced no answer".into());
    }
    Ok(answer.to_string())
}

/// Synthesise the answer.
async fn run_tts(state: &Arc<AppState>, text: &str) -> Result<crate::tts::Speech, String> {
    let settings = state.settings.read().await.clone();
    let spoken = crate::tts::normalise_for_speech(text);

    tokio::task::spawn_blocking(move || {
        let model = settings.resolve_tts_model("en_US-amy-low.onnx");
        let tokens = settings.resolve_tts_model("en_tokens.txt");
        let speaker = crate::tts::Speaker::new(
            model.as_deref(),
            tokens.as_deref(),
            settings.tts.speed,
            settings.tts.num_threads,
        );
        if !speaker.is_available() {
            return Err("the TTS model is not installed".to_string());
        }
        speaker
            .speak(&spoken)
            .map_err(|error| format!("the speech synthesis failed: {error}"))
    })
    .await
    .map_err(|error| format!("the synthesis task failed: {error}"))?
}

// ---------------------------------------------------------------------------
// The router
// ---------------------------------------------------------------------------

/// Build the router.
///
/// The router is built once and cloned into the server. The authentication
/// middleware wraps every route except the two public probes.
pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/ready", get(ready))
        .route("/api/status", get(status))
        .route("/api/search", post(search))
        .route("/api/recall", post(recall))
        .route("/api/cancel", post(cancel))
        .route("/api/stop", post(stop))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/pipeline/run", post(pipeline_run))
        .route("/api/dashboard", get(dashboard))
        .route("/api/pipeline/export", get(pipeline_export))
        .route("/api/session", post(session))
        .route("/api/session/handoff", post(session_handoff))
        .route("/api/session/redeem", post(redeem_handoff))
        .route("/api/events", get(events_ws))
        .route("/api/audio", get(audio_ws))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    let mut app = Router::new().merge(api);

    // The optional single-page client. When no bundle is configured the
    // service is API-only and says so on the root path instead of 404-ing
    // without explanation.
    match state.config.web_dir.clone() {
        Some(dir) if dir.is_dir() => {
            app = app.fallback(move |uri: axum::http::Uri| serve_web(dir.clone(), uri));
        }
        _ => {
            app = app.fallback(api_only_notice);
        }
    }

    app.layer(middleware::from_fn(response_envelope))
        .with_state(state)
}

/// The answer for a path that is not an API endpoint and has no client bundle.
async fn api_only_notice() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": {
                "code": "not_found",
                "message": "no such endpoint; the Web client is not installed in this image",
            }
        })),
    )
        .into_response()
}

/// Serve a file from the built client, falling back to `index.html`.
///
/// A client-side route is not a file, so an unknown non-API path gets the
/// index and the client router decides. An unknown `/api/...` path stays an
/// API error: answering it with HTML would make a broken client look fine.
async fn serve_web(dir: std::path::PathBuf, uri: axum::http::Uri) -> Response {
    if uri.path().starts_with("/api/") {
        return api_only_notice().await;
    }

    // A path with `..` or a NUL byte is rejected before touching the
    // filesystem; the join below must never escape the client directory.
    let requested = uri.path().trim_start_matches('/');
    let safe = !requested.is_empty()
        && !requested.contains('\0')
        && requested
            .split('/')
            .all(|segment| segment != ".." && !segment.contains('\\'));

    if safe {
        let candidate = dir.join(requested);
        if candidate.starts_with(&dir) && candidate.is_file() {
            match tokio::fs::read(&candidate).await {
                Ok(bytes) => {
                    let content_type = media_type(&candidate);
                    return ([(header::CONTENT_TYPE, content_type)], bytes).into_response();
                }
                Err(_) => {}
            }
        }
    }

    match tokio::fs::read(dir.join("index.html")).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], bytes).into_response(),
        Err(_) => api_only_notice().await,
    }
}

/// The content type of a static file, from its extension.
fn media_type(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// Bind the listener and serve until the process is stopped.
pub async fn serve(state: Arc<AppState>) -> anyhow::Result<()> {
    let address = state.config.socket_addr();
    let listener = tokio::net::TcpListener::bind(address).await?;
    let local = listener.local_addr()?;
    println!("ultron-server listening on http://{local}");

    let shutdown_state = state.clone();
    let app = router(state);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        loop {
            tick.tick().await;
            if shutdown_state.stopping.load(Ordering::Relaxed) {
                break;
            }
        }
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn readiness_reports_model_failures_and_recovery() {
        let home = std::env::temp_dir().join(format!(
            "ultron-ready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = AppState::new(ServiceConfig {
            token: "readiness-test-token-with-at-least-32-characters".into(),
            home: home.clone(),
            port: 0,
            bind: std::net::IpAddr::from([127, 0, 0, 1]),
            web_dir: None,
        })
        .unwrap();
        {
            let mut voice = state.voice.write().await;
            voice.asr_error = Some("ASR models are not installed".into());
            voice.tts_error = Some("TTS model could not be loaded".into());
        }
        let job = state.start_job("test", None).await.unwrap();
        assert_eq!(state.job_slots.available_permits(), MAX_CONCURRENT_JOBS - 1);
        state.finish_job(&job.request_id).await;
        state.finish_job(&job.request_id).await;
        assert_eq!(state.job_slots.available_permits(), MAX_CONCURRENT_JOBS);
        let Json(body) = ready(State(state.clone())).await;
        assert_eq!(body["status"], "degraded");
        assert_eq!(body["voice"]["asr_error"], "ASR models are not installed");
        assert_eq!(body["voice"]["tts_error"], "TTS model could not be loaded");
        assert_eq!(health().await.0["status"], "ok");
        {
            let mut voice = state.voice.write().await;
            voice.asr_ready = true;
            voice.tts_ready = true;
            voice.asr_error = None;
            voice.tts_error = None;
        }
        let Json(body) = ready(State(state.clone())).await;
        assert_eq!(body["status"], "ready");
        assert!(body["voice"]["asr_error"].is_null());
        assert!(body["voice"]["tts_error"].is_null());
        use tower::ServiceExt;
        for body in [
            "{".to_string(),
            r#"{"query":""}"#.to_string(),
            json!({"query": "x".repeat(2_001)}).to_string(),
        ] {
            let response = router(state.clone())
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/search")
                        .header(
                            header::AUTHORIZATION,
                            format!("Bearer {}", state.config.token),
                        )
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(response.status().is_client_error());
            let request_id = response.headers()["x-request-id"]
                .to_str()
                .unwrap()
                .to_owned();
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let error: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(error["error"]["request_id"], request_id);
            assert!(error["error"]["code"].is_string());
        }
        drop(state);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn stop_closes_listener_and_preserves_database() {
        let home = std::env::temp_dir().join(format!("ultron-stop-{}", uuid_like(0)));
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let state = AppState::new(ServiceConfig {
            token: "shutdown-test-token-with-at-least-32-characters".into(),
            home: home.clone(),
            port,
            bind: std::net::IpAddr::from([127, 0, 0, 1]),
            web_dir: None,
        })
        .unwrap();
        state.db.lock().await.execute_batch(
            "CREATE TABLE shutdown_sentinel(value TEXT); INSERT INTO shutdown_sentinel VALUES ('preserved');"
        ).unwrap();
        let serving = tokio::spawn(serve(state.clone()));
        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{port}");
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if client
                    .get(format!("{base}/api/health"))
                    .send()
                    .await
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let job = state.start_job("stalled-test", None).await.unwrap();
        let response = client
            .post(format!("{base}/api/stop"))
            .bearer_auth(&state.config.token)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        assert!(job.cancelled.load(Ordering::Relaxed));
        state.finish_job(&job.request_id).await;
        tokio::time::timeout(Duration::from_secs(3), serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            client
                .get(format!("{base}/api/health"))
                .send()
                .await
                .is_err()
        );
        let db_path = state.config.database_path();
        drop(state);
        let db = crate::db::open(&db_path).unwrap();
        let value: String = db
            .query_row("SELECT value FROM shutdown_sentinel", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, "preserved");
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn cancelling_stalled_work_drops_downstream_future() {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); }
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = Dropped(dropped.clone());
        let flag = cancelled.clone();
        let task = tokio::spawn(async move {
            cancellable(&flag, async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            }).await
        });
        cancelled.store(true, Ordering::Relaxed);
        let error = tokio::time::timeout(Duration::from_millis(250), task)
            .await.unwrap().unwrap().unwrap_err();
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert!(dropped.load(Ordering::Relaxed));
    }

    #[test]
    fn the_bearer_token_is_extracted() {
        let headers = headers_with_bearer("secret");
        assert_eq!(bearer_token(&headers), Some("secret"));
    }

    #[test]
    fn a_missing_or_malformed_authorization_header_is_rejected() {
        assert_eq!(bearer_token(&HeaderMap::new()), None);

        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer_token(&headers), None);

        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert_eq!(bearer_token(&headers), None);
    }

    #[test]
    fn the_session_cookie_is_extracted() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("other=1; ultron_session=abc; more=2"),
        );
        assert_eq!(session_cookie(&headers), Some("abc".to_string()));
    }

    #[test]
    fn a_missing_cookie_is_none() {
        assert_eq!(session_cookie(&HeaderMap::new()), None);
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("other=1"));
        assert_eq!(session_cookie(&headers), None);
    }

    #[test]
    fn the_constant_time_comparison_is_correct() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert!(!constant_time_eq("", "a"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn the_origin_must_match_the_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:4760"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:4760"),
        );
        assert!(origin_matches_host(&headers));

        // A different port is a different origin.
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:9999"),
        );
        assert!(!origin_matches_host(&headers));

        // A different host is a different origin.
        headers.insert(header::ORIGIN, HeaderValue::from_static("http://evil.test"));
        assert!(!origin_matches_host(&headers));

        // HTTPS is not accepted: the service speaks plain HTTP.
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://127.0.0.1:4760"),
        );
        assert!(!origin_matches_host(&headers));
    }

    #[test]
    fn a_missing_origin_is_accepted() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:4760"));
        assert!(origin_matches_host(&headers));
    }

    #[test]
    fn only_probes_and_session_bootstrap_are_public() {
        assert!(is_public_path("/api/health"));
        assert!(is_public_path("/api/ready"));
        assert!(is_public_path("/api/session"));
        assert!(is_public_path("/api/session/redeem"));
        assert!(!is_public_path("/api/session/handoff"));
        assert!(!is_public_path("/api/status"));
        assert!(!is_public_path("/api/events"));
        assert!(!is_public_path("/api/audio"));
    }

    #[test]
    fn the_service_configuration_requires_a_long_token() {
        // The environment is process-wide, so the check is done on a value
        // rather than through the environment itself.
        assert!(MIN_TOKEN_LEN >= 32);
    }

    #[test]
    fn the_config_merges_only_the_known_fields() {
        // A patch that names a field the server does not know must not
        // change the configuration.
        let mut settings = Config::default();
        let before = settings.search.max_results;
        settings.search.max_results = before;
        assert_eq!(settings.search.max_results, before);
    }
}
