//! Recently opened `.dash` dashboards persisted in the settings store.

use std::path::Path;

use serde::{Deserialize, Serialize};

const SETTING: &str = "recent_documents";
const MAX: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecentKind {
    Dashboard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentDocument {
    pub path: String,
    pub kind: RecentKind,
    pub title: String,
}

/// Whether two paths resolve to the same file (canonicalized when both exist, else literal equality).
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn upsert(documents: &mut Vec<RecentDocument>, document: RecentDocument) {
    let path = Path::new(&document.path);
    documents.retain(|d| !same_file(Path::new(&d.path), path));
    documents.insert(0, document);
    documents.truncate(MAX);
}

pub fn add(path: &Path, kind: RecentKind, title: &str) {
    let mut documents = list();
    upsert(
        &mut documents,
        RecentDocument {
            path: path.to_string_lossy().into_owned(),
            kind,
            title: title.to_string(),
        },
    );
    crate::history::set_json_setting(SETTING, &documents, "the recent document");
}

pub fn list() -> Vec<RecentDocument> {
    let documents = match crate::history::get_setting(SETTING) {
        Ok(Some(json)) => parse(&json),
        _ => Vec::new(),
    };
    let mut kept: Vec<RecentDocument> = Vec::with_capacity(documents.len());
    for document in documents {
        let path = Path::new(&document.path);
        if !kept.iter().any(|k| same_file(Path::new(&k.path), path)) {
            kept.push(document);
        }
    }
    kept
}

/// Parse entry-by-entry so retired kinds (e.g. old `app` entries) are dropped individually.
fn parse(json: &str) -> Vec<RecentDocument> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect()
}

pub fn remove(path: &str) {
    let mut documents = list();
    documents.retain(|d| d.path != path);
    crate::history::set_json_setting(SETTING, &documents, "the recent document");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(path: &str) -> RecentDocument {
        RecentDocument {
            path: path.to_string(),
            kind: RecentKind::Dashboard,
            title: path.to_string(),
        }
    }

    #[test]
    fn reopening_a_document_moves_it_to_the_front_without_duplicating_it() {
        let mut documents = vec![document("/a"), document("/b")];
        upsert(&mut documents, document("/b"));
        let paths: Vec<&str> = documents.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, vec!["/b", "/a"]);
    }

    #[test]
    fn two_spellings_of_one_file_are_one_entry() {
        let dir = std::env::temp_dir().join(format!("ducklocal_recents_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("d.dash");
        std::fs::write(&file, "").unwrap();
        // The same file through a `..` detour.
        let detour = dir.join("sub").join("..").join("d.dash");
        let mut documents = vec![document(&file.to_string_lossy())];
        upsert(&mut documents, document(&detour.to_string_lossy()));
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].path, detour.to_string_lossy());
        assert!(!same_file(&file, &dir.join("other.dash")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_list_holds_at_most_max_entries() {
        let mut documents = Vec::new();
        for index in 0..MAX + 5 {
            upsert(&mut documents, document(&format!("/{index}")));
        }
        assert_eq!(documents.len(), MAX);
        assert_eq!(documents[0].path, format!("/{}", MAX + 4));
        assert!(documents.iter().all(|d| d.path != "/0"));
    }

    #[test]
    fn an_entry_of_a_retired_kind_is_dropped_alone() {
        let json = r#"[
            {"path": "/apps/sales", "kind": "app", "title": "sales"},
            {"path": "/d/usage.dash", "kind": "dashboard", "title": "usage"}
        ]"#;
        let paths: Vec<String> = parse(json).into_iter().map(|d| d.path).collect();
        assert_eq!(paths, vec!["/d/usage.dash"]);
        assert!(parse("not json").is_empty());
    }
}
