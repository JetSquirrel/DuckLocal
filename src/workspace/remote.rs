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

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::workspace::cli::{parse_args, Arg, CliError, FlagSpec};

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
  --if-revision REV  Refuse (kind stale) unless the window still shows the
                     revision --state reported; never starts a window
  --wait             Wait until the request has finished in the window, up to
                     5 minutes, and report how it went
  --state            Open nothing: print what the window shows (see below)
  --active           With --state: only the tab the person is looking at

Output: {delivered, launched, request_id}. Delivered means the window has the
request, not that it worked: it opens the request in its own session — its
connection, attached data and history, not this command's. The state's
`actions` says what became of each request_id: stale, queued, running, opened,
succeeded or failed. With --if-revision or --wait the output adds {status,
tab_id, result_status, error, revision}, revision being the one to base the
next action on. --state adds {connections}: S3's endpoint and region, and each
attached database's name, kind, location (local or remote) and address, never
a key. A result adds {reach}: local, remote or unknown, read from its SQL. SQL
that may hold credentials reads as withheld, with sql_withheld: true.
Exit 2 for arguments, 1 when no window can be reached (kind
not_running), the window changed (stale), the request failed in the window
(open_failed), or the wait ran out (timeout; the request carries on).

With --state, nothing opens and no window starts: the output is what the
running window shows — {schema_version, revision, limits, actions, database,
attached, active_tab, tabs}: each tab's id and title, each query tab's SQL and
result (columns, row count, the first 20 rows within `limits`, never the whole
result, or the error, and the chart's column picks as .dash blocks when some
are made), and each dashboard's plots and the values its filters have picked.
The fields are documented in docs/agent-handoff.md. Exit 1 with kind
not_running when no window is up, timeout when it does not answer within 5s.
--no-launch is accepted and changes nothing.

--state PATH keeps only the tabs showing that .dash file (exit 1 with kind
not_open, and the open dashboards, when none does); --state --active keeps
only the active tab. Either way `tabs` holds just those, `active_tab` is
the active one's place among them (null when it is not one of them), and
everything else, revision included, still describes the whole window.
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
    FlagSpec {
        name: "--if-revision",
        takes_value: true,
    },
    FlagSpec {
        name: "--wait",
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

/// Largest reply line the client reads: state snapshots are bounded (preview
/// rows and truncated fields), so a misbehaving peer cannot exhaust memory.
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum number of concurrent IPC connection handler threads.
const MAX_CONCURRENT_CONNECTIONS: usize = 32;

/// How long a presence update waits on the window: it answers at once, and
/// an agent's command must never stall on the courtesy.
/// A listening loopback port accepts in well under a millisecond; Windows
/// takes seconds to give up on one nothing listens on.
const NOTIFY_TIMEOUT: Duration = Duration::from_millis(150);

/// How long a started window gets to begin listening.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a delivered request may take to appear in the state's actions:
/// the window drains its queue on a slow poll, so this is a hung window.
const ACTION_APPEARS_TIMEOUT: Duration = Duration::from_secs(15);

/// How long `--wait` waits for a request to finish.
const ACTION_WAIT_TIMEOUT: Duration = Duration::from_secs(300);

/// How often a waiting command reads the state.
const ACTION_POLL: Duration = Duration::from_millis(250);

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
    /// Where the outcome lands in the state's `actions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Refuse the request unless the window still shows this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on_revision: Option<String>,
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
    presence: Option<crate::workspace::spec::presence::Update>,
}

/// What an accepted envelope asks for.
enum Incoming {
    Open(Request),
    State,
    Presence(crate::workspace::spec::presence::Update),
}

/// Coalescing wakeup signal for the root view's drain task. Bounded to 1 so
/// bursts coalesce into a single wakeup without blocking senders.
static WAKEUP: LazyLock<(smol::channel::Sender<()>, smol::channel::Receiver<()>)> =
    LazyLock::new(|| smol::channel::bounded(1));

/// Signal the root view to drain queued Finder opens, remote requests,
/// presence updates, or state queries. Non-blocking and coalescing.
pub(crate) fn wake() {
    let _ = WAKEUP.0.try_send(());
}

