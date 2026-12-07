//! `ducklocal open`: send open/state/presence requests to a running window over loopback TCP
//! authenticated by a per-user random token in `<data_dir>/gui-endpoint.json`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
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

const fn flag(name: &'static str, takes_value: bool) -> FlagSpec {
    FlagSpec { name, takes_value }
}

const OPEN_SPEC: &[FlagSpec] = &[
    flag("--sql", true),
    flag("--sql-file", true),
    flag("--title", true),
    flag("--run", false),
    flag("--no-launch", false),
    flag("--state", false),
    flag("--active", false),
];

const ENDPOINT_FILE: &str = "gui-endpoint.json";
pub(crate) const STATE_PREVIEW_ROWS: usize = 20;
const STATE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LINE_BYTES: u64 = 16 * 1024 * 1024;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Short timeout for best-effort presence updates (Windows takes seconds on closed loopback ports).
const NOTIFY_TIMEOUT: Duration = Duration::from_millis(150);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    token: String,
    pid: u32,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<Request>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    state: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presence: Option<crate::spec::presence::Update>,
}

static PENDING: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static PRESENCE: Mutex<Vec<crate::spec::presence::Update>> = Mutex::new(Vec::new());
static NO_WINDOW: AtomicBool = AtomicBool::new(false);
static STATE_WAITERS: Mutex<Vec<mpsc::Sender<Value>>> = Mutex::new(Vec::new());

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn take_pending() -> Vec<Request> {
    std::mem::take(&mut *lock_unpoison(&PENDING))
}

pub(crate) fn take_presence() -> Vec<crate::spec::presence::Update> {
    std::mem::take(&mut *lock_unpoison(&PRESENCE))
}

pub(crate) fn notify(update: &crate::spec::presence::Update) -> bool {
    let Some(dir) = data_dir() else {
        NO_WINDOW.store(true, Ordering::Relaxed);
        return false;
    };
    notify_in(&dir, update, &NO_WINDOW)
}

fn notify_in(dir: &Path, update: &crate::spec::presence::Update, no_window: &AtomicBool) -> bool {
    // Latch `no_window` once no listener exists so repeated notifications don't pay connect timeouts;
    // transient timeouts against a live listener do not latch.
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

pub(crate) fn state_wanted() -> bool {
    !lock_unpoison(&STATE_WAITERS).is_empty()
}

pub(crate) fn answer_state(state: Value) {
    for waiter in std::mem::take(&mut *lock_unpoison(&STATE_WAITERS)) {
        let _ = waiter.send(state.clone());
    }
}

fn ask_window_for_state() -> Result<Value, String> {
    let (sender, receiver) = mpsc::channel();
    lock_unpoison(&STATE_WAITERS).push(sender);
    receiver
        .recv_timeout(STATE_TIMEOUT)
        .map_err(|_| "the window did not answer within 5s".to_string())
}

#[cfg(test)]
fn resolve_data_dir(override_dir: Option<std::ffi::OsString>) -> Option<PathBuf> {
    crate::history::resolve_data_dir(override_dir).ok()
}

fn data_dir() -> Option<PathBuf> {
    crate::history::data_dir().ok()
}

/// Start listening for `ducklocal open` on a background thread.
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
                        |request| lock_unpoison(&PENDING).push(request),
                        ask_window_for_state,
                    )
                })
                .ok();
        }
        Err(error) => tracing::warn!("`ducklocal open` listener not started: {error:#}"),
    }
}

/// Bind a loopback port and atomically publish it with a random token in `dir` (0600 on Unix).
fn listen(dir: &Path) -> anyhow::Result<(TcpListener, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness for a token: {e}"))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let endpoint = Endpoint {
        port: listener.local_addr()?.port(),
        token: token.clone(),
        pid: std::process::id(),
    };
    std::fs::create_dir_all(dir)?;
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
        let (token, accept, state, active_guard) = (
            Arc::clone(&token),
            Arc::clone(&accept),
            Arc::clone(&state),
            Arc::clone(&active),
        );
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
                    Ok(env) => match (env.state, env.request, env.presence) {
                        (false, Some(request), None) => {
                            lock_unpoison(&accept)(request);
                            json!({"ok": true})
                        }
                        (true, None, None) => match state() {
                            Ok(state) => json!({"ok": true, "state": state}),
                            Err(message) => json!({"error": message, "kind": "timeout"}),
                        },
                        (false, None, Some(update)) => {
                            lock_unpoison(&PRESENCE).push(update);
                            json!({"ok": true})
                        }
                        _ => json!({
                            "error": "malformed request: ask for the state, send something to open, or a presence"
                        }),
                    },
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

fn is_io_timeout(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

/// Read one `\n`-terminated UTF-8 line within a single total wall-clock `timeout` and `max_bytes` cap
/// so slow-drip peers cannot hold a slot indefinitely.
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
                let slice = &chunk[..n];
                let nl = slice.iter().position(|&b| b == b'\n');
                let take = nl.map_or(n, |ix| ix + 1);
                if bytes.len() + take > max_bytes {
                    return Err(LineError::TooLarge);
                }
                bytes.extend_from_slice(&slice[..take]);
                if nl.is_some() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if is_io_timeout(&e) => return Err(LineError::TimedOut),
            Err(e) => return Err(LineError::Io(e)),
        }
    }

    String::from_utf8(bytes).map_err(|_| LineError::InvalidUtf8)
}

