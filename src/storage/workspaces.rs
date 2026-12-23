//! Named workspaces: separate sets of open tabs, files, databases and
//! history, one of which the window is in.
//!
//! Each is a history store of its own ([`crate::storage::history`]). The
//! default one is the `history.duckdb` every version has used, so there is
//! nothing to migrate and an older version still finds it; the others are
//! `workspaces/<id>.duckdb` beside it. Their names, and which one to open at
//! launch, are app settings. A workspace holds no data files: deleting one
//! deletes its store and nothing else.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, trf};
use crate::storage::{history, settings};

/// The workspace that is always there.
pub const DEFAULT: &str = "default";

/// The app setting with the list, as JSON.
const LIST: &str = "workspaces";
/// The app setting with the id of the one to open at launch.
const AT_LAUNCH: &str = "workspace";

/// The longest name kept, in characters.
const MAX_NAME: usize = 60;

/// The one this process has open, whatever another window chose since.
static CURRENT: Mutex<Option<String>> = Mutex::new(None);

/// One stored entry. The default workspace has one only once it is renamed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    id: String,
    name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
}

fn entries(json: Option<&str>) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = match json {
        Some(json) => serde_json::from_str(json)?,
        None => Vec::new(),
    };
    // An id names a file.
    entries.retain(|entry| {
        !entry.id.is_empty() && entry.id.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    Ok(entries)
}

/// Every workspace, the default one first, the rest in the order made.
pub fn list() -> Vec<Workspace> {
    let stored = settings::get(LIST)
        .and_then(|json| entries(json.as_deref()))
        .unwrap_or_else(|error| {
            // Asked on every draw of the title bar.
            tracing::debug!("Could not read the list of workspaces: {error:#}");
            Vec::new()
        });
    named(stored)
}

fn named(stored: Vec<Entry>) -> Vec<Workspace> {
    let (default, others): (Vec<Entry>, Vec<Entry>) =
        stored.into_iter().partition(|entry| entry.id == DEFAULT);
    let default = Workspace {
        id: DEFAULT.to_string(),
        name: match default.into_iter().next() {
            Some(entry) => entry.name,
            None => tr("workspaces.default").to_string(),
        },
    };
    std::iter::once(default)
        .chain(others.into_iter().map(|entry| Workspace {
            id: entry.id,
            name: entry.name,
        }))
        .collect()
}

/// The id of the workspace this process is in.
pub fn current() -> String {
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| DEFAULT.to_string())
}

fn set_current(id: &str) {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
}

/// Where the store of the workspace to launch into is, noting it as the
/// current one: the one the window was in last, or the default if that is no
/// longer listed.
pub(super) fn launch_into() -> Result<PathBuf> {
    let id = settings::get(AT_LAUNCH)
        .ok()
        .flatten()
        .filter(|id| list().iter().any(|workspace| workspace.id == *id))
        .unwrap_or_else(|| DEFAULT.to_string());
    set_current(&id);
    store_path(&id)
}

fn store_path(id: &str) -> Result<PathBuf> {
    let data_dir = history::data_dir()?;
    if id == DEFAULT {
        return Ok(data_dir.join("history.duckdb"));
    }
    let folder = data_dir.join("workspaces");
    std::fs::create_dir_all(&folder)?;
    Ok(folder.join(format!("{id}.duckdb")))
}

/// `name` as it will be kept: trimmed, and not one another workspace has.
fn checked_name(name: &str, taken: &[Workspace], renaming: Option<&str>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!(tr("workspaces.error.no_name"));
    }
    if name.chars().count() > MAX_NAME {
        bail!(trf("workspaces.error.long_name", &[&MAX_NAME.to_string()]));
    }
    let lower = name.to_lowercase();
    if taken
        .iter()
        .any(|other| Some(other.id.as_str()) != renaming && other.name.to_lowercase() == lower)
    {
        bail!(trf("workspaces.error.name_taken", &[name]));
    }
    Ok(name.to_string())
}

