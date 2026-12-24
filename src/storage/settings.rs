//! App-wide settings: how DuckLocal itself behaves, whatever is open in it.
//! One small JSON file, `settings.json`, in the app data directory.
//!
//! What belongs to the work at hand (its tabs, files, databases, history)
//! stays in [`crate::storage::history`]. The two are apart so that the app can
//! open another history store without losing its language or its size.
//!
//! Blocking, as the history store is, but a read is a lookup in memory.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;

/// The app-wide keys that were rows of the history store's `settings` table
/// up to 0.8; [`init`] brings them from there once.
const CARRIED: [&str; 10] = [
    "extensions_at_launch",
    "guide_done",
    "language",
    "live_preview",
    "map_tile_url",
    "map_tiles",
    "setup_offered",
    "sidebar_collapsed",
    "ui_size",
    "update_check",
];

/// The rest of the app-wide keys.
const OWN: [&str; 3] = ["unsigned_extensions", "workspace", "workspaces"];

fn is_key(key: &str) -> bool {
    CARRIED.contains(&key) || OWN.contains(&key)
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Settings {
    version: u32,
    /// The history store's settings have been brought over. False until that
    /// store could be read, so that a launch that could not is not the last.
    #[serde(default)]
    carried_over: bool,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

struct Store {
    /// `None` keeps the settings in memory, for tests.
    path: Option<PathBuf>,
    settings: Settings,
}

impl Store {
    /// Read `path`; a file that is not there yet is no settings. One that
    /// cannot be read, or that a newer version wrote, is an error and is left
    /// as it is.
    fn open(path: PathBuf) -> Result<Self> {
        let settings = read(&path)?;
        Ok(Self {
            path: Some(path),
            settings,
        })
    }

    /// Change the settings and write them. The file is read again first: a
    /// second DuckLocal may have changed another setting since.
    fn change(&mut self, change: impl FnOnce(&mut Settings) -> Result<()>) -> Result<()> {
        let mut settings = match &self.path {
            Some(path) => read(path)?,
            None => self.settings.clone(),
        };
        change(&mut settings)?;
        if let Some(path) = &self.path {
            write(path, &settings)?;
        }
        self.settings = settings;
        Ok(())
    }

    /// Bring over what `old` holds, once. A setting already made here is
    /// newer and stays. An `old` that cannot be read leaves it for next time.
    fn carry_over(&mut self, old: impl Fn(&str) -> Result<Option<String>>) -> Result<()> {
        if self.settings.carried_over {
            return Ok(());
        }
        let mut found = Vec::new();
        for key in CARRIED {
            if let Some(value) = old(key)? {
                found.push((key, value));
            }
        }
        self.change(|settings| {
            for (key, value) in found {
                settings.values.entry(key.to_string()).or_insert(value);
            }
            settings.carried_over = true;
            Ok(())
        })
    }
}

fn read(path: &Path) -> Result<Settings> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Settings {
                version: VERSION,
                ..Default::default()
            })
        }
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let settings: Settings =
        serde_json::from_str(&text).with_context(|| path.display().to_string())?;
    if settings.version > VERSION {
        return Err(anyhow!(
            "{}: settings version {} is newer than supported version {VERSION}",
            path.display(),
            settings.version
        ));
    }
    Ok(settings)
}

/// Written beside the file and renamed over it, so a crash part way leaves
/// the old settings rather than half a file.
fn write(path: &Path, settings: &Settings) -> Result<()> {
    let staged = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = std::fs::write(&staged, serde_json::to_vec_pretty(settings)?)
        .and_then(|()| std::fs::rename(&staged, path));
    if written.is_err() {
        std::fs::remove_file(&staged).ok();
    }
    written.with_context(|| path.display().to_string())
}

/// Read the settings, unless they have been.
pub(super) fn load() -> Result<()> {
    let mut guard = STORE
        .lock()
        .map_err(|e| anyhow!("Settings lock poisoned: {e}"))?;
    if guard.is_none() {
        *guard = Some(Store::open(
            crate::storage::history::data_dir()?.join("settings.json"),
        )?);
    }
    Ok(())
}

/// Read the settings, and the first time bring over those of the history
/// store: call it after [`crate::storage::history::init`]. A later call does
/// so if that store could not be read before, and is otherwise nothing. Only
/// the default workspace's store ever held them.
pub fn init() -> Result<()> {
    load()?;
    if crate::storage::workspaces::current() != crate::storage::workspaces::DEFAULT {
        return Ok(());
    }
    with_store(|store| store.carry_over(crate::storage::history::get_setting))
}

/// Keep the settings in memory, starting from none, or stop doing so.
#[cfg(test)]
pub(crate) fn keep_in_memory(on: bool) {
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = on.then(|| Store {
        path: None,
        settings: Settings {
            version: VERSION,
            carried_over: true,
            values: BTreeMap::new(),
        },
    });
}

fn with_store<T>(f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let mut guard = STORE
        .lock()
        .map_err(|e| anyhow!("Settings lock poisoned: {e}"))?;
    f(guard
        .as_mut()
        .ok_or_else(|| anyhow!("Settings not initialized"))?)
}