fn receive(stream: &TcpStream, token: &str) -> Result<Envelope, String> {
    let _ = stream.set_write_timeout(Some(REQUEST_READ_TIMEOUT));
    let line = read_bounded_line(stream, MAX_LINE_BYTES, REQUEST_READ_TIMEOUT).map_err(|e| {
        let reason = match e {
            LineError::TimedOut => "timed out".into(),
            LineError::TooLarge => "request too large".into(),
            LineError::InvalidUtf8 => "invalid UTF-8".into(),
            LineError::Io(err) => err.to_string(),
        };
        format!("reading the request: {reason}")
    })?;
    let envelope: Envelope =
        serde_json::from_str(&line).map_err(|e| format!("malformed request: {e}"))?;
    if envelope.token != token {
        return Err("wrong token".into());
    }
    Ok(envelope)
}

#[derive(Debug)]
enum Unreachable {
    NotRunning,
    Refused(String),
    Timeout(String),
}

fn deliver(dir: &Path, request: &Request) -> Result<(), Unreachable> {
    exchange_with(
        dir,
        Some(request.clone()),
        false,
        None,
        DEFAULT_REPLY_TIMEOUT,
    )
    .map(|_| ())
}

fn fetch_state(dir: &Path) -> Result<Value, Unreachable> {
    let mut reply = exchange_with(dir, None, true, None, DEFAULT_REPLY_TIMEOUT)?;
    reply
        .get_mut("state")
        .map(Value::take)
        .ok_or_else(|| Unreachable::Refused("the window answered without its state".into()))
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
    // A stale endpoint file produces a refused connect, which means the same as no window.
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
            if is_io_timeout(&e) {
                Unreachable::Timeout(e.to_string())
            } else {
                Unreachable::Refused(e.to_string())
            }
        })?;
    let reply = read_bounded_line(&stream, MAX_LINE_BYTES, reply_timeout).map_err(|e| match e {
        LineError::TimedOut => Unreachable::Timeout("the window did not answer in time".into()),
        LineError::TooLarge => Unreachable::Refused("the window reply was too large".into()),
        LineError::InvalidUtf8 => {
            Unreachable::Refused("the port answered with something other than DuckLocal".into())
        }
        LineError::Io(err) => Unreachable::Refused(err.to_string()),
    })?;
    let reply: Value = serde_json::from_str(&reply).map_err(|_| {
        Unreachable::Refused("the port answered with something other than DuckLocal".into())
    })?;
    match reply.get("error").and_then(|e| e.as_str()) {
        Some(msg) if reply.get("kind") == Some(&json!("timeout")) => {
            Err(Unreachable::Timeout(msg.to_string()))
        }
        Some(msg) => Err(Unreachable::Refused(msg.to_string())),
        None if reply.get("ok") == Some(&json!(true)) => Ok(reply),
        None => Err(Unreachable::Refused("unexpected reply".into())),
    }
}

enum StateScope {
    All,
    Path(PathBuf),
    Active,
}

fn read_state(dir: &Path, scope: &StateScope) -> Result<String, CliError> {
    match fetch_state(dir) {
        Ok(state) => narrow_state(state, scope).map(|s| s.to_string()),
        Err(Unreachable::NotRunning) => Err(CliError::failure(
            "not_running",
            "No DuckLocal window is running",
        )
        .with_hint("Start one with `ducklocal open PATH` or `ducklocal PATH`")),
        Err(Unreachable::Timeout(msg)) => Err(CliError::failure("timeout", msg)),
        Err(Unreachable::Refused(msg)) => Err(CliError::failure("refused", msg)),
    }
}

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

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn open(args: &[std::ffi::OsString]) -> Result<String, CliError> {
    let mut request = Request::default();
    let mut sql_file: Option<PathBuf> = None;
    let mut launch = true;
    let mut state = false;
    let mut active = false;
    let cwd = std::env::current_dir().map_err(|e| CliError::failure("io", e))?;
    for arg in parse_args("open", args, OPEN_SPEC, &["--sql", "--title"])? {
        match arg {
            Arg::Flag("--sql", Some(v)) => request.sql = Some(utf8(v, "SQL")?),
            Arg::Flag("--sql-file", Some(v)) => sql_file = Some(v.into()),
            Arg::Flag("--title", Some(v)) => request.title = Some(utf8(v, "--title")?),
            Arg::Flag("--run", None) => request.run = true,
            Arg::Flag("--no-launch", None) => launch = false,
            Arg::Flag("--state", None) => state = true,
            Arg::Flag("--active", None) => active = true,
            Arg::Positional(value) => {
                // Join without canonicalizing so patterns and missing paths are resolved by the window.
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
        Err(Unreachable::Refused(msg) | Unreachable::Timeout(msg)) => {
            return Err(CliError::failure("refused", msg));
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

/// Start the GUI detached from this command (through `open -a` inside a macOS `.app` bundle).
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
            Err(Unreachable::Refused(msg) | Unreachable::Timeout(msg)) => {
                return Err(CliError::failure("refused", msg))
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
            let _ = peer.write_all(&[b'x'; 128]);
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
            let _ = read_bounded_line(&second, MAX_LINE_BYTES, Duration::from_secs(2));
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
