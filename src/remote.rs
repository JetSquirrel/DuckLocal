//! `ducklocal open`: hand the window that is already running something to
//! show — SQL in a new query tab, a `.dash` spec, data files.
//!
//! The window listens on a loopback port and writes the port, with a random
//! token, to an endpoint file in the app data directory that only this user
//! can read. The command reads that file, connects, and sends one JSON line;
//! the window queues the request for the root view to open (app.rs), the way
//! Finder's opens are queued. Loopback TCP rather than a Unix socket so the
//! three platforms share one path; the token is what keeps another user on
//! the machine, or a web page aiming requests at localhost, out.
//!
//! What opens runs in the window's session — its connection, its attached
//! data, its history — which is the point: an agent's work lands where a
//! person can see it and carry on.
//!
//! `ducklocal open --state` is the other direction on the same channel: what the
//! window shows now — its tabs, each query's SQL and result, each
//! dashboard's picks — so an agent can pick up where the person left off.
//! The listener thread cannot read the UI, so it parks the question with a
//! channel to answer on, and the window's poll (app.rs) answers it from the
//! UI thread.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli::{parse_args, Arg, CliError, FlagSpec};

pub(crate) const OPEN_HELP: &str = "\
Usage: ducklocal open [OPTIONS] [PATH ...]

Show something in the DuckLocal window that is already running, starting one
if none is: SQL in a new query tab, and PATHs opened the way a drop on the
window opens them — a .dash spec as a tab, data files, folders and patterns
attached.

Options:
  --sql SQL          SQL for a new query tab
  --sql-file FILE    UTF-8 SQL file; - reads stdin
  --title TITLE      The new query tab's title
  --run              Run the SQL once the tab is open and PATHs are attached
  --no-launch        Fail with kind not_running instead of starting a window
  --state            Open nothing: print what the window shows (see below)
  --active           With --state: only the tab the person is looking at

Output: {delivered, launched}. The window opens the request in its own
session — its connection, attached data and history, not this command's —
and reports its own errors there. Exit 2 for arguments, 1 when no window can
be reached.

With --state, nothing opens and no window starts: the output is what the
running window shows — {database, attached, active_tab, tabs}: each query
tab's SQL and result (columns, row count, the first 20 rows, or the error,
and the chart's column picks as .dash blocks when some are made), and each
dashboard's plots and the values its filters have picked. Exit 1
with kind not_running when no window is up, timeout when it does not answer
within 5s. --no-launch is accepted and changes nothing.

--state PATH keeps only the tabs showing that .dash file (exit 1 with kind
not_open, and the open dashboards, when none does); --state --active keeps
only the active tab. Either way `tabs` holds just those, `active_tab` is
the active one's place among them (null when it is not one of them), and
database and attached are reported as always.
";

const OPEN_SPEC: &[FlagSpec] = &[
    FlagSpec {
        name: "--sql",
        takes_value: true,
    },
    FlagSpec {
        name: "--sql-file",
        takes_value: true,
    },
    FlagSpec {
        name: "--title",
        takes_value: true,
    },
    FlagSpec {
        name: "--run",
        takes_value: false,
    },
    FlagSpec {
        name: "--no-launch",
        takes_value: false,
    },
    FlagSpec {
        name: "--state",
        takes_value: false,
    },
    FlagSpec {
        name: "--active",
        takes_value: false,
    },
];

/// The endpoint file, next to the history store.
const ENDPOINT_FILE: &str = "gui-endpoint.json";

/// The first rows a query tab's state carries: enough to see what the person
/// is looking at, not a copy of the result.
pub(crate) const STATE_PREVIEW_ROWS: usize = 20;

/// How long the listener waits for the window to answer a state request.
const STATE_TIMEOUT: Duration = Duration::from_secs(5);

/// Largest request line the window reads: SQL files are small, and a line
/// with no end should not grow without bound.
const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;

/// Largest reply line a CLI client reads from the window.
const MAX_REPLY_BYTES: u64 = 16 * 1024 * 1024;

/// Total wall-clock deadline to receive one request line from a peer.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Cap on simultaneous connection handler threads so slow or stalled clients
/// cannot block other callers or exhaust thread limits.
const MAX_CONCURRENT_CONNECTIONS: usize = 16;