/// Add an empty workspace, and answer its id. Its store is made when it is
/// first opened.
pub fn create(name: &str) -> Result<String> {
    let mut id = String::new();
    settings::update(LIST, |json| {
        let mut entries = entries(json)?;
        let name = checked_name(name, &named(entries.clone()), None)?;
        // A store left behind by a workspace whose deletion failed is not
        // taken up by a new one.
        id = (1..)
            .map(|n| format!("w{n}"))
            .find(|id| {
                !entries.iter().any(|entry| entry.id == *id)
                    && store_path(id).is_ok_and(|path| !path.exists())
            })
            .unwrap_or_default();
        entries.push(Entry {
            id: id.clone(),
            name,
        });
        Ok(serde_json::to_string(&entries)?)
    })?;
    Ok(id)
}

pub fn rename(id: &str, name: &str) -> Result<()> {
    settings::update(LIST, |json| {
        let mut entries = entries(json)?;
        let name = checked_name(name, &named(entries.clone()), Some(id))?;
        match entries.iter_mut().find(|entry| entry.id == id) {
            Some(entry) => entry.name = name,
            None if id == DEFAULT => entries.push(Entry {
                id: id.to_string(),
                name,
            }),
            None => bail!(tr("workspaces.error.gone")),
        }
        Ok(serde_json::to_string(&entries)?)
    })
}

