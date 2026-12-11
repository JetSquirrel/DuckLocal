//! The source keeps to its layers: each may use those below it and the
//! shared modules at the crate root, never one above it.
//!
//! ```text
//! workspace   people and agents at work: window, notebooks, dashboards, CLI
//! context     what data means: intent, semantic model, catalog
//! compute     where a query runs: the DuckDB connection, statements, limits
//! storage     where data is kept: files, S3 objects, database files
//! ```
//!
//! The shared modules at `src/*.rs` (text, SQL lexing, arguments, assets)
//! use no layer.
//! What crosses a layer the wrong way today is listed in `KNOWN`, each with
//! why, so the list can only shrink: a new crossing fails, and so does an
//! entry nothing needs any more.
//!
//! The check reads `crate::` paths as text, so three rules keep it honest:
//!
//! - A path names a layer or a shared module, nothing else at the root. A
//!   `use` at the crate root (`main.rs` brings in `workspace::cli`, for one)
//!   is visible to every module, so `crate::cli` would reach the workspace
//!   without naming it.
//! - Paths are written out, not grouped: `crate::{workspace::x, …}` is
//!   refused rather than read.
//! - `KNOWN` allows a file to reach a module, not one item of it: a file
//!   already listed can use more of that module without failing here.
//!
//! `super::` chains that climb to the root are not read; nothing outside a
//! layer's own modules uses one today.
//!
//! A second rule keeps the DuckDB connection inside compute. A file outside
//! it that names `duckdb::` or borrows the connection (`db::with_connection`)
//! runs its SQL on this machine whatever execution target a run chose
//! (`docs/adr/0001-*`). Those files are listed in `RAW` the same way. The
//! rest ask compute by name: the window through functions on its shared
//! connection, a command through its `compute::engine::Engine`, which never
//! hands the connection out.
//!
//! A third keeps compute the one that says where a query ran: outside it,
//! shipped code makes no `Execution` of its own (`Execution::local()`,
//! `Execution { … }`, `Target::Local.execution()`); it may read one, and
//! match on its target to label it. A result's execution comes from the
//! target that ran it, so a run moved to another target cannot go on
//! reporting this machine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LAYERS: [&str; 4] = ["storage", "compute", "context", "workspace"];

/// The modules at the root that every layer may use. A `crate::` path naming
/// anything else at the root is an alias, and fails.
const SHARED: [&str; 9] = [
    "args",
    "assets",
    "duckdb_contract",
    "i18n",
    "perf_probe",
    "sql",
    "test_support",
    "text",
    "windows",
];

/// Test-only modules at the root, and the entry point, may reach any layer.
const UNRANKED: [&str; 4] = [
    "main.rs",
    "duckdb_contract.rs",
    "perf_probe.rs",
    "test_support.rs",
];

/// Crossings that exist today: (file under `src/`, module it reaches, why).
const KNOWN: &[(&str, &str, &str)] = &[];

/// Files outside compute that hold the DuckDB connection today, and what
/// for. Code under `#[cfg(test)]` is not counted: a test may open a database.
const RAW: &[(&str, &str)] = &[(
    "storage/duckdb_file.rs",
    "the file format every connection opens with, and the linked library's version; it opens none",
)];

/// The history store is a DuckDB file of its own, never the query connection.
const OWN_STORE: [&str; 1] = ["storage/history.rs"];