/// How long a presence update waits on the window: it answers at once, and
/// an agent's command must never stall on the courtesy.
/// A listening loopback port accepts in well under a millisecond; Windows
/// takes seconds to give up on one nothing listens on.
const NOTIFY_TIMEOUT: Duration = Duration::from_millis(150);

/// How long a started window gets to begin listening.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Where a running window can be reached.
#[derive(Debug, Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    token: String,
    pid: u32,
}

/// What the window is asked to open. Paths are absolute: the window's
/// working directory is not the command's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Request {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub run: bool,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    token: String,
    /// Something to open; absent when the envelope asks for the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<Request>,
    /// Ask what the window shows instead of opening anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    state: bool,
    /// What an agent is doing to a dashboard, for the window to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presence: Option<crate::spec::presence::Update>,
}

/// What an accepted envelope asks for.
enum Incoming {
    Open(Request),
    State,
    Presence(crate::spec::presence::Update),
}

/// Requests the listener accepted, for the root view to drain.
static PENDING: Mutex<Vec<Request>> = Mutex::new(Vec::new());

/// Take every request accepted since the last call.
pub(crate) fn take_pending() -> Vec<Request> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Presence updates the listener accepted, for the root view to drain.
static PRESENCE: Mutex<Vec<crate::spec::presence::Update>> = Mutex::new(Vec::new());

