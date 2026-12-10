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
//! The shared modules at `src/*.rs` (text, SQL lexing, assets) use no layer.
//! What crosses a layer the wrong way today is listed in `KNOWN`, each with
//! why, so the list can only shrink: a new crossing fails, and so does an
//! entry nothing needs any more.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LAYERS: [&str; 4] = ["storage", "compute", "context", "workspace"];

/// Test-only modules at the root, and the entry point, may reach any layer.
const UNRANKED: [&str; 4] = [
    "main.rs",
    "duckdb_contract.rs",
    "perf_probe.rs",
    "test_support.rs",
];

/// Crossings that exist today: (file under `src/`, module it reaches, why).
const KNOWN: &[(&str, &str, &str)] = &[
    (
        "compute/extensions.rs",
        "workspace::history",
        "settings live in the history store; they belong in a store below it",
    ),
    (
        "i18n.rs",
        "workspace::history",
        "the language setting lives in the history store",
    ),
    (
        "compute/restricted.rs",
        "workspace::cli",
        "--restricted parses its own flags with the CLI's argument types",
    ),
    (
        "context/semantic/mod.rs",
        "workspace::cli",
        "the semantic commands (`ducklocal semantic …`) live in the semantic module",
    ),
    (
        "context/semantic/model.rs",
        "workspace::cli",
        "suggests near names with the CLI's edit distance",
    ),
    (
        "context/semantic/mod.rs",
        "workspace::spec",
        "checks dashboards against the model with the dashboard parser",
    ),
    (
        "context/semantic/browse.rs",
        "workspace::spec",
        "reads the dashboards that use the model",
    ),
    (
        "context/semantic/browse.rs",
        "workspace::project",
        "finds the model through the project manifest",
    ),
];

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

/// Every `crate::<layer>::<module>` a file names outside comments, as
/// `layer::module` (`context::catalog::x` keeps its third part).
fn reaches(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for line in text.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("crate::") {
            rest = &rest[at + "crate::".len()..];
            let path: Vec<&str> = rest
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
                .next()
                .unwrap_or("")
                .split("::")
                .filter(|part| !part.is_empty())
                .collect();
            let Some(layer) = path.first() else { continue };
            if !LAYERS.contains(layer) {
                continue;
            }
            let take = if path.get(1) == Some(&"catalog") {
                3
            } else {
                2
            };
            found.insert(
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
        for target in reaches(&text) {
            let layer = target.split("::").next().unwrap();
            if rank(layer) as isize > own {
                crossings.insert((rel.clone(), target), ());
            }
        }
    }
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

#[test]
fn reaches_reads_paths_not_comments() {
    let text = "use crate::compute::db;\n// crate::workspace::ui\nlet x = crate::context::catalog::schema::load();\ncrate::sql::x";
    let found: Vec<String> = reaches(text).into_iter().collect();
    assert_eq!(found, ["compute::db", "context::catalog::schema"]);
}
