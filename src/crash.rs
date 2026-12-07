//! Window log file and synchronous panic crash reports under `<data_dir>/logs/`.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::Layer as _;

const LOG_FILE: &str = "ducklocal.log";
const PREVIOUS_LOG_FILE: &str = "ducklocal.previous.log";
const REPORT_PREFIX: &str = "crash-";
const PENDING_MARKER: &str = "crash.pending";
const KEPT_REPORTS: usize = 10;

fn resolve_logs_dir(override_dir: Option<std::ffi::OsString>) -> Option<PathBuf> {
    crate::history::resolve_data_dir(override_dir)
        .ok()
        .map(|dir| dir.join("logs"))
}

pub fn logs_dir() -> Option<PathBuf> {
    resolve_logs_dir(std::env::var_os("DUCKLOCAL_DATA_DIR"))
}

/// Initialize stderr + file tracing and install the synchronous panic hook.
pub fn init() {
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    let dir = logs_dir().filter(|dir| fs::create_dir_all(dir).is_ok());
    let file = dir.as_deref().and_then(open_log);
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter()))
        .with(file.map(|file| {
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(Mutex::new(file))
                .with_filter(filter())
        }))
        .init();
    if let Some(dir) = dir {
        prune_reports(&dir, KEPT_REPORTS);
        install_hook(dir);
    }
}

fn open_log(dir: &Path) -> Option<File> {
    let log = dir.join(LOG_FILE);
    if log.exists() {
        fs::rename(&log, dir.join(PREVIOUS_LOG_FILE)).ok();
    }
    File::create(log).ok()
}

fn install_hook(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let thread = std::thread::current();
        let report = report_text(
            &panic_message(info.payload()),
            info.location().map(|at| at.to_string()).as_deref(),
            thread.name().unwrap_or("unnamed"),
            &std::backtrace::Backtrace::force_capture().to_string(),
        );
        let path = dir.join(format!("{REPORT_PREFIX}{secs}.log"));
        if fs::write(&path, report).is_ok() {
            fs::write(dir.join(PENDING_MARKER), path.to_string_lossy().as_bytes()).ok();
        }
        previous(info);
    }));
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| message.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_string())
}

fn report_text(message: &str, location: Option<&str>, thread: &str, backtrace: &str) -> String {
    format!(
        "{message}\n\nlocation: {}\nthread: {thread}\nversion: {}\nos: {} {}\nduckdb: {}\n\n{backtrace}\n",
        location.unwrap_or("unknown"),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::storage::library_version(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    pub path: PathBuf,
    pub summary: String,
}

pub fn take_pending() -> Option<CrashReport> {
    take_pending_in(&logs_dir()?)
}

fn take_pending_in(dir: &Path) -> Option<CrashReport> {
    let marker = dir.join(PENDING_MARKER);
    let named = fs::read_to_string(&marker).ok()?;
    fs::remove_file(&marker).ok();
    let path = PathBuf::from(named.trim());
    let summary = fs::read_to_string(&path)
        .ok()?
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    Some(CrashReport { path, summary })
}

fn prune_reports(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let secs = name
                .strip_prefix(REPORT_PREFIX)?
                .strip_suffix(".log")?
                .parse()
                .ok()?;
            Some((secs, entry.path()))
        })
        .collect();
    reports.sort();
    let drop_n = reports.len().saturating_sub(keep);
    for (_, path) in reports.into_iter().take(drop_n) {
        fs::remove_file(path).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_crash_{label}_{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_pending_crash_is_told_once_with_its_first_line() {
        let dir = temp_dir("pending");
        let report = dir.join("crash-5.log");
        fs::write(
            &report,
            report_text("index out of bounds", Some("src/a.rs:1:2"), "main", ""),
        )
        .unwrap();
        fs::write(
            dir.join(PENDING_MARKER),
            report.to_string_lossy().as_bytes(),
        )
        .unwrap();
        assert_eq!(
            take_pending_in(&dir),
            Some(CrashReport {
                path: report,
                summary: "index out of bounds".into()
            })
        );
        assert_eq!(take_pending_in(&dir), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_newest_reports_are_kept() {
        let dir = temp_dir("prune");
        for secs in [30, 100, 9, 2000] {
            fs::write(dir.join(format!("crash-{secs}.log")), "x").unwrap();
        }
        fs::write(dir.join(LOG_FILE), "x").unwrap();
        prune_reports(&dir, 2);
        let mut left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, ["crash-100.log", "crash-2000.log", "ducklocal.log"]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn logs_dir_override_uses_non_empty_env_value() {
        let custom = PathBuf::from("/tmp/ducklocal-isolated-crash");
        assert_eq!(
            resolve_logs_dir(Some(custom.as_os_str().to_os_string())),
            Some(custom.join("logs"))
        );
        assert_eq!(
            resolve_logs_dir(Some(std::ffi::OsString::new())),
            resolve_logs_dir(None)
        );
    }
}
