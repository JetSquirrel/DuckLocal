//! A notebook's result cache: each SQL cell's last result, kept on this
//! machine so that reopening the notebook shows it again without running
//! anything.
//!
//! The run record (`super::run`) travels with the notebook and holds no rows;
//! this holds the rows, so it never sits beside the notebook. It lives in the
//! app's cache folder, one folder per notebook (named by a hash of its path),
//! one result per cell's text (named by a hash of the SQL that made it): an
//! edited cell finds nothing, rather than a result its SQL no longer makes.
//! SQL that may hold a credential is not cached, as it is not hashed.
//!
//! A result is kept as the window shows it — each value as the text the
//! grid draws — so a cached result reads back cell for cell as it was. It is
//! Parquet, compressed, with a JSON file beside it for its columns, which can
//! repeat a name Parquet cannot. A SQL NULL is a Parquet null and the text
//! `NULL` a string, so the two stay apart. The whole cache is held under a
//! size cap, the results looked at least recently going first; deleting it
//! loses nothing but the time to run the cells again.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::compute::query::{ColumnKind, ColumnMeta, QueryResult};
use crate::context::catalog::lineage;

/// The most the cache holds before the oldest results go.
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// The format of a result's JSON file.
const VERSION: u32 = 1;

/// The cache's folder: `<app cache>/notebook-results`.
#[cfg(not(test))]
fn root() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "DuckLocal")
        .map(|dirs| dirs.cache_dir().join("notebook-results"))
}

/// A test's runs cache apart from the person's.
#[cfg(test)]
fn root() -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!(
        "ducklocal-test-notebook-results-{}",
        std::process::id()
    )))
}

/// The folder for the notebook at `notebook`, under `root`.
fn notebook_dir(root: &Path, notebook: &Path) -> PathBuf {
    let path = std::path::absolute(notebook).unwrap_or_else(|_| notebook.to_path_buf());
    let key = lineage::hash(path.to_string_lossy().as_bytes());
    root.join(&key[..32])
}

/// Where a result of `sql` lives: its Parquet and JSON files' shared stem.
/// `None` for SQL that may hold a credential.
fn stem(root: &Path, notebook: &Path, sql: &str) -> Option<PathBuf> {
    let hash = lineage::safe_hash(sql)?;
    Some(notebook_dir(root, notebook).join(&hash[..32]))
}

/// Keep `result`, which `sql` returned in the notebook at `notebook`.
pub(crate) fn store(notebook: &Path, sql: &str, result: &QueryResult) -> Result<(), String> {
    let root = root().ok_or("no cache folder")?;
    store_in(&root, notebook, sql, result)?;
    evict(&root, MAX_CACHE_BYTES);
    Ok(())
}

/// The result `sql` last returned in the notebook at `notebook`, if kept.
pub(crate) fn load(notebook: &Path, sql: &str) -> Option<QueryResult> {
    load_in(&root()?, notebook, sql)
}

fn kind_name(kind: &ColumnKind) -> &'static str {
    match kind {
        ColumnKind::Numeric => "numeric",
        ColumnKind::Text => "text",
        ColumnKind::Boolean => "boolean",
        ColumnKind::Temporal => "temporal",
        ColumnKind::Other => "other",
    }
}

fn kind_of(name: &str) -> ColumnKind {
    match name {
        "numeric" => ColumnKind::Numeric,
        "text" => ColumnKind::Text,
        "boolean" => ColumnKind::Boolean,
        "temporal" => ColumnKind::Temporal,
        _ => ColumnKind::Other,
    }
}