fn rank(layer: &str) -> usize {
    LAYERS.iter().position(|l| *l == layer).unwrap()
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// What a file's `crate::` paths name, outside comments.
#[derive(Debug, Default, PartialEq)]
struct Paths {
    /// Each `crate::<layer>::<module>` as `layer::module`
    /// (`context::catalog::x` keeps its third part).
    layers: BTreeSet<String>,
    /// Each `crate::<name>` whose name is neither a layer nor shared: an
    /// alias that hides which layer it reaches.
    strays: BTreeSet<String>,
    /// A `crate::{…}` group, which this check does not read.
    grouped: bool,
}

fn paths(text: &str) -> Paths {
    let mut found = Paths::default();
    for line in text.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("crate::") {
            rest = &rest[at + "crate::".len()..];
            if rest.trim_start().starts_with('{') {
                found.grouped = true;
                continue;
            }
            let path: Vec<&str> = rest
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
                .next()
                .unwrap_or("")
                .split("::")
                .filter(|part| !part.is_empty())
                .collect();
            let Some(root) = path.first() else { continue };
            if SHARED.contains(root) {
                continue;
            }
            if !LAYERS.contains(root) {
                found.strays.insert(root.to_string());
                continue;
            }
            let take = if path.get(1) == Some(&"catalog") {
                3
            } else {
                2
            };
            found.layers.insert(
                path.iter()
                    .take(take)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("::"),
            );
        }
    }
    found
}

#[test]
fn each_layer_uses_only_those_below_it() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut crossings: BTreeMap<(String, String), ()> = BTreeMap::new();
    let mut aliased: Vec<(String, String)> = Vec::new();
    let mut grouped: Vec<String> = Vec::new();
    for file in &files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if UNRANKED.contains(&rel.as_str()) {
            continue;
        }
        // Shared modules at the root rank below every layer.
        let own = rel
            .split_once('/')
            .map(|(top, _)| top)
            .filter(|top| LAYERS.contains(top))
            .map(|top| rank(top) as isize)
            .unwrap_or(-1);
        let text = std::fs::read_to_string(file).unwrap();
        let found = paths(&text);
        if found.grouped {
            grouped.push(rel.clone());
        }
        aliased.extend(found.strays.into_iter().map(|name| (rel.clone(), name)));
        for target in found.layers {
            let layer = target.split("::").next().unwrap();
            if rank(layer) as isize > own {
                crossings.insert((rel.clone(), target), ());
            }
        }
    }
    assert!(
        grouped.is_empty(),
        "these group paths as `crate::{{…}}`, which this check cannot read: {grouped:?}. Write each path out"
    );
    assert!(
        aliased.is_empty(),
        "these name something at the crate root that is neither a layer nor shared: {aliased:?}. \
         Name the layer it is in (`crate::workspace::cli`, not `crate::cli`), or add a shared module to SHARED"
    );
    let known: BTreeSet<(String, String)> = KNOWN
        .iter()
        .map(|(file, target, _)| (file.to_string(), target.to_string()))
        .collect();
    let new: Vec<_> = crossings.keys().filter(|c| !known.contains(*c)).collect();
    let gone: Vec<_> = known
        .iter()
        .filter(|c| !crossings.contains_key(*c))
        .collect();
    assert!(
        new.is_empty(),
        "these reach a layer above their own: {new:?}. Move the code down, or what it needs up"
    );
    assert!(
        gone.is_empty(),
        "these no longer cross a layer; take them out of KNOWN: {gone:?}"
    );
}

/// The part of a file that ships: everything before its `#[cfg(test)]`
/// module, which by this crate's habit comes last.
fn shipped(text: &str) -> &str {
    let mut at = 0;
    while let Some(found) = text[at..].find("#[cfg(test)]") {
        let after = &text[at + found + "#[cfg(test)]".len()..];
        let item = after.trim_start();
        let line = item.lines().next().unwrap_or("");
        if (line.starts_with("mod ") || line.starts_with("pub(crate) mod ")) && line.ends_with('{')
        {
            return &text[..at + found];
        }
        at += found + 1;
    }
    text
}

