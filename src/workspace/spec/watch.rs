//! Watching a `.dash` file for edits made outside the window.
//!
//! A file stamp polled on a GPUI timer, with a debounce so a save that
//! rewrites the file several times at once is one reload rather than several.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How often the file is stamped.
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How long the file has to sit still before a change is acted on. An editor
/// that writes through a rename lands inside one window.
pub const DEBOUNCE: Duration = Duration::from_millis(200);

/// One file's size and modification time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<SystemTime>,
    digest: Option<[u8; 32]>,
}

impl FileStamp {
    /// Stamp one file. A missing or unreadable file stamps as `len` zero and
    /// no mtime, so it appearing later is a change like any other.
    pub fn capture(path: &Path) -> Self {
        Self::refresh(path, None)
    }

    /// Stamp one file, reusing `prev`'s content digest when its size and
    /// modification time are unchanged so polling does not re-read idle files.
    pub fn refresh(path: &Path, prev: Option<&Self>) -> Self {
        use sha2::{Digest, Sha256};
        let meta = std::fs::metadata(path).ok();
        let len = meta.as_ref().map_or(0, |d| d.len());
        let modified = meta.as_ref().and_then(|d| d.modified().ok());
        if let (Some(prev), Some(mtime)) = (prev, modified) {
            if prev.path == path
                && prev.len == len
                && prev.modified == Some(mtime)
                && prev.digest.is_some()
            {
                return Self {
                    path: path.to_path_buf(),
                    len,
                    modified,
                    digest: prev.digest,
                };
            }
        }
        let file = meta
            .as_ref()
            .filter(|m| m.is_file())
            .and_then(|_| std::fs::File::open(path).ok());
        let digest = file.and_then(|mut file| {
            let mut hash = Sha256::new();
            std::io::copy(&mut file, &mut hash).ok()?;
            Some(hash.finalize().into())
        });
        Self {
            path: path.to_path_buf(),
            digest,
            len,
            modified,
        }
    }
}

/// Fires `true` once a file has remained unchanged for [`DEBOUNCE`] after a change burst.
#[derive(Debug, Default)]
pub struct Debounce {
    changed_at: Option<Instant>,
}

impl Debounce {
    pub fn new() -> Self {
        Self::default()
    }

    /// `changed` is this poll's answer. `true` means "reload now".
    pub fn observe(&mut self, now: Instant, changed: bool) -> bool {
        if changed {
            self.changed_at = Some(now);
            return false;
        }
        match self.changed_at {
            Some(at) if now.duration_since(at) >= DEBOUNCE => {
                self.changed_at = None;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary directory that removes itself. Tests here run in parallel,
    /// so the name carries the test's own label.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ducklocal_watch_{label}_{}_{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::remove_dir_all(&path).ok();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, relative: &str, contents: &str) {
            let path = self.0.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, contents).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn equal_sized_edits_with_the_same_mtime_change_the_stamp() {
        let dir = TempDir::new("same_mtime");
        let path = dir.path().join("q.dash");
        dir.write("q.dash", "abc");
        let before = FileStamp::capture(&path);
        dir.write("q.dash", "xyz");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(before.modified.unwrap())
            .unwrap();
        let after = FileStamp::capture(&path);
        assert_eq!(after.modified, before.modified);
        assert_ne!(before, after);

        // `refresh` takes the (len, modified) fast-path without re-reading the file.
        let cached = FileStamp::refresh(&path, Some(&before));
        assert_eq!(cached, before);

        // Once metadata changes, `refresh` re-hashes and detects the edit.
        dir.write("q.dash", "xyzw");
        let changed = FileStamp::refresh(&path, Some(&before));
        assert_ne!(changed, before);
    }

    #[test]
    fn a_single_file_stamps_and_changes() {
        let dir = TempDir::new("filestamp");
        dir.write("spec.dash", "plot \"p\" {}");

        let before = FileStamp::capture(&dir.path().join("spec.dash"));
        assert_eq!(before.len, 11);
        assert_eq!(before, FileStamp::capture(&dir.path().join("spec.dash")));

        dir.write("spec.dash", "plot \"p\" { x = 1 }");
        assert_ne!(before, FileStamp::capture(&dir.path().join("spec.dash")));

        // A missing file stamps as zero-length without failing.
        let gone = FileStamp::capture(&dir.path().join("gone.dash"));
        assert_eq!(gone.len, 0);
        assert_eq!(gone.modified, None);
    }

    #[test]
    fn one_burst_of_changes_fires_one_reload() {
        let start = Instant::now();
        let mut debounce = Debounce::new();

        // The change itself is not the reload: the writes are still landing.
        assert!(!debounce.observe(start, true));
        assert!(!debounce.observe(start + POLL_INTERVAL, true));

        // The file has been stable for a full debounce window.
        assert!(debounce.observe(start + POLL_INTERVAL * 2, false));
        // And not a second time for the same burst.
        assert!(!debounce.observe(start + POLL_INTERVAL * 3, false));
    }

    #[test]
    fn a_lone_change_waits_out_the_debounce() {
        let start = Instant::now();
        let mut debounce = Debounce::new();

        assert!(!debounce.observe(start, true));
        // Stable, but not yet for long enough.
        assert!(!debounce.observe(start + Duration::from_millis(100), false));
        assert!(debounce.observe(start + DEBOUNCE, false));
    }

    #[test]
    fn a_second_save_after_a_reload_is_a_second_reload() {
        let start = Instant::now();
        let mut debounce = Debounce::new();

        assert!(!debounce.observe(start, true));
        assert!(debounce.observe(start + DEBOUNCE, false));

        let later = start + Duration::from_secs(5);
        assert!(!debounce.observe(later, true));
        assert!(debounce.observe(later + DEBOUNCE, false));
    }

    #[test]
    fn an_idle_file_never_fires() {
        let start = Instant::now();
        let mut debounce = Debounce::new();
        for tick in 0..20 {
            assert!(!debounce.observe(start + POLL_INTERVAL * tick, false));
        }
    }
}