/// Wait until [`wake`] signals that new work may be queued.
pub(crate) async fn next_wakeup() {
    let _ = WAKEUP.1.recv().await;
}

/// Requests the listener accepted, for the root view to drain.
static PENDING: Mutex<Vec<Request>> = Mutex::new(Vec::new());

/// Take every request accepted since the last call.
pub(crate) fn take_pending() -> Vec<Request> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Presence updates the listener accepted, for the root view to drain.
static PRESENCE: Mutex<Vec<crate::workspace::spec::presence::Update>> = Mutex::new(Vec::new());

/// Take every presence update accepted since the last call.
pub(crate) fn take_presence() -> Vec<crate::workspace::spec::presence::Update> {
    std::mem::take(&mut *PRESENCE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Tell the running window what an agent is doing, without starting one or
/// waiting long on it. Whether a window took it.
pub(crate) fn notify(update: &crate::workspace::spec::presence::Update) -> bool {
    // A command sends several (`check` one per query): once no window
    // answered, none will for the rest of this process, and each try would
    // cost a connect timeout against an endpoint a closed window left behind.
    if NO_WINDOW.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let delivered = data_dir().is_some_and(|dir| {
        exchange_with(&dir, None, false, Some(update.clone()), NOTIFY_TIMEOUT).is_ok()
    });
    if !delivered {
        NO_WINDOW.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    delivered
}

/// No window took a presence update from this process.
static NO_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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

/// Park a state request for the window and wait for its answer.
fn ask_window_for_state() -> Result<Value, String> {
    let (sender, receiver) = mpsc::channel();
    STATE_WAITERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(sender);
    wake();
    receiver
        .recv_timeout(STATE_TIMEOUT)
        .map_err(|_| "the window did not answer within 5s".to_string())
}

fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "DuckLocal").map(|dirs| dirs.data_dir().to_path_buf())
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
                            wake();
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
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|e| anyhow::anyhow!("no randomness for a temporary name: {e}"))?;
    let temporary = dir.join(format!(
        "{ENDPOINT_FILE}.{:032x}",
        u128::from_ne_bytes(nonce)
    ));
    let mut file = private_file(&temporary)?;
    let publish = (|| -> anyhow::Result<()> {
        serde_json::to_writer(&mut file, &endpoint)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, dir.join(ENDPOINT_FILE))?;
        Ok(())
    })();
    if publish.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    publish?;
    Ok((listener, token))
}

#[cfg(unix)]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{
        Foundation::{LocalFree, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL},
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let descriptor: Vec<u16> = "D:P(A;;GA;;;OW)".encode_utf16().chain(Some(0)).collect();
    let mut security = std::ptr::null_mut();
    // A protected DACL grants only the owner access, even if the parent directory
    // has inheritable allow entries. Apply it in the same operation as creation.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut security,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(std::fs::File::from_raw_handle(handle))
        };
        LocalFree(security);
        result
    }
}

struct ActiveConnectionGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn accept_loop(
    (listener, token): (TcpListener, String),
    accept: impl Fn(Request) + Send + 'static,
    state: impl Fn() -> Result<Value, String> + Send + Sync + 'static,
) {
    let token: Arc<str> = Arc::from(token);
    let accept = Arc::new(Mutex::new(accept));
    let state = Arc::new(state);
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let prev = active.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_CONNECTIONS {
            active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            let mut stream = stream;
            let reply = json!({"error": "too many concurrent connections"});
            let _ = writeln!(stream, "{reply}").and_then(|_| stream.flush());
            continue;
        }
        let guard = ActiveConnectionGuard(Arc::clone(&active));
        let token = Arc::clone(&token);
        let accept = Arc::clone(&accept);
        let state = Arc::clone(&state);
        // Handle each connection on its own thread (bounded by
        // `MAX_CONCURRENT_CONNECTIONS`) so a `State` request waiting up to 5s
        // does not block concurrent `open` or `presence` connections.
        let _ = std::thread::Builder::new()
            .name("ducklocal-open-conn".into())
            .spawn(move || {
                let _guard = guard;
                handle_connection(stream, &token, &accept, &*state);
            });
    }
}