fn store_in(root: &Path, notebook: &Path, sql: &str, result: &QueryResult) -> Result<(), String> {
    let stem = stem(root, notebook, sql).ok_or("its SQL may hold credentials")?;
    let dir = stem.parent().unwrap_or(root);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let parquet = stem.with_extension("parquet");
    let partial = stem.with_extension("parquet.partial");
    write_parquet(&partial, result).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &parquet).map_err(|e| format!("{}: {e}", parquet.display()))?;
    let meta = json!({
        "version": VERSION,
        "columns": result
            .columns
            .iter()
            .map(|c| json!({"name": c.name, "duck_type": c.duck_type, "kind": kind_name(&c.kind)}))
            .collect::<Vec<_>>(),
        "rows": result.rows.len(),
        "truncated": result.truncated,
        "elapsed_ms": result.elapsed_ms as u64,
        "saved_at": lineage::now(),
    });
    let json_path = stem.with_extension("json");
    std::fs::write(&json_path, meta.to_string())
        .map_err(|e| format!("{}: {e}", json_path.display()))
}

/// The rows, one VARCHAR column each (`c0`, `c1`, …): a SQL NULL as null.
fn write_parquet(path: &Path, result: &QueryResult) -> duckdb::Result<()> {
    let conn = duckdb::Connection::open_in_memory()?;
    let width = result.columns.len().max(1);
    let columns: Vec<String> = (0..width).map(|ix| format!("c{ix} VARCHAR")).collect();
    conn.execute_batch(&format!("CREATE TABLE r ({})", columns.join(", ")))?;
    {
        let mut appender = conn.appender("r")?;
        for (row_ix, row) in result.rows.iter().enumerate() {
            let cells = (0..width).map(|ix| {
                row.get(ix)
                    .filter(|_| !result.is_sql_null(row_ix, ix))
                    .map(String::as_str)
            });
            appender.append_row(duckdb::appender_params_from_iter(cells))?;
        }
        appender.flush()?;
    }
    conn.execute_batch(&format!(
        "COPY r TO {} (FORMAT parquet, COMPRESSION zstd)",
        crate::sql::literal(&path.to_string_lossy())
    ))
}

fn load_in(root: &Path, notebook: &Path, sql: &str) -> Option<QueryResult> {
    let stem = stem(root, notebook, sql)?;
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(stem.with_extension("json")).ok()?).ok()?;
    if meta["version"] != json!(VERSION) {
        return None;
    }
    let columns: Vec<ColumnMeta> = meta["columns"]
        .as_array()?
        .iter()
        .map(|c| ColumnMeta {
            name: c["name"].as_str().unwrap_or_default().to_string(),
            duck_type: c["duck_type"].as_str().unwrap_or_default().to_string(),
            kind: kind_of(c["kind"].as_str().unwrap_or_default()),
        })
        .collect();
    let parquet = stem.with_extension("parquet");
    let conn = duckdb::Connection::open_in_memory().ok()?;
    let mut statement = conn
        .prepare(&format!(
            "SELECT * FROM read_parquet({})",
            crate::sql::literal(&parquet.to_string_lossy())
        ))
        .ok()?;
    let width = columns.len();
    let mut rows = Vec::new();
    let mut text_nulls = std::collections::HashSet::new();
    let mut read = statement.query([]).ok()?;
    while let Some(row) = read.next().ok()? {
        let mut cells = Vec::with_capacity(width);
        for ix in 0..width {
            let cell: Option<String> = row.get(ix).ok()?;
            match cell {
                Some(text) => {
                    if text == "NULL" {
                        text_nulls.insert((rows.len(), ix));
                    }
                    cells.push(text);
                }
                None => cells.push("NULL".to_string()),
            }
        }
        rows.push(cells);
    }
    if Some(rows.len() as u64) != meta["rows"].as_u64() {
        return None;
    }
    // Looked at: the last to go when the cache is over its cap.
    let now = std::time::SystemTime::now();
    for path in [&parquet, &stem.with_extension("json")] {
        if let Ok(file) = std::fs::File::options().write(true).open(path) {
            let _ = file.set_modified(now);
        }
    }
    Some(QueryResult {
        columns,
        rows,
        elapsed_ms: meta["elapsed_ms"].as_u64().unwrap_or(0) as u128,
        truncated: meta["truncated"] == json!(true),
        text_nulls,
    })
}