/// An app-wide setting (`None` when it was never set).
pub fn get(key: &str) -> Result<Option<String>> {
    debug_assert!(is_key(key), "{key} is not an app-wide setting");
    with_store(|store| Ok(store.settings.values.get(key).cloned()))
}

/// Persist an app-wide setting (replacing any previous value).
pub fn set(key: &str, value: &str) -> Result<()> {
    update(key, |_| Ok(value.to_string()))
}

/// Replace an app-wide setting with what `f` makes of it, reading it as it is
/// on disk now. When `f` fails nothing changes.
pub fn update(key: &str, f: impl FnOnce(Option<&str>) -> Result<String>) -> Result<()> {
    debug_assert!(is_key(key), "{key} is not an app-wide setting");
    with_store(|store| {
        store.change(|settings| {
            let value = f(settings.values.get(key).map(String::as_str))?;
            settings.values.insert(key.to_string(), value);
            Ok(())
        })
    })
}

/// Language to use at startup: the one a person chose, when the settings
/// can be read, otherwise the system's. Never persists anything: only an
/// explicit switch ([`save_current_language`]) does.
pub(crate) fn initial_language() -> crate::i18n::Language {
    match get("language") {
        Ok(Some(code)) => crate::i18n::Language::from_code(&code),
        _ => crate::i18n::detect_system_language(),
    }
}

/// Remember the UI language in use. Blocking (writes the settings file), so
/// the UI thread switches with [`crate::i18n::set_current`] and leaves this
/// to the background. It never sets the language itself: run late, it would
/// undo a newer switch. The language is read under the lock, so of two saves
/// that overlap, the last to write has the newest choice.
pub(crate) fn save_current_language() {
    static SAVING: Mutex<()> = Mutex::new(());
    let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = set("language", crate::i18n::current().code()) {
        tracing::warn!("Failed to persist language setting: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("ducklocal_settings_{name}_{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("settings.json")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn value<'a>(store: &'a Store, key: &str) -> Option<&'a str> {
        store.settings.values.get(key).map(String::as_str)
    }

    fn set_in(store: &mut Store, key: &str, value: &str) {
        store
            .change(|s| {
                s.values.insert(key.into(), value.into());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn a_setting_is_there_the_next_time() {
        let dir = Folder::new("kept");
        let mut store = Store::open(dir.file()).unwrap();
        assert_eq!(value(&store, "language"), None);
        set_in(&mut store, "language", "zh");
        set_in(&mut store, "language", "en");

        let store = Store::open(dir.file()).unwrap();
        assert_eq!(value(&store, "language"), Some("en"));
        // Nothing staged is left beside it.
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn the_history_stores_settings_come_over_once() {
        let dir = Folder::new("carried");
        let mut store = Store::open(dir.file()).unwrap();
        // Made before the old ones could be read: the newer choice.
        set_in(&mut store, "ui_size", "large");
        store
            .carry_over(|key| {
                Ok(match key {
                    "language" => Some("zh".into()),
                    "ui_size" => Some("small".into()),
                    _ => None,
                })
            })
            .unwrap();
        assert_eq!(value(&store, "language"), Some("zh"));
        assert_eq!(value(&store, "ui_size"), Some("large"));

        // Next launch: what the old store says no longer matters.
        let mut store = Store::open(dir.file()).unwrap();
        store
            .carry_over(|_| panic!("the old store was read again"))
            .unwrap();
        assert_eq!(value(&store, "language"), Some("zh"));
    }

    #[test]
    fn a_history_store_that_cannot_be_read_is_tried_again() {
        let dir = Folder::new("retried");
        let mut store = Store::open(dir.file()).unwrap();
        assert!(store.carry_over(|_| Err(anyhow!("locked"))).is_err());
        assert!(!dir.file().exists());
        // A setting made meanwhile does not count as having brought them over.
        set_in(&mut store, "map_tiles", "on");

        let mut store = Store::open(dir.file()).unwrap();
        store
            .carry_over(|key| Ok((key == "language").then(|| "zh".into())))
            .unwrap();
        assert_eq!(value(&store, "language"), Some("zh"));
        assert_eq!(value(&store, "map_tiles"), Some("on"));
    }

    #[test]
    fn two_windows_keep_each_others_changes() {
        let dir = Folder::new("two");
        let mut one = Store::open(dir.file()).unwrap();
        let mut two = Store::open(dir.file()).unwrap();
        set_in(&mut one, "language", "zh");
        set_in(&mut two, "ui_size", "large");
        let store = Store::open(dir.file()).unwrap();
        assert_eq!(value(&store, "language"), Some("zh"));
        assert_eq!(value(&store, "ui_size"), Some("large"));
    }

    #[test]
    fn a_file_this_build_cannot_read_is_left_alone() {
        let dir = Folder::new("unread");
        for text in [
            "{not json",
            r#"{"version": 99, "values": {"language": "zh"}}"#,
        ] {
            std::fs::write(dir.file(), text).unwrap();
            assert!(Store::open(dir.file()).is_err());
            assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), text);
        }
    }
}