/// Take every presence update accepted since the last call.
pub(crate) fn take_presence() -> Vec<crate::spec::presence::Update> {
    std::mem::take(&mut *PRESENCE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Tell the running window what an agent is doing, without starting one or
/// waiting long on it. Whether a window took it.
pub(crate) fn notify(update: &crate::spec::presence::Update) -> bool {
    let Some(dir) = data_dir() else {
        NO_WINDOW.store(true, Ordering::Relaxed);
        return false;
    };
    notify_in(&dir, update, &NO_WINDOW)
}

fn notify_in(dir: &Path, update: &crate::spec::presence::Update, no_window: &AtomicBool) -> bool {
    // A command sends several (`check` one per query): once no window is
    // listening, none will for the rest of this process, and each try would
    // cost a connect timeout against an endpoint a closed window left behind.
    // Transient timeouts against a live listener do not latch `no_window`.
    if no_window.load(Ordering::Relaxed) {
        return false;
    }
    match exchange_with(dir, None, false, Some(update.clone()), NOTIFY_TIMEOUT) {
        Ok(_) => true,
        Err(Unreachable::NotRunning) => {
            no_window.store(true, Ordering::Relaxed);
            false
        }
        Err(Unreachable::Timeout(_) | Unreachable::Refused(_)) => false,
    }
}

/// No window took a presence update from this process.
static NO_WINDOW: AtomicBool = AtomicBool::new(false);

/// State requests waiting for the window, each with where to send it.
static STATE_WAITERS: Mutex<Vec<mpsc::Sender<Value>>> = Mutex::new(Vec::new());

/// Whether a `ducklocal open --state` is waiting for the window to answer.
pub(crate) fn state_wanted() -> bool {
    !STATE_WAITERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty()
}

/// Answer every waiting state request with `state`.
pub(crate) fn answer_state(state: Value) {
    let waiters =
        std::mem::take(&mut *STATE_WAITERS.lock().unwrap_or_else(PoisonError::into_inner));
    for waiter in waiters {
        // A caller that gave up has dropped its receiver; nothing to do.
        let _ = waiter.send(state.clone());
    }
}

/// Park a state request for the window's poll and wait for its answer.
fn ask_window_for_state() -> Result<Value, String> {
    let (sender, receiver) = mpsc::channel();
    STATE_WAITERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(sender);
    receiver
        .recv_timeout(STATE_TIMEOUT)
        .map_err(|_| "the window did not answer within 5s".to_string())
}

fn resolve_data_dir(override_dir: Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    directories::ProjectDirs::from("", "", "DuckLocal").map(|dirs| dirs.data_dir().to_path_buf())
}

fn data_dir() -> Option<PathBuf> {
    resolve_data_dir(std::env::var_os("DUCKLOCAL_DATA_DIR"))
}

/// Start listening for `ducklocal open`, on a thread of its own. A window
/// that cannot listen still works; the command then says none is running.
pub(crate) fn serve() {
    let Some(dir) = data_dir() else {
        tracing::warn!("no app data directory; `ducklocal open` cannot reach this window");
        return;
    };
    match listen(&dir) {
        Ok(listener) => {
            std::thread::Builder::new()
                .name("ducklocal-open".into())
                .spawn(move || {
                    accept_loop(
                        listener,
                        |request| {
                            PENDING
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(request);
                        },
                        ask_window_for_state,
                    )
                })
                .ok();
        }
        Err(error) => tracing::warn!("`ducklocal open` listener not started: {error:#}"),
    }
}

/// Bind a loopback port and publish it, with a fresh token, in `dir`.
fn listen(dir: &Path) -> anyhow::Result<(TcpListener, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness for a token: {e}"))?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let endpoint = Endpoint {
        port: listener.local_addr()?.port(),
        token: token.clone(),
        pid: std::process::id(),
    };
    std::fs::create_dir_all(dir)?;
    // Written whole and renamed into place, so a command never reads half an
    // endpoint; created owner-only, so the token is this user's alone.
    let temporary = dir.join(format!("{ENDPOINT_FILE}.{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(serde_json::to_string(&endpoint)?.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, dir.join(ENDPOINT_FILE))?;
    Ok((listener, token))
}

fn accept_loop(
    (listener, token): (TcpListener, String),
    accept: impl Fn(Request) + Send + 'static,
    state: impl Fn() -> Result<Value, String> + Send + Sync + 'static,
) {
    let token = Arc::new(token);
    let accept = Arc::new(Mutex::new(accept));
    let state = Arc::new(state);
    let active = Arc::new(AtomicUsize::new(0));

    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let acquired = active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_CONCURRENT_CONNECTIONS).then_some(n + 1)
            })
            .is_ok();
        if !acquired {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            let reply = json!({"error": "too many concurrent requests"});
            let _ = writeln!(stream, "{reply}").and_then(|_| stream.flush());
            continue;
        }
        let token = Arc::clone(&token);
        let accept = Arc::clone(&accept);
        let state = Arc::clone(&state);
        let active_guard = Arc::clone(&active);
        let spawned = std::thread::Builder::new()
            .name("ducklocal-open-conn".into())
            .spawn(move || {
                struct Release(Arc<AtomicUsize>);
                impl Drop for Release {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _release = Release(active_guard);
                let reply = match receive(&stream, &token) {
                    Ok(Incoming::Open(request)) => {
                        accept.lock().unwrap_or_else(PoisonError::into_inner)(request);
                        json!({"ok": true})
                    }
                    Ok(Incoming::State) => match state() {
                        Ok(state) => json!({"ok": true, "state": state}),
                        Err(message) => json!({"error": message, "kind": "timeout"}),
                    },
                    Ok(Incoming::Presence(update)) => {
                        PRESENCE
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(update);
                        json!({"ok": true})
                    }
                    Err(message) => json!({"error": message}),
                };
                let _ = writeln!(stream, "{reply}").and_then(|_| stream.flush());
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

enum LineError {
    TimedOut,
    TooLarge,
    Io(std::io::Error),
    InvalidUtf8,
}

/// Read one `\n`-terminated UTF-8 line from `stream` within a total wall-clock
/// `timeout` and at most `max_bytes` bytes. Using a single total deadline
/// prevents a peer from holding a slot indefinitely by trickling bytes faster
/// than the per-syscall read timeout.
fn read_bounded_line(
    mut stream: &TcpStream,
    max_bytes: u64,
    timeout: Duration,
) -> Result<String, LineError> {
    let deadline = Instant::now() + timeout;
    let max_bytes = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LineError::TimedOut);
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let limit = (max_bytes.saturating_sub(bytes.len()) + 1).min(chunk.len());
        match stream.read(&mut chunk[..limit]) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(nl) = chunk[..n].iter().position(|&b| b == b'\n') {
                    if bytes.len() + nl + 1 > max_bytes {
                        return Err(LineError::TooLarge);
                    }
                    bytes.extend_from_slice(&chunk[..=nl]);
                    break;
                }
                if bytes.len() + n > max_bytes {
                    return Err(LineError::TooLarge);
                }
                bytes.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(LineError::TimedOut);
            }
            Err(e) => return Err(LineError::Io(e)),
        }
    }

    String::from_utf8(bytes).map_err(|_| LineError::InvalidUtf8)
}