/// Delete the least recently used results until the cache under `root`
/// holds at most `cap` bytes. A result's two files go together.
fn evict(root: &Path, cap: u64) {
    let mut results: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    let notebooks = std::fs::read_dir(root).into_iter().flatten().flatten();
    for notebook in notebooks {
        for file in std::fs::read_dir(notebook.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = file.path();
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            total += metadata.len();
            if path.extension().is_some_and(|ext| ext == "parquet") {
                let json = std::fs::metadata(path.with_extension("json"))
                    .map(|m| m.len())
                    .unwrap_or(0);
                let used = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
                results.push((used, metadata.len() + json, path));
            }
        }
    }
    results.sort();
    for (_, size, path) in results {
        if total <= cap {
            break;
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("json"));
        total = total.saturating_sub(size);
    }
    // A notebook folder left empty goes too.
    for notebook in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let _ = std::fs::remove_dir(notebook.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_cache_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn result() -> QueryResult {
        let column = |name: &str, kind| ColumnMeta {
            name: name.into(),
            duck_type: "Varchar".into(),
            kind,
        };
        QueryResult {
            // A repeated name, which Parquet alone could not keep.
            columns: vec![
                column("n", ColumnKind::Numeric),
                column("n", ColumnKind::Text),
            ],
            rows: vec![
                vec!["1".into(), "NULL".into()],
                vec!["NULL".into(), "a, b".into()],
            ],
            elapsed_ms: 12,
            truncated: true,
            // The second row's first cell is the text NULL, the first row's
            // second a SQL NULL.
            text_nulls: [(1, 0)].into_iter().collect(),
        }
    }

    #[test]
    fn a_result_reads_back_as_it_was_shown() {
        let root = scratch("roundtrip");
        let notebook = root.join("n.sql");
        let sql = "SELECT 1 AS n";
        store_in(&root, &notebook, sql, &result()).unwrap();
        let back = load_in(&root, &notebook, sql).unwrap();
        let names: Vec<&str> = back.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["n", "n"]);
        assert_eq!(back.columns[0].kind, ColumnKind::Numeric);
        assert_eq!(back.rows, result().rows);
        assert!(back.is_sql_null(0, 1));
        assert!(!back.is_sql_null(1, 0));
        assert!(back.truncated);
        assert_eq!(back.elapsed_ms, 12);
    }

    #[test]
    fn an_edited_cell_or_another_notebook_finds_nothing() {
        let root = scratch("keys");
        let notebook = root.join("n.sql");
        store_in(&root, &notebook, "SELECT 1", &result()).unwrap();
        assert!(load_in(&root, &notebook, "SELECT 2").is_none());
        assert!(load_in(&root, &root.join("other.sql"), "SELECT 1").is_none());
        // Credentials are never a key.
        let secret = "SELECT 'x' AS password";
        assert!(store_in(&root, &notebook, secret, &result()).is_err());
    }

    #[test]
    fn the_cache_keeps_under_its_cap_oldest_first() {
        let root = scratch("evict");
        let notebook = root.join("n.sql");
        store_in(&root, &notebook, "SELECT 1", &result()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        store_in(&root, &notebook, "SELECT 2", &result()).unwrap();
        let one = std::fs::read_dir(notebook_dir(&root, &notebook))
            .unwrap()
            .flatten()
            .map(|f| f.metadata().unwrap().len())
            .max()
            .unwrap();
        // Room for about one result: the older goes.
        evict(&root, one * 3);
        assert!(load_in(&root, &notebook, "SELECT 1").is_none());
        assert!(load_in(&root, &notebook, "SELECT 2").is_some());
        evict(&root, 0);
        assert!(!notebook_dir(&root, &notebook).exists());
    }
}
