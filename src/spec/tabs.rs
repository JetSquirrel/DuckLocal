//! Persistence for open `.dash` dashboard tabs across launches.

use std::path::{Path, PathBuf};

use crate::i18n::trf;

/// Persisted dashboard tab (field names are the stored JSON schema).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenDocument {
    pub path: String,
    pub title: String,
}

impl OpenDocument {
    pub fn new(path: PathBuf, title: impl Into<String>) -> Self {
        Self {
            path: path.to_string_lossy().into_owned(),
            title: title.into(),
        }
    }
}

pub const EXTENSION: &str = "dash";
pub const SETTING: &str = "dashboard_tabs";

pub fn is_spec(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION))
}

pub fn split(paths: Vec<String>) -> (Vec<PathBuf>, Vec<String>) {
    let (mut specs, mut rest) = (Vec::new(), Vec::new());
    for path in paths {
        let expanded = PathBuf::from(crate::db::expand_tilde(&path));
        if is_spec(&expanded) {
            specs.push(expanded);
        } else {
            rest.push(path);
        }
    }
    (specs, rest)
}

pub fn title_for(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub specs: Vec<OpenDocument>,
    pub problems: Vec<String>,
}

pub fn keep_available(specs: Vec<OpenDocument>) -> Restored {
    let mut restored = Restored::default();
    for spec in specs {
        if is_spec(Path::new(&spec.path)) {
            restored.specs.push(spec);
        } else {
            restored
                .problems
                .push(trf("dashboard.restore.gone", &[&spec.path, &spec.title]));
        }
    }
    restored
}

pub fn remember(specs: &[OpenDocument]) {
    tracing::info!(count = specs.len(), "Remembering the open dashboards");
    crate::history::set_json_setting(SETTING, specs, "the open dashboards");
}

pub fn restore() -> Restored {
    let specs: Vec<OpenDocument> = crate::history::get_json_setting(SETTING, "the open dashboards");
    let restored = keep_available(specs);
    if !restored.specs.is_empty() || !restored.problems.is_empty() {
        tracing::info!(
            count = restored.specs.len(),
            gone = restored.problems.len(),
            "Restoring the open dashboards"
        );
    }
    restored
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory that removes itself, named for the test that made it.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ducklocal_specs_{label}_{}_{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::remove_dir_all(&path).ok();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn spec(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, "query \"q\" { sql = \"SELECT 1\" }").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_dash_file_is_told_apart_from_the_paths_that_are_data() {
        let directory = TempDir::new("split");
        let spec = directory.spec("sales.dash");
        let csv = directory.spec("sales.csv");
        let missing = directory.0.join("gone.dash");

        let (specs, rest) = split(vec![
            spec.to_string_lossy().to_string(),
            csv.to_string_lossy().to_string(),
            missing.to_string_lossy().to_string(),
        ]);

        assert_eq!(specs, vec![spec]);
        // A non-spec file keeps its data behaviour; a spec that is not there
        // is a mistake to report, not a tab to open.
        assert_eq!(rest.len(), 2);
    }

    #[test]
    fn the_remembered_list_survives_a_round_trip() {
        let specs = vec![OpenDocument::new(
            PathBuf::from("/dash/sales.dash"),
            "Sales",
        )];
        assert_eq!(
            serde_json::from_str::<Vec<OpenDocument>>(&serde_json::to_string(&specs).unwrap())
                .unwrap(),
            specs
        );
    }

    #[test]
    fn restoring_drops_a_spec_that_is_gone() {
        let directory = TempDir::new("restore");
        let present = directory.spec("kept.dash");
        let gone = directory.0.join("gone.dash");

        let restored = keep_available(vec![
            OpenDocument::new(present.clone(), "kept"),
            OpenDocument::new(gone.clone(), "dropped"),
        ]);

        assert_eq!(restored.specs.len(), 1);
        assert_eq!(restored.specs[0].path, present.to_string_lossy());
        assert_eq!(restored.problems.len(), 1);
        assert!(restored.problems[0].contains("dropped"), "{restored:?}");
    }

    #[test]
    fn a_title_is_the_file_stem() {
        assert_eq!(title_for(Path::new("/dash/sales.dash")), "sales");
        assert_eq!(title_for(Path::new("/")), "/");
    }
}