fn receive(stream: &TcpStream, token: &str) -> Result<Incoming, String> {
    let _ = stream.set_write_timeout(Some(REQUEST_READ_TIMEOUT));
    let line = read_bounded_line(stream, MAX_REQUEST_BYTES, REQUEST_READ_TIMEOUT).map_err(|e| {
        match e {
            LineError::TimedOut => "reading the request: timed out".to_string(),
            LineError::TooLarge => "reading the request: request too large".to_string(),
            LineError::InvalidUtf8 => "reading the request: invalid UTF-8".to_string(),
            LineError::Io(err) => format!("reading the request: {err}"),
        }
    })?;
    let envelope: Envelope =
        serde_json::from_str(&line).map_err(|e| format!("malformed request: {e}"))?;
    if envelope.token != token {
        return Err("wrong token".into());
    }
    match (envelope.state, envelope.request, envelope.presence) {
        (true, None, None) => Ok(Incoming::State),
        (false, Some(request), None) => Ok(Incoming::Open(request)),
        (false, None, Some(update)) => Ok(Incoming::Presence(update)),
        _ => Err(
            "malformed request: ask for the state, send something to open, or a presence".into(),
        ),
    }
}

/// Why a request did not reach a window.
#[derive(Debug)]
enum Unreachable {
    /// No endpoint, or nothing listening at it: no window is running.
    NotRunning,
    /// Something answered and refused, or spoke another protocol.
    Refused(String),
    /// The window took the request but did not answer in time.
    Timeout(String),
}

/// Send `request` to the window whose endpoint is in `dir`.
fn deliver(dir: &Path, request: &Request) -> Result<(), Unreachable> {
    exchange(dir, Some(request.clone()), false).map(|_| ())
}

/// Ask the window whose endpoint is in `dir` what it shows.
fn fetch_state(dir: &Path) -> Result<Value, Unreachable> {
    let mut reply = exchange(dir, None, true)?;
    reply
        .get_mut("state")
        .map(Value::take)
        .ok_or_else(|| Unreachable::Refused("the window answered without its state".into()))
}

/// One envelope out, one reply line back.
fn exchange(dir: &Path, request: Option<Request>, state: bool) -> Result<Value, Unreachable> {
    exchange_with(dir, request, state, None, Duration::from_secs(10))
}

fn exchange_with(
    dir: &Path,
    request: Option<Request>,
    state: bool,
    presence: Option<crate::spec::presence::Update>,
    reply_timeout: Duration,
) -> Result<Value, Unreachable> {
    let text =
        std::fs::read_to_string(dir.join(ENDPOINT_FILE)).map_err(|_| Unreachable::NotRunning)?;
    let endpoint: Endpoint = serde_json::from_str(&text).map_err(|_| Unreachable::NotRunning)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    // A window that quit leaves its endpoint behind; a refused connection is
    // how that reads, and it means the same as no file at all.
    let mut stream =
        TcpStream::connect_timeout(&address, reply_timeout.min(Duration::from_secs(2)))
            .map_err(|_| Unreachable::NotRunning)?;
    let _ = stream.set_read_timeout(Some(reply_timeout));
    let _ = stream.set_write_timeout(Some(reply_timeout));
    let envelope = Envelope {
        token: endpoint.token,
        request,
        state,
        presence,
    };
    let line = serde_json::to_string(&envelope).map_err(|e| Unreachable::Refused(e.to_string()))?;
    writeln!(stream, "{line}")
        .and_then(|_| stream.flush())
        .map_err(|e| {
            if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                Unreachable::Timeout(e.to_string())
            } else {
                Unreachable::Refused(e.to_string())
            }
        })?;
    let reply = read_bounded_line(&stream, MAX_REPLY_BYTES, reply_timeout).map_err(|e| match e {
        LineError::TimedOut => Unreachable::Timeout("the window did not answer in time".into()),
        LineError::TooLarge => Unreachable::Refused("the window reply was too large".into()),
        LineError::InvalidUtf8 => {
            Unreachable::Refused("the port answered with something other than DuckLocal".into())
        }
        LineError::Io(err) => Unreachable::Refused(err.to_string()),
    })?;
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(|_| {
        Unreachable::Refused("the port answered with something other than DuckLocal".into())
    })?;
    match reply.get("error").and_then(|e| e.as_str()) {
        Some(message) if reply.get("kind") == Some(&json!("timeout")) => {
            Err(Unreachable::Timeout(message.to_string()))
        }
        Some(message) => Err(Unreachable::Refused(message.to_string())),
        None if reply.get("ok") == Some(&json!(true)) => Ok(reply),
        None => Err(Unreachable::Refused("unexpected reply".into())),
    }
}