fn handle_connection(
    mut stream: TcpStream,
    token: &str,
    accept: &Mutex<impl Fn(Request)>,
    state: &(impl Fn() -> Result<Value, String> + ?Sized),
) {
    let reply = match receive(&stream, token) {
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
            wake();
            json!({"ok": true})
        }
        Err(message) => json!({"error": message}),
    };
    let _ = writeln!(stream, "{reply}").and_then(|_| stream.flush());
}

fn receive(stream: &TcpStream, token: &str) -> Result<Incoming, String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST_BYTES))
        .read_line(&mut line)
        .map_err(|e| format!("reading the request: {e}"))?;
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
    presence: Option<crate::workspace::spec::presence::Update>,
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
    let envelope = Envelope {
        token: endpoint.token,
        request,
        state,
        presence,
    };
    let line = serde_json::to_string(&envelope).map_err(|e| Unreachable::Refused(e.to_string()))?;
    writeln!(stream, "{line}")
        .and_then(|_| stream.flush())
        .map_err(|e| Unreachable::Refused(e.to_string()))?;
    let mut reply = String::new();
    BufReader::new((&stream).take(MAX_RESPONSE_BYTES))
        .read_line(&mut reply)
        .map_err(|e| Unreachable::Refused(e.to_string()))?;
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
        ..Request::default()
    };
    let mut wait = false;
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
            Arg::Flag("--if-revision", Some(value)) => {
                request.based_on_revision = Some(utf8(value, "--if-revision")?);
            }
            Arg::Flag("--wait", None) => wait = true,
            Arg::Positional(value) => {
                // Joined rather than canonicalized: a pattern or a path that
                // does not exist is the window's to report, and a pattern
                // has no canonical form.
                let path = cwd.join(crate::storage::files::expand_tilde(
                    &value.to_string_lossy(),
                ));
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
        let opens_something = request.sql.is_some()
            || sql_file.is_some()
            || request.title.is_some()
            || request.run
            || request.based_on_revision.is_some()
            || wait;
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
            std::fs::read_to_string(&path).map_err(|e| CliError::unreadable(&path, e))?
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

    let tracked = wait || request.based_on_revision.is_some();
    // A window started now cannot show the revision the caller read.
    let launch = launch && request.based_on_revision.is_none();
    let request_id = new_request_id()?;
    request.request_id = Some(request_id.clone());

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
                "No DuckLocal window is running; omit --no-launch and --if-revision to start one",
            ));
        }
        Err(Unreachable::NotRunning) => {
            start_window()?;
            wait_and_deliver(&dir, &request)?;
            true
        }
    };
    let mut output = json!({"delivered": true, "launched": launched, "request_id": request_id});
    if tracked {
        let times = (ACTION_APPEARS_TIMEOUT, ACTION_WAIT_TIMEOUT, ACTION_POLL);
        let awaited = await_action(|| fetch_state(&dir), &request_id, wait, times);
        let (action, revision) = awaited?;
        for field in ["status", "tab_id", "result_status", "error"] {
            output[field] = action[field].clone();
        }
        output["revision"] = json!(revision);
    }
    Ok(output.to_string())
}