/// Whether shipped code names the `duckdb` crate or borrows the connection.
fn holds_connection(text: &str) -> bool {
    shipped(text).lines().any(|line| {
        if line.trim_start().starts_with("//") {
            return false;
        }
        if line.contains("db::with_connection(") || line.contains("db::try_with_connection(") {
            return true;
        }
        line.match_indices("duckdb::").any(|(at, _)| {
            !line[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
        })
    })
}

#[test]
fn only_compute_holds_the_connection() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut holders = BTreeSet::new();
    for file in &files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let test_only = rel.ends_with("/tests.rs") || rel.ends_with("_tests.rs");
        if UNRANKED.contains(&rel.as_str())
            || OWN_STORE.contains(&rel.as_str())
            || rel.starts_with("compute/")
            || test_only
        {
            continue;
        }
        if holds_connection(&std::fs::read_to_string(file).unwrap()) {
            holders.insert(rel);
        }
    }
    let known: BTreeSet<String> = RAW.iter().map(|(file, _)| file.to_string()).collect();
    let new: Vec<_> = holders.difference(&known).collect();
    let gone: Vec<_> = known.difference(&holders).collect();
    assert!(
        new.is_empty(),
        "these hold the DuckDB connection outside compute: {new:?}. Ask compute for the result"
    );
    assert!(
        gone.is_empty(),
        "these no longer hold the connection; take them out of RAW: {gone:?}"
    );
}

#[test]
fn holds_connection_reads_shipped_code_only() {
    assert!(holds_connection("fn f(c: &duckdb::Connection) {}"));
    assert!(holds_connection(
        "crate::compute::db::with_connection(|c| Ok(()))"
    ));
    assert!(!holds_connection("use crate::storage::duckdb_file::kind;"));
    assert!(!holds_connection("// duckdb::Connection"));
    assert!(!holds_connection(
        "fn f() {}\n#[cfg(test)]\nmod tests {\n    use duckdb::Connection;\n}"
    ));
    assert!(holds_connection(
        "#[cfg(test)]\nmod helpers;\nfn f(c: &duckdb::Connection) {}"
    ));
}

#[test]
fn paths_reads_paths_not_comments() {
    let text = "use crate::compute::db;\n// crate::workspace::ui\nlet x = crate::context::catalog::schema::load();\ncrate::sql::x";
    let found = paths(text);
    let layers: Vec<String> = found.layers.into_iter().collect();
    assert_eq!(layers, ["compute::db", "context::catalog::schema"]);
    assert!(found.strays.is_empty());
    assert!(!found.grouped);
}

#[test]
fn paths_finds_root_aliases_and_groups() {
    // `main.rs` brings `workspace::cli` into the root, so `crate::cli` works
    // anywhere and hides the layer it reaches.
    let found = paths("use crate::cli::Arg;\nlet t = crate::i18n::tr(\"x\");");
    assert_eq!(found.strays.into_iter().collect::<Vec<_>>(), ["cli"]);
    assert!(found.layers.is_empty());

    assert!(paths("use crate::{compute::db, workspace::history};").grouped);
    assert!(paths("use crate::{\n    workspace::history,\n};").grouped);
    assert!(!paths("use crate::compute::db::{self, open};").grouped);
}

/// Whether shipped code makes an `Execution` of its own.
fn claims_execution(text: &str) -> bool {
    shipped(text).lines().any(|line| {
        !line.trim_start().starts_with("//")
            && (line.contains("Execution::local(")
                || line.contains("Target::Local.")
                || line.contains("Execution {"))
    })
}

#[test]
fn only_compute_says_where_a_query_ran() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut claims = Vec::new();
    for file in &files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let test_only = rel.ends_with("/tests.rs") || rel.ends_with("_tests.rs");
        if UNRANKED.contains(&rel.as_str()) || rel.starts_with("compute/") || test_only {
            continue;
        }
        if claims_execution(&std::fs::read_to_string(file).unwrap()) {
            claims.push(rel);
        }
    }
    assert!(
        claims.is_empty(),
        "these say where a query ran: {claims:?}. Take it from what ran it \
         (an Engine's execution(), or compute::db::target())"
    );
}

#[test]
fn claims_execution_reads_shipped_code_only() {
    assert!(claims_execution("let e = Execution::local();"));
    assert!(claims_execution("let e = Target::Local.execution();"));
    assert!(!claims_execution(
        "match t { Some(Target::Local) => 1, None => 0 }"
    ));
    assert!(!claims_execution("// Execution::local() is compute's"));
    assert!(!claims_execution(
        "fn f() {}\n#[cfg(test)]\nmod tests {\n    let e = Execution::local();\n}"
    ));
    assert!(!claims_execution("let execution = engine.execution();"));
}