/// Which of the window's tabs `--state` reports.
enum StateScope {
    All,
    /// The tabs showing this spec.
    Path(PathBuf),
    Active,
}

/// `ducklocal open --state`: what the running window shows. Never starts
/// one — a fresh window has nothing to report.
fn read_state(dir: &Path, scope: &StateScope) -> Result<String, CliError> {
    match fetch_state(dir) {
        Ok(state) => narrow_state(state, scope).map(|state| state.to_string()),
        Err(Unreachable::NotRunning) => Err(CliError::failure(
            "not_running",
            "No DuckLocal window is running",
        )
        .with_hint("Start one with `ducklocal open PATH` or `ducklocal PATH`")),
        Err(Unreachable::Timeout(message)) => Err(CliError::failure("timeout", message)),
        Err(Unreachable::Refused(message)) => Err(CliError::failure("refused", message)),
    }
}

/// The state with only the tabs `scope` names. An agent with one dashboard
/// to follow should not have to wade through every tab a busy window holds.
fn narrow_state(mut state: Value, scope: &StateScope) -> Result<Value, CliError> {
    let keep: Box<dyn Fn(&Value) -> bool> = match scope {
        StateScope::All => return Ok(state),
        StateScope::Active => Box::new(|tab| tab["active"] == json!(true)),
        StateScope::Path(path) => {
            let wanted = canonical(path);
            Box::new(move |tab| {
                tab["path"]
                    .as_str()
                    .is_some_and(|open| canonical(Path::new(open)) == wanted)
            })
        }
    };
    let tabs = state["tabs"].as_array().cloned().unwrap_or_default();
    let (kept, others): (Vec<Value>, Vec<Value>) = tabs.into_iter().partition(|tab| keep(tab));
    if kept.is_empty() {
        if let StateScope::Path(path) = scope {
            let open: Vec<&str> = others
                .iter()
                .filter_map(|tab| tab["path"].as_str())
                .collect();
            let error = CliError::failure(
                "not_open",
                format!("The window has no tab showing {}", path.display()),
            );
            return Err(if open.is_empty() {
                error.with_hint("No dashboard is open; open it with `ducklocal open PATH`")
            } else {
                error.with_hint(format!(
                    "Open dashboards: {}; or open this one with `ducklocal open PATH`",
                    open.join(", ")
                ))
            });
        }
    }
    state["active_tab"] = json!(kept.iter().position(|tab| tab["active"] == json!(true)));
    state["tabs"] = Value::Array(kept);
    Ok(state)
}