fn new_request_id() -> Result<String, CliError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|e| CliError::failure("internal", format!("no randomness for an id: {e}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Read the state until `request_id`'s action is there — and, with `finish`,
/// done. A stale or failed action is an error whenever it is seen. Answers the
/// action and the window's revision. `times` is how long it may take to appear,
/// how long to finish, and how long between reads.
fn await_action(
    mut fetch: impl FnMut() -> Result<Value, Unreachable>,
    request_id: &str,
    finish: bool,
    (appears, finishes, poll): (Duration, Duration, Duration),
) -> Result<(Value, String), CliError> {
    let start = Instant::now();
    let unconfirmed = |what: &str| {
        CliError::failure(
            "timeout",
            format!("The window has request {request_id}, but {what}"),
        )
        .with_hint(format!(
            "It may still finish: look for request_id {request_id} in the `actions` of \
             `ducklocal open --state`"
        ))
    };
    loop {
        let state = match fetch() {
            Ok(state) => Some(state),
            // Busy on the UI thread for now; the deadlines below still hold.
            Err(Unreachable::Timeout(_)) => None,
            Err(Unreachable::NotRunning) => {
                return Err(CliError::failure(
                    "not_running",
                    format!("The window closed before request {request_id} finished"),
                ))
            }
            Err(Unreachable::Refused(message)) => {
                return Err(CliError::failure("refused", message))
            }
        };
        let action = match &state {
            Some(state) if state.get("schema_version").is_none() => {
                return Err(CliError::failure(
                    "incompatible",
                    "The running window is older than this command and cannot report \
                     how a request went",
                )
                .with_hint("Restart DuckLocal, or drop --if-revision and --wait"));
            }
            Some(state) => state["actions"].as_array().and_then(|actions| {
                actions
                    .iter()
                    .find(|action| action["request_id"] == json!(request_id))
            }),
            None => None,
        };
        if let Some(action) = action {
            let status = action["status"].as_str().unwrap_or_default();
            let message = action["error"].as_str().unwrap_or_default();
            match status {
                "stale" => {
                    return Err(CliError::failure(
                        "stale",
                        format!(
                            "The window changed since revision {}; nothing was opened",
                            action["based_on_revision"].as_str().unwrap_or_default()
                        ),
                    )
                    .with_hint(format!(
                        "Read `ducklocal open --state` again (the window is now at revision \
                         {}), then decide on what it shows now",
                        action["current_revision"].as_str().unwrap_or_default()
                    )));
                }
                "failed" => {
                    return Err(CliError::failure("open_failed", message).with_hint(format!(
                        "The person sees this in the window too; request {request_id}, tab {}",
                        action["tab_id"]
                    )));
                }
                "queued" | "running" if finish => {}
                _ => {
                    let revision = state
                        .as_ref()
                        .and_then(|state| state["revision"].as_str())
                        .unwrap_or_default()
                        .to_string();
                    return Ok((action.clone(), revision));
                }
            }
            if start.elapsed() >= finishes {
                return Err(unconfirmed("it has not finished"));
            }
        } else if start.elapsed() >= appears {
            return Err(unconfirmed("it has not reported on it"));
        }
        std::thread::sleep(poll);
    }
}

fn utf8(value: std::ffi::OsString, what: &str) -> Result<String, CliError> {
    value
        .into_string()
        .map_err(|_| CliError::argument(format!("{what} must be UTF-8")))
}

/// Start the GUI detached from this command, so it outlives the terminal.
/// Inside a macOS bundle, through LaunchServices, which gives it the Dock
/// icon and menu bar a double-click would. `/usr/bin/open` by path: this
/// runs from the user's shell, whose PATH may hold another `open`.
fn start_window() -> Result<(), CliError> {
    let exe = std::env::current_exe().map_err(|e| CliError::failure("launch", e))?;
    let mut command = match bundle_of(&exe) {
        Some(bundle) => {
            let mut command = std::process::Command::new("/usr/bin/open");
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
            request_id: None,
            based_on_revision: None,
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
    fn a_slow_state_request_does_not_block_concurrent_open() {
        let dir = scratch("concurrent-state-open");
        let listening = listen(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let (state_entered_tx, state_entered_rx) = mpsc::channel();
        let (release_state_tx, release_state_rx) = mpsc::channel();
        let state_entered_tx = Mutex::new(Some(state_entered_tx));
        let release_state_rx = Mutex::new(release_state_rx);
        std::thread::spawn(move || {
            accept_loop(
                listening,
                move |r| tx.send(r).unwrap(),
                move || {
                    if let Some(entered) = state_entered_tx.lock().unwrap().take() {
                        let _ = entered.send(());
                    }
                    let _ = release_state_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    Ok(json!({"tabs": []}))
                },
            )
        });

        let state_dir = dir.clone();
        let state_thread = std::thread::spawn(move || fetch_state(&state_dir));
        state_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("state handler should be entered");

        // While the state request is still parked, an open request succeeds immediately.
        deliver(&dir, &request()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), request());

        let _ = release_state_tx.send(());
        assert_eq!(state_thread.join().unwrap().unwrap()["tabs"], json!([]));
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

    /// A window whose state answers from `states`, in turn, the last for good.
    fn scripted(states: Vec<Value>) -> impl FnMut() -> Result<Value, Unreachable> {
        let mut states = states.into_iter();
        let mut last = Value::Null;
        move || {
            if let Some(state) = states.next() {
                last = state;
            }
            Ok(last.clone())
        }
    }

    fn with_action(status: &str, extra: Value) -> Value {
        let mut action = json!({
            "request_id": "r1",
            "status": status,
            "tab_id": 3,
            "result_status": null,
            "error": null,
            "based_on_revision": null,
            "current_revision": null,
        });
        for (name, value) in extra.as_object().unwrap() {
            action[name] = value.clone();
        }
        json!({"schema_version": 1, "revision": "abc", "actions": [action]})
    }

    const QUICK: (Duration, Duration, Duration) = (
        Duration::from_millis(40),
        Duration::from_millis(40),
        Duration::from_millis(1),
    );

    #[test]
    fn a_wait_follows_the_action_to_its_end() {
        let states = vec![
            json!({"schema_version": 1, "revision": "abc", "actions": []}),
            with_action("queued", json!({})),
            with_action("running", json!({})),
            with_action("succeeded", json!({"result_status": "rows"})),
        ];
        let (action, revision) = await_action(scripted(states), "r1", true, QUICK).unwrap();
        assert_eq!(action["status"], "succeeded");
        assert_eq!(action["result_status"], "rows");
        assert_eq!(revision, "abc");
    }

    #[test]
    fn without_a_wait_the_first_report_is_the_answer() {
        let states = vec![with_action("queued", json!({}))];
        let (action, _) = await_action(scripted(states), "r1", false, QUICK).unwrap();
        assert_eq!(action["status"], "queued");
    }

    #[test]
    fn a_stale_or_failed_action_is_a_distinct_error() {
        let stale = with_action(
            "stale",
            json!({"based_on_revision": "old", "current_revision": "new"}),
        );
        let error = await_action(scripted(vec![stale]), "r1", false, QUICK).unwrap_err();
        assert_eq!(error.kind, "stale");
        assert!(error.message.contains("old"));
        assert!(error.hint.unwrap().contains("new"));

        let failed = with_action("failed", json!({"error": "no such table: t"}));
        let error = await_action(scripted(vec![failed]), "r1", true, QUICK).unwrap_err();
        assert_eq!(error.kind, "open_failed");
        assert_eq!(error.message, "no such table: t");
    }

    #[test]
    fn a_wait_that_runs_out_says_the_request_may_carry_on() {
        let running = with_action("running", json!({}));
        let error = await_action(scripted(vec![running]), "r1", true, QUICK).unwrap_err();
        assert_eq!(error.kind, "timeout");
        assert!(error.hint.unwrap().contains("r1"));

        let never = json!({"schema_version": 1, "revision": "abc", "actions": []});
        let error = await_action(scripted(vec![never]), "r1", true, QUICK).unwrap_err();
        assert_eq!(error.kind, "timeout");
    }

    #[test]
    fn a_window_older_than_the_contract_is_told_apart() {
        let old = json!({"tabs": []});
        let error = await_action(scripted(vec![old]), "r1", true, QUICK).unwrap_err();
        assert_eq!(error.kind, "incompatible");
    }

    #[test]
    fn a_window_that_closes_during_a_wait_is_not_a_timeout() {
        let error = await_action(|| Err(Unreachable::NotRunning), "r1", true, QUICK).unwrap_err();
        assert_eq!(error.kind, "not_running");
    }

    #[test]
    fn a_request_says_what_to_track_and_an_older_one_still_parses() {
        let request = Request {
            request_id: Some("r1".into()),
            based_on_revision: Some("abc".into()),
            ..Request::default()
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        let older: Request = serde_json::from_str(r#"{"paths":[],"run":true}"#).unwrap();
        assert_eq!(older.request_id, None);
        assert!(older.run);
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

    #[test]
    fn publishing_an_endpoint_cleans_up_if_replacement_fails() {
        let dir = scratch("failed_publish");
        std::fs::create_dir_all(dir.join(ENDPOINT_FILE)).unwrap();
        assert!(listen(&dir).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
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
}