/// Delete a workspace and its store. Never the default one, nor one that is
/// open, here or in another DuckLocal.
pub fn delete(id: &str) -> Result<()> {
    if id == DEFAULT || id == current() {
        bail!(tr("workspaces.error.in_use"));
    }
    let path = store_path(id)?;
    if path.exists() {
        // Opening it is how to tell: a process that has it holds its lock.
        if let Err(error) = history::open_store(&path) {
            tracing::warn!("Workspace {id} not deleted: {error:#}");
            bail!(tr("workspaces.error.in_use"));
        }
    }
    settings::update(LIST, |json| {
        let mut entries = entries(json)?;
        entries.retain(|entry| entry.id != id);
        Ok(serde_json::to_string(&entries)?)
    })?;
    for file in [path.clone(), path.with_extension("duckdb.wal")] {
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// A workspace whose store is open, for [`enter`] to move into.
pub(crate) struct Opened {
    id: String,
    store: history::Store,
}

/// Open the store of workspace `id` beside the current one. It fails, and
/// changes nothing, when another DuckLocal is in that workspace.
pub(crate) fn open(id: &str) -> Result<Opened> {
    if !list().iter().any(|workspace| workspace.id == id) {
        bail!(tr("workspaces.error.gone"));
    }
    Ok(Opened {
        id: id.to_string(),
        store: history::open_store(&store_path(id)?)?,
    })
}

/// Move this process into a workspace. From here on the history store is
/// that workspace's, and every task started before is refused by it.
pub(crate) fn enter(opened: Opened) -> Result<()> {
    history::replace(opened.store)?;
    set_current(&opened.id);
    if let Err(error) = settings::set(AT_LAUNCH, &opened.id) {
        tracing::warn!("The workspace to launch into was not saved: {error:#}");
    }
    Ok(())
}

/// Back to not having opened one, for the next test.
#[cfg(test)]
pub(super) fn forget_current() {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::epoch::Epoch;
    use crate::storage::history::with_test_data_dir;

    fn names() -> Vec<String> {
        list().into_iter().map(|workspace| workspace.name).collect()
    }

    fn go(id: &str) {
        enter(open(id).unwrap()).unwrap();
    }

    #[test]
    fn each_workspace_keeps_its_own_state_and_shares_the_settings() {
        let _guard = history::test_guard();
        with_test_data_dir(|_| {
            history::set_setting("query_tabs", "the default one's").unwrap();
            settings::set("ui_size", "large").unwrap();

            let id = create("Audit").unwrap();
            go(&id);
            assert_eq!(current(), id);
            assert_eq!(history::get_setting("query_tabs").unwrap(), None);
            assert_eq!(settings::get("ui_size").unwrap().unwrap(), "large");
            history::set_setting("query_tabs", "the audit's").unwrap();

            go(DEFAULT);
            assert_eq!(
                history::get_setting("query_tabs").unwrap().unwrap(),
                "the default one's"
            );
            go(&id);
            assert_eq!(
                history::get_setting("query_tabs").unwrap().unwrap(),
                "the audit's"
            );
        });
    }

    #[test]
    fn the_next_launch_is_in_the_same_workspace() {
        let _guard = history::test_guard();
        with_test_data_dir(|relaunch| {
            let id = create("Audit").unwrap();
            go(&id);
            history::set_setting("query_tabs", "the audit's").unwrap();
            relaunch();
            assert_eq!(current(), id);
            assert_eq!(
                history::get_setting("query_tabs").unwrap().unwrap(),
                "the audit's"
            );

            // One that is no longer listed: the default one, not a failure.
            settings::set(LIST, "[]").unwrap();
            relaunch();
            assert_eq!(current(), DEFAULT);
        });
    }

    #[test]
    fn a_task_from_the_last_workspace_cannot_write_to_this_one() {
        let _guard = history::test_guard();
        with_test_data_dir(|_| {
            let before = Epoch::now();
            before
                .run(|| history::set_setting("query_tabs", "old"))
                .unwrap();
            go(&create("Audit").unwrap());

            assert!(before
                .run(|| history::set_setting("query_tabs", "late"))
                .is_err());
            assert_eq!(history::get_setting("query_tabs").unwrap(), None);
            Epoch::now()
                .run(|| history::set_setting("query_tabs", "new"))
                .unwrap();
        });
    }

    #[test]
    fn names_are_trimmed_unique_and_not_empty() {
        let _guard = history::test_guard();
        with_test_data_dir(|_| {
            let id = create("  Audit ").unwrap();
            assert_eq!(names(), [tr("workspaces.default"), "Audit"]);
            assert!(create("audit").is_err());
            assert!(create(" ").is_err());
            assert!(create(&"x".repeat(MAX_NAME + 1)).is_err());

            // Its own name in another case is no clash.
            rename(&id, "AUDIT").unwrap();
            rename(DEFAULT, "Daily").unwrap();
            assert_eq!(names(), ["Daily", "AUDIT"]);
            assert!(rename(DEFAULT, "audit").is_err());
            assert!(rename("w99", "Other").is_err());
        });
    }

    #[test]
    fn deleting_removes_the_store_but_not_one_in_use() {
        let _guard = history::test_guard();
        with_test_data_dir(|_| {
            let id = create("Audit").unwrap();
            go(&id);
            let path = store_path(&id).unwrap();
            assert!(path.exists());
            assert!(delete(&id).is_err());
            assert!(delete(DEFAULT).is_err());

            go(DEFAULT);
            delete(&id).unwrap();
            assert!(!path.exists());
            assert_eq!(names(), [tr("workspaces.default")]);
            assert!(open(&id).is_err());
        });
    }

    #[test]
    fn a_list_this_build_cannot_read_is_not_overwritten() {
        let _guard = history::test_guard();
        with_test_data_dir(|_| {
            settings::set(LIST, "not json").unwrap();
            assert_eq!(names(), [tr("workspaces.default")]);
            assert!(create("Audit").is_err());
            assert_eq!(settings::get(LIST).unwrap().unwrap(), "not json");

            // An id is a file name, so one that could leave the folder is not
            // an id.
            settings::set(LIST, r#"[{"id": "../x", "name": "Out"}]"#).unwrap();
            assert_eq!(names(), [tr("workspaces.default")]);
        });
    }
}