/// A path as the filesystem resolves it, or as given when it does not exist:
/// `/tmp/x` and `/private/tmp/x` are one file on macOS.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `ducklocal open`.
pub(crate) fn open(args: &[std::ffi::OsString]) -> Result<String, CliError> {
    let mut request = Request {
        paths: Vec::new(),
        sql: None,
        title: None,
        run: false,
    };
    let mut sql_file: Option<PathBuf> = None;
    let mut launch = true;
    let mut state = false;
    let mut active = false;
    let cwd = std::env::current_dir().map_err(|e| CliError::failure("io", e))?;
    for arg in parse_args("open", args, OPEN_SPEC, &["--sql", "--title"])? {
        match arg {
            Arg::Flag("--sql", Some(value)) => {
                request.sql = Some(utf8(value, "SQL")?);
            }
            Arg::Flag("--sql-file", Some(value)) => sql_file = Some(value.into()),
            Arg::Flag("--title", Some(value)) => {
                request.title = Some(utf8(value, "--title")?);
            }
            Arg::Flag("--run", None) => request.run = true,
            Arg::Flag("--no-launch", None) => launch = false,
            Arg::Flag("--state", None) => state = true,
            Arg::Flag("--active", None) => active = true,
            Arg::Positional(value) => {
                // Joined rather than canonicalized: a pattern or a path that
                // does not exist is the window's to report, and a pattern
                // has no canonical form.
                let path = cwd.join(PathBuf::from(value));
                request.paths.push(path.to_string_lossy().into_owned());
            }
            _ => {
                return Err(CliError::failure(
                    "internal",
                    "open accepted a flag it does not handle",
                ))
            }
        }
    }
    if active && !state {
        return Err(CliError::argument("--active narrows --state; add --state"));
    }
    if state {
        // What may come along: one spec to narrow to, or --active. And
        // --no-launch, which --state already is: a caller that always passes
        // it to keep a window from appearing should not have to drop it here.
        let opens_something =
            request.sql.is_some() || sql_file.is_some() || request.title.is_some() || request.run;
        let scope = match (request.paths.as_slice(), active, opens_something) {
            ([], false, false) => StateScope::All,
            ([], true, false) => StateScope::Active,
            ([path], false, false) => StateScope::Path(PathBuf::from(path)),
            _ => {
                return Err(CliError::argument(
                    "--state reads the window and opens nothing; it takes one .dash PATH \
                     or --active, and no other option",
                ))
            }
        };
        let dir = data_dir().ok_or_else(|| {
            CliError::failure("not_running", "Cannot resolve the app data directory")
        })?;
        return read_state(&dir, &scope);
    }
    if request.sql.is_some() && sql_file.is_some() {
        return Err(CliError::argument("Use --sql or --sql-file, not both"));
    }
    if let Some(path) = sql_file {
        let sql = if path.as_os_str() == "-" {
            let mut sql = String::new();
            std::io::stdin()
                .read_to_string(&mut sql)
                .map_err(|e| CliError::failure("io", e))?;
            sql
        } else {
            std::fs::read_to_string(&path).map_err(|e| CliError::failure("io", e))?
        };
        request.sql = Some(sql);
    }
    if request
        .sql
        .as_deref()
        .is_some_and(|sql| sql.trim().is_empty())
    {
        return Err(CliError::argument("The SQL is empty"));
    }
    if request.sql.is_none() && (request.title.is_some() || request.run) {
        return Err(CliError::argument(
            "--title and --run need --sql or --sql-file",
        ));
    }
    if request.sql.is_none() && request.paths.is_empty() {
        return Err(CliError::argument(
            "Nothing to open: give --sql, --sql-file or a PATH",
        ));
    }

    let dir = data_dir()
        .ok_or_else(|| CliError::failure("not_running", "Cannot resolve the app data directory"))?;
    let launched = match deliver(&dir, &request) {
        Ok(()) => false,
        Err(Unreachable::Refused(message) | Unreachable::Timeout(message)) => {
            return Err(CliError::failure("refused", message));
        }
        Err(Unreachable::NotRunning) if !launch => {
            return Err(CliError::failure(
                "not_running",
                "No DuckLocal window is running; omit --no-launch to start one",
            ));
        }
        Err(Unreachable::NotRunning) => {
            start_window()?;
            wait_and_deliver(&dir, &request)?;
            true
        }
    };
    Ok(json!({"delivered": true, "launched": launched}).to_string())
}

fn utf8(value: std::ffi::OsString, what: &str) -> Result<String, CliError> {
    value
        .into_string()
        .map_err(|_| CliError::argument(format!("{what} must be UTF-8")))
}

/// Start the GUI detached from this command, so it outlives the terminal.
/// Inside a macOS bundle, through LaunchServices, which gives it the Dock
/// icon and menu bar a double-click would.
fn start_window() -> Result<(), CliError> {
    let exe = std::env::current_exe().map_err(|e| CliError::failure("launch", e))?;
    let mut command = match bundle_of(&exe) {
        Some(bundle) => {
            let mut command = std::process::Command::new("open");
            command.arg("-a").arg(bundle);
            command
        }
        None => std::process::Command::new(&exe),
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .spawn()
        .map_err(|e| CliError::failure("launch", format!("Could not start DuckLocal: {e}")))?;
    Ok(())
}

/// The `.app` an executable sits in, when it is the bundle's own binary.
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then(|| bundle.to_path_buf())
}

