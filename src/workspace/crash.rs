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

pub fn logs_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "DuckLocal").map(|dirs| dirs.data_dir().join("logs"))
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
    // Serialize rotation across launches; an unsuccessful rotation must never truncate
    // a log still in use by another process. Appending also keeps small logs together.
    let rotation = File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(dir.join("rotation.lock"))
        .ok()?;
    rotation.lock().ok()?;
    if fs::metadata(&log).is_ok_and(|meta| meta.len() >= 8 * 1024 * 1024) {
        fs::rename(&log, dir.join(PREVIOUS_LOG_FILE)).ok();
    }
    File::options().create(true).append(true).open(log).ok()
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
        if let Ok(path) = write_report(&dir, secs, &report) {
            fs::write(dir.join(PENDING_MARKER), path.to_string_lossy().as_bytes()).ok();
        }
        previous(info);
    }));
}

fn write_report(dir: &Path, secs: u64, report: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "{REPORT_PREFIX}{secs}-{}-{n}.log",
            std::process::id()
        ));
        match File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(report.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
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
        crate::storage::duckdb_file::library_version(),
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
    let pending = fs::read_to_string(dir.join(PENDING_MARKER))
        .ok()
        .map(|p| PathBuf::from(p.trim()));
    let mut reports: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let secs = name
                .strip_prefix(REPORT_PREFIX)?
                .strip_suffix(".log")?
                .split('-')
                .next()?
                .parse()
                .ok()?;
            Some((secs, entry.path()))
        })
        .collect();
    reports.sort();
    let drop_n = reports.len().saturating_sub(keep);
    for (_, path) in reports.into_iter().take(drop_n) {
        if pending.as_ref() != Some(&path) {
            fs::remove_file(path).ok();
        }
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
    fn contemporaneous_reports_are_distinct_and_pending_survives_pruning() {
        let dir = temp_dir("clock");
        let a = write_report(&dir, 1, "first").unwrap();
        let b = write_report(&dir, 1, "second").unwrap();
        assert_ne!(a, b);
        fs::write(dir.join(PENDING_MARKER), a.to_string_lossy().as_bytes()).unwrap();
        prune_reports(&dir, 0);
        assert_eq!(take_pending_in(&dir).unwrap().summary, "first");
        assert!(!b.exists());
        fs::remove_dir_all(dir).unwrap();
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
    fn a_second_log_writer_preserves_the_first_writers_messages() {
        use std::io::Write;
        let dir = temp_dir("two_writers");
        let mut first = open_log(&dir).unwrap();
        writeln!(first, "first").unwrap();
        let mut second = open_log(&dir).unwrap();
        writeln!(second, "second").unwrap();
        writeln!(first, "third").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(LOG_FILE)).unwrap(),
            "first\nsecond\nthird\n"
        );
        drop((first, second));
        fs::remove_dir_all(dir).unwrap();
    }
}