fn wait_and_deliver(dir: &Path, request: &Request) -> Result<(), CliError> {
    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    loop {
        match deliver(dir, request) {
            Ok(()) => return Ok(()),
            Err(Unreachable::Refused(message) | Unreachable::Timeout(message)) => {
                return Err(CliError::failure("refused", message))
            }
            Err(Unreachable::NotRunning) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(Unreachable::NotRunning) => {
                return Err(CliError::failure(
                    "not_running",
                    "Started DuckLocal, but its window did not begin listening within 30s",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/remote-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn request() -> Request {
        Request {
            paths: vec!["/tmp/a.csv".into()],
            sql: Some("SELECT 1".into()),
            title: Some("Agent".into()),
            run: true,
        }
    }

    #[test]
    fn a_request_reaches_the_listening_window() {
        let dir = scratch("roundtrip");
        let listening = listen(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            accept_loop(
                listening,
                move |r| tx.send(r).unwrap(),
                || Ok(json!({"tabs": []})),
            )
        });
        deliver(&dir, &request()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), request());
    }

    #[test]
    fn a_wrong_token_is_refused_and_nothing_is_queued() {
        let dir = scratch("token");
        let listening = listen(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            accept_loop(
                listening,
                move |r| tx.send(r).unwrap(),
                || Ok(json!({"tabs": []})),
            )
        });
        let path = dir.join(ENDPOINT_FILE);
        let mut endpoint: Endpoint =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        endpoint.token = "0".repeat(64);
        std::fs::write(&path, serde_json::to_string(&endpoint).unwrap()).unwrap();
        assert!(matches!(
            deliver(&dir, &request()),
            Err(Unreachable::Refused(message)) if message == "wrong token"
        ));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_state_request_is_answered_and_opens_nothing() {
        let dir = scratch("state");
        let listening = listen(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            accept_loop(
                listening,
                move |r| tx.send(r).unwrap(),
                || Ok(json!({"tabs": [{"kind": "query"}]})),
            )
        });
        let state = fetch_state(&dir).unwrap();
        assert_eq!(state["tabs"][0]["kind"], "query");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn state_narrows_to_one_spec_or_the_active_tab() {
        let dir = scratch("narrow");
        std::fs::create_dir_all(&dir).unwrap();
        let spec = dir.join("mine.dash");
        std::fs::write(&spec, "").unwrap();
        let state = json!({
            "database": ":memory:",
            "active_tab": 0,
            "tabs": [
                {"kind": "query", "active": true, "sql": "SELECT 1"},
                {"kind": "dashboard", "active": false, "path": "/elsewhere/theirs.dash"},
                {"kind": "dashboard", "active": false, "path": spec.display().to_string()},
            ],
        });

        let all = narrow_state(state.clone(), &StateScope::All).unwrap();
        assert_eq!(all, state);

        let active = narrow_state(state.clone(), &StateScope::Active).unwrap();
        assert_eq!(active["tabs"].as_array().unwrap().len(), 1);
        assert_eq!(active["tabs"][0]["sql"], "SELECT 1");
        assert_eq!(active["active_tab"], 0);
        assert_eq!(active["database"], ":memory:");

        let mine = narrow_state(state.clone(), &StateScope::Path(spec.clone())).unwrap();
        assert_eq!(mine["tabs"].as_array().unwrap().len(), 1);
        assert_eq!(mine["tabs"][0]["path"], spec.display().to_string());
        assert_eq!(
            mine["active_tab"],
            Value::Null,
            "the active tab is not this one"
        );

        let error = narrow_state(state, &StateScope::Path(dir.join("absent.dash"))).unwrap_err();
        assert_eq!(error.kind, "not_open");
        assert!(error.hint.unwrap().contains("/elsewhere/theirs.dash"));
    }

    #[test]
    fn a_window_that_does_not_answer_times_out() {
        let dir = scratch("state-timeout");
        let listening = listen(&dir).unwrap();
        std::thread::spawn(move || {
            accept_loop(
                listening,
                |_| {},
                || Err("the window did not answer within 5s".into()),
            )
        });
        assert!(matches!(fetch_state(&dir), Err(Unreachable::Timeout(_))));
    }

    #[test]
    fn waiting_state_requests_are_all_answered() {
        let (first, first_rx) = mpsc::channel();
        let (second, second_rx) = mpsc::channel();
        STATE_WAITERS.lock().unwrap().extend([first, second]);
        assert!(state_wanted());
        answer_state(json!({"n": 1}));
        assert!(!state_wanted());
        assert_eq!(first_rx.recv().unwrap()["n"], 1);
        assert_eq!(second_rx.recv().unwrap()["n"], 1);
    }

    #[test]
    fn a_missing_or_stale_endpoint_means_no_window() {
        let dir = scratch("stale");
        assert!(matches!(
            deliver(&dir, &request()),
            Err(Unreachable::NotRunning)
        ));
        // A window that quit: its port no longer listens.
        let (listener, _) = listen(&dir).unwrap();
        drop(listener);
        assert!(matches!(
            deliver(&dir, &request()),
            Err(Unreachable::NotRunning)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn the_endpoint_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let _listening = listen(&dir).unwrap();
        let mode = std::fs::metadata(dir.join(ENDPOINT_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn only_a_bundles_own_binary_launches_through_the_bundle() {
        let inside = Path::new("/Applications/DuckLocal.app/Contents/MacOS/ducklocal");
        let loose = Path::new("/Users/me/ducklocal/target/debug/ducklocal");
        assert_eq!(bundle_of(loose), None);
        if cfg!(target_os = "macos") {
            assert_eq!(
                bundle_of(inside),
                Some(PathBuf::from("/Applications/DuckLocal.app"))
            );
        } else {
            assert_eq!(bundle_of(inside), None);
        }
    }

    #[test]
    fn stalled_connection_does_not_block_other_clients() {
        let dir = scratch("no-hol");
        let listening = listen(&dir).unwrap();
        let port = listening.0.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            accept_loop(
                listening,
                move |r| tx.send(r).unwrap(),
                || Ok(json!({"tabs": []})),
            )
        });

        // Open a stalled peer that sends a partial line and holds the socket open.
        let mut stalled = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stalled.write_all(b"{\"partial\":").unwrap();
        stalled.flush().unwrap();

        let started = Instant::now();
        deliver(&dir, &request()).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stalled peer caused head-of-line blocking"
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), request());
        drop(stalled);
    }

    #[test]
    fn read_bounded_line_enforces_total_deadline_and_size_cap() {
        // Slow-drip peer: sends 1 byte every 40ms with a 120ms total deadline.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let drip = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            for _ in 0..10 {
                if peer.write_all(b"a").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        let stream = TcpStream::connect(addr).unwrap();
        let res = read_bounded_line(&stream, 1024, Duration::from_millis(120));
        assert!(matches!(res, Err(LineError::TimedOut)));
        drop(stream);
        let _ = drip.join();

        // Oversized line exceeds cap.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let flood = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let _ = peer.write_all(&vec![b'x'; 128]);
        });
        let stream = TcpStream::connect(addr).unwrap();
        let res = read_bounded_line(&stream, 32, Duration::from_secs(2));
        assert!(matches!(res, Err(LineError::TooLarge)));
        drop(stream);
        let _ = flood.join();
    }

    #[test]
    fn notify_does_not_latch_no_window_on_transient_timeout() {
        let dir = scratch("notify-latch");
        let (listener, _token) = listen(&dir).unwrap();
        let server = std::thread::spawn(move || {
            // First connection stalls past NOTIFY_TIMEOUT without answering.
            let (first, _) = listener.accept().unwrap();
            std::thread::sleep(NOTIFY_TIMEOUT + Duration::from_millis(100));
            drop(first);

            // Second connection answers normally.
            let (mut second, _) = listener.accept().unwrap();
            let _ = read_bounded_line(&second, MAX_REQUEST_BYTES, Duration::from_secs(2));
            let _ = writeln!(second, "{{\"ok\":true}}");
            let _ = second.flush();
        });

        let update = crate::spec::presence::Update {
            path: "/tmp/demo.dash".into(),
            agent: "test".into(),
            activity: crate::spec::presence::Activity::Reading,
            plots: Vec::new(),
        };
        let no_window = AtomicBool::new(false);
        assert!(!notify_in(&dir, &update, &no_window));
        assert!(
            !no_window.load(Ordering::Relaxed),
            "transient timeout against live listener must not latch NO_WINDOW"
        );
        assert!(notify_in(&dir, &update, &no_window));
        server.join().unwrap();

        // Missing/dead window still latches NO_WINDOW.
        let dead_dir = scratch("notify-dead");
        assert!(!notify_in(&dead_dir, &update, &no_window));
        assert!(no_window.load(Ordering::Relaxed));
    }

    #[test]
    fn data_dir_override_uses_non_empty_env_value() {
        let custom = PathBuf::from("/tmp/ducklocal-isolated-remote");
        assert_eq!(
            resolve_data_dir(Some(custom.as_os_str().to_os_string())),
            Some(custom)
        );
        assert_eq!(
            resolve_data_dir(Some(std::ffi::OsString::new())),
            resolve_data_dir(None)
        );
    }
}
