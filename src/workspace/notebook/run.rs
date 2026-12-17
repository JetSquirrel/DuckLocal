//! A notebook's run record: what each SQL cell's last run found, kept beside
//! the notebook so that reopening it can say what that run was and whether
//! it still holds — without running anything.
//!
//! The record is `NAME.run.json` next to `NAME` (`orders.sql` →
//! `orders.sql.run.json`), meant to travel with the notebook: it holds no
//! rows and no SQL — the notebook has the SQL — only, per cell, when it ran,
//! how it went, the shape of its result, the files it read with their
//! fingerprints, the tables it read and made, and a hash of its text as it
//! ran. Relative paths are kept as written and read from the notebook's
//! folder, so the record still holds when the folder moves. The `.sql` file
//! itself is never written by a run.
//!
//! Whether a run still holds is told cell by cell, in order: a cell edited
//! since, or reading a file that changed or went missing, has **changed**; one
//! whose sources cannot be looked at — a statement the parser cannot read, a
//! remote file, a table function that may read anything — is **unchecked**,
//! never unchanged. A cell reading a table an earlier cell made inherits that
//! cell's verdict, so a changed file upstream reaches every cell downstream;
//! and it has changed when that cell ran again after it did, however well the
//! later run holds: what it read is no longer what is there. Runs are told
//! apart by a number the record gives each, not by the clock.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{CellKind, Document};
use crate::context::catalog::lineage::{self, SourceStatus};

/// The record's format, under `ducklocal_run`.
const VERSION: u32 = 1;
/// The longest an error runs in the record: DuckDB quotes values in some of
/// them, and those are data.
const MAX_ERROR_CHARS: usize = 500;

/// Where the run record of the notebook at `notebook` lives.
pub(crate) fn record_path(notebook: &Path) -> PathBuf {
    let mut name = notebook.file_name().unwrap_or_default().to_os_string();
    name.push(".run.json");
    notebook.with_file_name(name)
}

/// The folder a notebook's relative paths start from.
pub(crate) fn base_of(notebook: &Path) -> &Path {
    notebook.parent().unwrap_or(Path::new(""))
}

/// What one SQL cell's statements read and made, gathered as they run.
#[derive(Default)]
pub(crate) struct Reading {
    sources: Vec<Value>,
    tables: Vec<String>,
    creates: Vec<String>,
    /// Tables an `INSERT` added to that this cell had not made: what they
    /// held before is part of what the cell leaves.
    fills: Vec<String>,
    /// Every statement could be read for what it touches.
    known: bool,
    /// A statement may hold a credential, so it was not read.
    withheld: bool,
    /// A table function that may read anything.
    reads_anything: bool,
    statements: usize,
}

impl Reading {
    pub(crate) fn new() -> Self {
        Self {
            known: true,
            ..Default::default()
        }
    }

    /// Note what `sql`, one statement, reads and makes; relative paths start
    /// from `base`. A table it reads that this cell made before it is no
    /// source of the cell's.
    pub(crate) fn statement(&mut self, sql: &str, base: &Path) {
        self.statements += 1;
        if lineage::may_hold_credentials(sql) {
            self.withheld = true;
            self.known = false;
            return;
        }
        let found = lineage::lineage_of(sql);
        match found.reads {
            Some(reads) => {
                self.reads_anything |= reads.other_function;
                for reference in reads.files_and_tables {
                    if lineage::names_a_file(&reference, base) {
                        if !self.sources.iter().any(|s| s["ref"] == json!(reference)) {
                            self.sources.push(lineage::source_entry(&reference, base));
                        }
                    } else if !self.made_here(&reference)
                        && !self
                            .tables
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case(&reference))
                    {
                        self.tables.push(reference);
                    }
                }
            }
            None => self.known = false,
        }
        if let Some(made) = found.creates {
            if !self.made_here(&made) {
                if found.fills {
                    self.fills.push(made.clone());
                }
                self.creates.push(made);
            }
        }
    }

    fn made_here(&self, table: &str) -> bool {
        self.creates.iter().any(|t| t.eq_ignore_ascii_case(table))
    }
}

/// How a cell's run ended, for its record.
pub(crate) enum Ended<'a> {
    /// Its result's shape, from [`shape`]; `None` for a statement that
    /// returned no rows.
    Ok(Option<Value>),
    Failed {
        kind: &'a str,
        message: &'a str,
    },
}

/// A result's shape as the record keeps it: columns with their types, and
/// how many rows, never the rows.
pub(crate) fn shape<'a>(
    columns: impl IntoIterator<Item = (&'a str, &'a str)>,
    row_count: usize,
    truncated: bool,
    total_rows: Option<u64>,
    total_rows_exact: bool,
) -> Value {
    json!({
        "columns": columns
            .into_iter()
            .map(|(name, kind)| json!({"name": name, "type": kind}))
            .collect::<Vec<_>>(),
        "row_count": row_count,
        "truncated": truncated,
        "total_rows": total_rows,
        "total_rows_exact": total_rows_exact,
    })
}

/// The shape of a result the window holds: it knows no total past the rows
/// it kept.
pub(crate) fn shape_of(result: &crate::compute::query::QueryResult) -> Value {
    shape(
        result
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.duck_type.as_str())),
        result.row_count(),
        result.truncated,
        (!result.truncated).then_some(result.row_count() as u64),
        !result.truncated,
    )
}

/// What the run of one cell leaves in the record.
pub(crate) struct CellRun {
    pub index: usize,
    pub entry: Value,
}

/// The record entry for one cell's run.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cell_run(
    index: usize,
    source: &str,
    reading: Reading,
    ended: Ended,
    elapsed_ms: u128,
    restricted: bool,
    database: Option<&Path>,
    by: &str,
    execution: &crate::compute::execution::Execution,
) -> CellRun {
    // A column can be named by a literal (`SELECT 'hunter2'`) and an error
    // can quote one, so SQL that may hold a credential keeps neither.
    let withheld = lineage::may_hold_credentials(source);
    let mut entry = json!({
        "index": index,
        "sql_hash": lineage::safe_hash(source),
        "ran_at": lineage::now(),
        "by": by,
        "execution": execution.describe(),
        "elapsed_ms": elapsed_ms as u64,
        "restricted": restricted,
        "statements": reading.statements,
        "sources": reading.sources,
        "tables": reading.tables,
        "creates": reading.creates,
        "fills": reading.fills,
        "sources_known": reading.known,
        "withheld": reading.withheld,
        "reads_anything": reading.reads_anything,
        "database": database.map(|path| {
            let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "seen": lineage::fingerprint(&path),
            })
        }),
    });
    match ended {
        Ended::Ok(result) => {
            entry["status"] = json!("ok");
            let mut result = result.unwrap_or(Value::Null);
            if withheld {
                for column in result["columns"].as_array_mut().into_iter().flatten() {
                    column["name"] = Value::Null;
                }
            }
            entry["result"] = result;
        }
        Ended::Failed { kind, message } => {
            entry["status"] = json!("failed");
            entry["error"] = json!({
                "kind": kind,
                "message": match withheld {
                    true => lineage::REDACTED.to_string(),
                    false => lineage::capped(message, MAX_ERROR_CHARS),
                },
            });
        }
    }
    CellRun { index, entry }
}

/// The record entry for a script the window ran: what its statements that
/// ran read and made, from `base`, the outcome its results panel opens on,
/// and where it ran. Its index is the caller's to set, once it knows where
/// the cell is.
pub(crate) fn window_run(
    sql: &str,
    script: &crate::compute::script::ScriptOutcome,
    base: &Path,
    database: Option<&Path>,
) -> CellRun {
    use crate::compute::query::QueryOutcome;
    use crate::compute::script::PieceKind;
    let steps = &script.steps;
    let execution = &script.execution;
    let mut reading = Reading::new();
    let mut elapsed_ms = 0u128;
    for step in steps {
        let Some(outcome) = &step.outcome else {
            continue;
        };
        if let Ok(outcome) = outcome {
            elapsed_ms += crate::workspace::ui::run::outcome_elapsed(outcome);
        }
        let text = sql.get(step.piece.range.clone()).unwrap_or_default();
        match step.piece.kind {
            PieceKind::Sql => reading.statement(text, base),
            PieceKind::Dot => match crate::compute::script::dot_command_sql(text) {
                Ok(sql) => reading.statement(&sql, base),
                Err(_) => {
                    reading.statements += 1;
                    reading.known = false;
                }
            },
        }
    }
    let primary =
        crate::compute::script::primary_step(steps).and_then(|ix| steps[ix].outcome.as_ref());
    let message;
    let ended = match primary {
        Some(Err(error)) => {
            message = error.to_string();
            Ended::Failed {
                kind: "sql",
                message: &message,
            }
        }
        Some(Ok(QueryOutcome::Rows(result))) => Ended::Ok(Some(shape_of(result))),
        _ => Ended::Ok(None),
    };
    cell_run(
        0, sql, reading, ended, elapsed_ms, false, database, "window", execution,
    )
}

/// The notebook's run record, if it has one that reads.
pub(crate) fn load(notebook: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(record_path(notebook)).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(|record| record.get("ducklocal_run").is_some())
}

/// Each cell's entry in `record`, `None` for a cell with none: the entry of
/// the same text at the same place, else of the same text anywhere (the cell
/// moved), else at the same place (the cell was edited since).
pub(crate) fn entries_for<'a>(doc: &Document, record: &'a Value) -> Vec<Option<&'a Value>> {
    let entries: Vec<&Value> = record["cells"].as_array().into_iter().flatten().collect();
    let mut taken = vec![false; entries.len()];
    let mut found: Vec<Option<usize>> = vec![None; doc.cells.len()];
    let hashes: Vec<Option<String>> = doc
        .cells
        .iter()
        .map(|cell| (cell.kind == CellKind::Sql).then(|| lineage::safe_hash(&cell.source))?)
        .collect();
    let mut pick = |found: &mut Vec<Option<usize>>, rule: &dyn Fn(usize, &Value) -> bool| {
        for ix in 0..doc.cells.len() {
            if found[ix].is_some() || doc.cells[ix].kind != CellKind::Sql {
                continue;
            }
            if let Some(e) = (0..entries.len()).find(|&e| !taken[e] && rule(ix, entries[e])) {
                taken[e] = true;
                found[ix] = Some(e);
            }
        }
    };
    let same_text = |ix: usize, entry: &Value| {
        hashes[ix].is_some() && entry["sql_hash"].as_str() == hashes[ix].as_deref()
    };
    let same_place = |ix: usize, entry: &Value| entry["index"].as_u64() == Some(ix as u64 + 1);
    pick(&mut found, &|ix, e| same_text(ix, e) && same_place(ix, e));
    pick(&mut found, &same_text);
    pick(&mut found, &same_place);
    found.into_iter().map(|e| e.map(|e| entries[e])).collect()
}

/// Write the record after a run; see [`merged`]. The notebook itself is not
/// touched.
pub(crate) fn save(notebook: &Path, doc: &Document, runs: Vec<CellRun>) -> Result<(), String> {
    write(notebook, &merged(load(notebook).as_ref(), doc, runs))
}

/// `old` after `runs`, in the order they ran: the cells that ran take their
/// new entries, the rest keep their last one, and an entry no cell matches
/// any more goes.
pub(crate) fn merged(old: Option<&Value>, doc: &Document, runs: Vec<CellRun>) -> Value {
    let empty = json!({});
    let old = old.unwrap_or(&empty);
    let kept = entries_for(doc, old);
    let last = old["cells"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(run_number)
        .max()
        .unwrap_or(0);
    let mut runs: HashMap<usize, Value> = runs
        .into_iter()
        .zip(last + 1..)
        .map(|(mut run, number)| {
            run.entry["run"] = json!(number);
            (run.index, run.entry)
        })
        .collect();
    let cells: Vec<Value> = kept
        .into_iter()
        .enumerate()
        .filter_map(|(ix, entry)| {
            runs.remove(&(ix + 1)).or_else(|| {
                entry.cloned().map(|mut entry| {
                    entry["index"] = json!(ix + 1);
                    entry
                })
            })
        })
        .collect();
    json!({"ducklocal_run": VERSION, "cells": cells})
}

/// Which run of the notebook an entry is, counting up. `None` in a record
/// from before runs were numbered, which any numbered run came after.
fn run_number(entry: &Value) -> Option<u64> {
    entry["run"].as_u64()
}

/// Write `record` as the run record of the notebook at `notebook`.
pub(crate) fn write(notebook: &Path, record: &Value) -> Result<(), String> {
    let path = record_path(notebook);
    let describe = |e: std::io::Error| format!("{}: {e}", path.display());
    let text = serde_json::to_string_pretty(record).map_err(|e| e.to_string())? + "\n";
    // Whole or not at all: a reader never sees half a record.
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, text).map_err(describe)?;
    std::fs::rename(&partial, &path).map_err(describe)
}

/// Whether a cell's last run still holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    Unchanged,
    Unchecked,
    Changed,
}

impl Holds {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Holds::Unchanged => "unchanged",
            Holds::Unchecked => "unchecked",
            Holds::Changed => "changed",
        }
    }
}

/// One reason a run may no longer hold: an i18n key and what fills it, so
/// the window says it in the person's language and the CLI in English.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reason {
    key: &'static str,
    args: Vec<String>,
}

impl Reason {
    fn new(key: &'static str, args: &[&str]) -> Self {
        Self {
            key,
            args: args.iter().map(|arg| arg.to_string()).collect(),
        }
    }

    fn args(&self) -> Vec<&str> {
        self.args.iter().map(String::as_str).collect()
    }

    /// As the CLI and the record's readers get it.
    pub(crate) fn english(&self) -> String {
        crate::i18n::trf_in(crate::i18n::Language::En, self.key, &self.args())
    }

    /// In the window's language.
    pub(crate) fn shown(&self) -> String {
        crate::i18n::trf(self.key, &self.args())
    }

    /// What changed, in a few words: `orders updated`. A file goes by its
    /// name; `shown` has the rest.
    pub(crate) fn brief(&self) -> String {
        match self.args.first() {
            Some(what) => {
                let name = Path::new(what).file_name().and_then(|name| name.to_str());
                crate::i18n::trf("notebook.stale.updated", &[name.unwrap_or(what)])
            }
            None => crate::i18n::tr("notebook.stale.edited").to_string(),
        }
    }
}

/// A cell's last run, and whether it holds, with why not.
pub(crate) struct LastRun<'a> {
    pub entry: &'a Value,
    pub holds: Holds,
    /// What changed, or could not be checked. Empty only when unchanged.
    pub since: Vec<Reason>,
    pub needs: Needs,
}

/// Which earlier cells, from 0, a cell's run stood on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    /// Those that made a table it read.
    reads: Vec<usize>,
    /// Those that made a table it added rows to.
    fills: Vec<usize>,
    /// It ran in memory, where a table is gone with the window that made it.
    in_memory: bool,
}

/// The cells to run, in order, for every run in `runs` to hold again: the
/// changed ones and all that read what those make. A cell they need comes
/// along when its table is not there to read — `ran_here` says which cells
/// this window has run — or when they would add their rows to it twice.
/// Empty when nothing has changed.
pub(crate) fn to_rerun(
    runs: &[Option<(Holds, &Needs)>],
    ran_here: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let mut wanted: Vec<bool> = runs
        .iter()
        .map(|run| run.is_some_and(|(holds, _)| holds == Holds::Changed))
        .collect();
    loop {
        let before = wanted.clone();
        for (ix, run) in runs.iter().enumerate() {
            let Some((_, needs)) = run else {
                continue;
            };
            if wanted[ix] {
                for &maker in &needs.fills {
                    wanted[maker] = true;
                }
                for &maker in &needs.reads {
                    wanted[maker] |= needs.in_memory && !ran_here(maker);
                }
            }
            wanted[ix] |= needs
                .reads
                .iter()
                .chain(&needs.fills)
                .any(|&maker| wanted[maker]);
        }
        if wanted == before {
            break;
        }
    }
    (0..runs.len()).filter(|&ix| wanted[ix]).collect()
}

/// Each cell's last run in `record` and whether it still holds, read from
/// the notebook's folder `base`. Cells are taken in order so a cell reading
/// a table an earlier one made can take on that cell's verdict.
///
/// `ran_here` says which cells (from 0) ran in the window asking. It has had
/// the database file open since, so what changed the file was its own cells
/// writing to it, which their tables tell more exactly than the file does.
pub(crate) fn last_runs<'a>(
    doc: &Document,
    record: &'a Value,
    base: &Path,
    ran_here: impl Fn(usize) -> bool,
) -> Vec<Option<LastRun<'a>>> {
    #[derive(PartialEq, Eq, Hash)]
    struct SourceKey<'a> {
        remote: bool,
        reference: Option<&'a str>,
        exists: Option<bool>,
        sha256: Option<&'a str>,
        size: Option<u64>,
        modified: Option<&'a str>,
        files: Option<u64>,
    }

    let entries = entries_for(doc, record);
    let mut runs: Vec<Option<LastRun<'a>>> = Vec::with_capacity(doc.cells.len());
    // A table name, lower-cased, and the cell (from 1) that last made it.
    let mut makers: HashMap<String, usize> = HashMap::new();
    // Memoize file/database checks so multi-cell notebooks reading the same
    // source or database do not re-hash it once per cell.
    let mut source_statuses: HashMap<SourceKey<'a>, SourceStatus> = HashMap::new();
    let mut db_prints: HashMap<&'a str, Value> = HashMap::new();
    for (ix, (cell, entry)) in doc.cells.iter().zip(entries).enumerate() {
        let Some(entry) = entry else {
            runs.push(None);
            continue;
        };
        let mut changed = Vec::new();
        let mut unchecked = Vec::new();
        match (lineage::safe_hash(&cell.source), entry["sql_hash"].as_str()) {
            (Some(now), Some(then)) if now != then => {
                changed.push(Reason::new("notebook.since.edited", &[]))
            }
            (Some(_), Some(_)) => {}
            _ => unchecked.push(Reason::new("notebook.since.edit_unknown", &[])),
        }
        if entry["sources_known"] != json!(true) {
            unchecked.push(if entry["withheld"] == json!(true) {
                Reason::new("notebook.since.withheld", &[])
            } else {
                Reason::new("notebook.since.unreadable", &[])
            });
        }
        if entry["reads_anything"] == json!(true) {
            unchecked.push(Reason::new("notebook.since.reads_anything", &[]));
        }
        for source in entry["sources"].as_array().into_iter().flatten() {
            let name = source["ref"].as_str().unwrap_or("?");
            let seen = &source["seen"];
            let key = SourceKey {
                remote: source["remote"] == json!(true),
                reference: source["ref"].as_str(),
                exists: seen["exists"].as_bool(),
                sha256: seen["sha256"].as_str(),
                size: seen["size"].as_u64(),
                modified: seen["modified"].as_str(),
                files: seen["files"].as_u64(),
            };
            let status = *source_statuses
                .entry(key)
                .or_insert_with(|| lineage::source_status(source, base));
            match status {
                SourceStatus::Same => {}
                SourceStatus::Changed => {
                    changed.push(Reason::new("notebook.since.source_changed", &[name]))
                }
                SourceStatus::Missing => {
                    changed.push(Reason::new("notebook.since.source_missing", &[name]))
                }
                SourceStatus::Unknown => {
                    unchecked.push(Reason::new("notebook.since.remote", &[name]))
                }
            }
        }
        let database = entry.get("database").filter(|d| !d.is_null());
        if let Some(database) = database.filter(|_| !ran_here(ix)) {
            let path = database["path"].as_str().unwrap_or("");
            let now = db_prints
                .entry(path)
                .or_insert_with(|| lineage::fingerprint(Path::new(path)));
            if !lineage::same_print(&database["seen"], now) {
                changed.push(Reason::new("notebook.since.database_changed", &[path]));
            }
        }
        let mut needs = Needs {
            in_memory: database.is_none(),
            ..Default::default()
        };
        let names = |field: &str| {
            let names = entry[field].as_array().into_iter().flatten();
            names.filter_map(Value::as_str).collect::<Vec<_>>()
        };
        let (read, filled) = (names("tables"), names("fills"));
        let touched = read.iter().map(|table| (*table, false));
        for (table, fills) in touched.chain(filled.iter().map(|table| (*table, true))) {
            match makers.get(&table.to_lowercase()) {
                Some(&maker) => {
                    let of = if fills {
                        &mut needs.fills
                    } else {
                        &mut needs.reads
                    };
                    of.push(maker - 1);
                    let cell = maker.to_string();
                    let args = [table, cell.as_str()];
                    let made = runs[maker - 1].as_ref();
                    if made.is_some_and(|made| run_number(made.entry) > run_number(entry)) {
                        changed.push(Reason::new("notebook.since.maker_ran_again", &args));
                        continue;
                    }
                    match made.map(|run| run.holds) {
                        Some(Holds::Changed) => {
                            changed.push(Reason::new("notebook.since.maker_changed", &args))
                        }
                        Some(Holds::Unchecked) => {
                            unchecked.push(Reason::new("notebook.since.maker_unchecked", &args))
                        }
                        Some(Holds::Unchanged) => {}
                        None => unchecked.push(Reason::new("notebook.since.maker_no_run", &args)),
                    }
                }
                // A table of the database the run opened, which its
                // fingerprint covers; or one from wherever, unknown.
                None if database.is_some() => {}
                None => unchecked.push(Reason::new("notebook.since.no_maker", &[table])),
            }
        }
        let holds = if !changed.is_empty() {
            Holds::Changed
        } else if !unchecked.is_empty() {
            Holds::Unchecked
        } else {
            Holds::Unchanged
        };
        changed.extend(unchecked);
        for made in entry["creates"].as_array().into_iter().flatten() {
            if let Some(made) = made.as_str() {
                makers.insert(made.to_lowercase(), ix + 1);
            }
        }
        runs.push(Some(LastRun {
            entry,
            holds,
            since: changed,
            needs,
        }));
    }
    runs
}

/// A last run as `ducklocal notebook cells` reports it: the record's entry,
/// without its bookkeeping, and whether it holds.
pub(crate) fn report(run: &LastRun) -> Value {
    let mut shown = run.entry.clone();
    if let Some(map) = shown.as_object_mut() {
        for field in [
            "index",
            "run",
            "sql_hash",
            "fills",
            "withheld",
            "reads_anything",
        ] {
            map.remove(field);
        }
    }
    shown["holds"] = json!(run.holds.name());
    shown["since"] = json!(run.since.iter().map(Reason::english).collect::<Vec<_>>());
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ducklocal_run_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A run of every SQL cell of `text`, read from `dir`, as if each
    /// succeeded with no result.
    fn ran(dir: &Path, text: &str) -> (Document, Vec<CellRun>) {
        let doc = super::super::parse(text);
        let runs = doc
            .cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.kind == CellKind::Sql)
            .map(|(ix, cell)| {
                let mut reading = Reading::new();
                for piece in crate::compute::script::split(&cell.source) {
                    reading.statement(&cell.source[piece.range.clone()], dir);
                }
                cell_run(
                    ix + 1,
                    &cell.source,
                    reading,
                    Ended::Ok(None),
                    1,
                    false,
                    None,
                    "test",
                    &crate::compute::execution::Execution::local(),
                )
            })
            .collect();
        (doc, runs)
    }

    fn verdicts(dir: &Path, notebook: &Path, text: &str) -> Vec<Option<(Holds, Vec<String>)>> {
        let doc = super::super::parse(text);
        let record = load(notebook).expect("a record");
        last_runs(&doc, &record, dir, |_| false)
            .into_iter()
            .map(|run| run.map(|run| (run.holds, run.since.iter().map(Reason::english).collect())))
            .collect()
    }

    const NOTEBOOK: &str = "-- %% [markdown]\n-- # Orders\n\n\
        -- %%\nCREATE TABLE o AS SELECT * FROM 'o.csv';\n\n\
        -- %%\nSELECT count(*) FROM o;\n";

    #[test]
    fn a_changed_file_reaches_every_cell_downstream() {
        let dir = scratch("downstream");
        std::fs::write(dir.join("o.csv"), "n\n1\n").unwrap();
        let notebook = dir.join("orders.sql");
        std::fs::write(&notebook, NOTEBOOK).unwrap();
        let (doc, runs) = ran(&dir, NOTEBOOK);
        save(&notebook, &doc, runs).unwrap();
        // The notebook itself is not written.
        assert_eq!(std::fs::read_to_string(&notebook).unwrap(), NOTEBOOK);
        assert!(dir.join("orders.sql.run.json").exists());

        let now = verdicts(&dir, &notebook, NOTEBOOK);
        assert!(now[0].is_none(), "a Markdown cell has no run");
        assert_eq!(now[1].as_ref().unwrap().0, Holds::Unchanged);
        assert_eq!(now[2].as_ref().unwrap().0, Holds::Unchanged);

        std::fs::write(dir.join("o.csv"), "n\n1\n2\n").unwrap();
        let now = verdicts(&dir, &notebook, NOTEBOOK);
        let (holds, since) = now[1].clone().unwrap();
        assert_eq!(holds, Holds::Changed);
        assert_eq!(since, ["o.csv has changed since"]);
        let (holds, since) = now[2].clone().unwrap();
        assert_eq!(holds, Holds::Changed);
        assert!(since[0].contains("made by cell 2"), "{since:?}");
    }

    /// Run cells `only` of `text`, in that order, into the record.
    fn run_cells(dir: &Path, notebook: &Path, text: &str, only: &[usize]) {
        let (doc, runs) = ran(dir, text);
        let mut runs: Vec<CellRun> = runs
            .into_iter()
            .filter(|run| only.contains(&run.index))
            .collect();
        runs.sort_by_key(|run| only.iter().position(|&ix| ix == run.index));
        save(notebook, &doc, runs).unwrap();
    }

    fn rerun(dir: &Path, notebook: &Path, text: &str, ran_here: &[usize]) -> Vec<usize> {
        let record = load(notebook).expect("a record");
        let doc = super::super::parse(text);
        let runs = last_runs(&doc, &record, dir, |_| false);
        let runs: Vec<_> = runs
            .iter()
            .map(|run| run.as_ref().map(|run| (run.holds, &run.needs)))
            .collect();
        to_rerun(&runs, |ix| ran_here.contains(&(ix + 1)))
            .into_iter()
            .map(|ix| ix + 1)
            .collect()
    }

    /// A table made, filled, read, and a result of its own beside them.
    const CHAIN: &str = "-- %%\nCREATE OR REPLACE TABLE o AS SELECT 1 AS n;\n\n\
        -- %%\nINSERT INTO o VALUES (2);\n\n\
        -- %%\nSELECT sum(n) FROM o;\n\n\
        -- %%\nSELECT 42;\n";

    #[test]
    fn a_cell_run_again_leaves_what_read_it_behind() {
        let dir = scratch("ran_again");
        let notebook = dir.join("n.sql");
        run_cells(&dir, &notebook, CHAIN, &[1, 2, 3, 4]);
        let all = |text: &str| -> Vec<Holds> {
            let now = verdicts(&dir, &notebook, text);
            now.into_iter().map(|run| run.unwrap().0).collect()
        };
        assert_eq!(all(CHAIN), [Holds::Unchanged; 4]);

        // Edited and run alone: it holds, and those after it do not, though
        // all of it happened within one second of the clock.
        let edited = CHAIN.replace("SELECT 1 AS n", "SELECT 100 AS n");
        run_cells(&dir, &notebook, &edited, &[1]);
        assert_eq!(
            all(&edited),
            [
                Holds::Unchanged,
                Holds::Changed,
                Holds::Changed,
                Holds::Unchanged
            ]
        );
        let (_, since) = verdicts(&dir, &notebook, &edited)[1].clone().unwrap();
        assert_eq!(
            since,
            ["it uses o, made by cell 1, which has run again since"]
        );

        run_cells(&dir, &notebook, &edited, &[2, 3]);
        assert_eq!(all(&edited), [Holds::Unchanged; 4]);
    }

    /// The window's own cells write to the database file it has open: that is
    /// no change to what they found, unless a table they read was made again.
    #[test]
    fn cells_run_here_do_not_take_their_own_writes_for_a_change() {
        let dir = scratch("own_writes");
        let notebook = dir.join("n.sql");
        let database = dir.join("d.duckdb");
        std::fs::write(&database, "before").unwrap();
        let (doc, mut runs) = ran(&dir, CHAIN);
        for run in &mut runs {
            run.entry["database"] = json!({
                "path": database.to_string_lossy(),
                "seen": lineage::fingerprint(&database),
            });
        }
        save(&notebook, &doc, runs).unwrap();
        std::fs::write(&database, "written to since").unwrap();
        let record = load(&notebook).unwrap();
        let holds = |here: bool| -> Vec<Holds> {
            last_runs(&doc, &record, &dir, |_| here)
                .into_iter()
                .map(|run| run.unwrap().holds)
                .collect()
        };
        assert_eq!(holds(false), [Holds::Changed; 4]);
        assert_eq!(holds(true), [Holds::Unchanged; 4]);
    }

    #[test]
    fn a_record_without_run_numbers_still_tells_a_later_run() {
        let dir = scratch("unnumbered");
        let notebook = dir.join("n.sql");
        run_cells(&dir, &notebook, CHAIN, &[1, 2, 3, 4]);
        let mut old = load(&notebook).unwrap();
        for cell in old["cells"].as_array_mut().unwrap() {
            let cell = cell.as_object_mut().unwrap();
            cell.remove("run");
            cell.remove("fills");
        }
        write(&notebook, &old).unwrap();
        let now = verdicts(&dir, &notebook, CHAIN);
        assert!(now.iter().flatten().all(|run| run.0 == Holds::Unchanged));
        run_cells(&dir, &notebook, CHAIN, &[2]);
        let now = verdicts(&dir, &notebook, CHAIN);
        assert_eq!(now[2].as_ref().unwrap().0, Holds::Changed);
    }

    #[test]
    fn running_what_changed_takes_along_what_it_needs() {
        let dir = scratch("rerun");
        let notebook = dir.join("n.sql");
        run_cells(&dir, &notebook, CHAIN, &[1, 2, 3, 4]);
        assert!(rerun(&dir, &notebook, CHAIN, &[]).is_empty());

        // The reader was edited: its table is there, or has to be made.
        let reader = CHAIN.replace("sum(n)", "max(n)");
        assert_eq!(rerun(&dir, &notebook, &reader, &[1, 2, 3, 4]), [3]);
        assert_eq!(rerun(&dir, &notebook, &reader, &[]), [1, 2, 3]);

        // The insert was edited: on the same table it would add its rows
        // beside the old ones, so the table is made again first.
        let insert = CHAIN.replace("(2)", "(3)");
        assert_eq!(rerun(&dir, &notebook, &insert, &[1, 2, 3, 4]), [1, 2, 3]);

        let alone = CHAIN.replace("42", "43");
        assert_eq!(rerun(&dir, &notebook, &alone, &[]), [4]);
    }

    #[test]
    fn an_edit_is_told_and_a_moved_cell_keeps_its_run() {
        let dir = scratch("edited");
        std::fs::write(dir.join("o.csv"), "n\n1\n").unwrap();
        let notebook = dir.join("orders.sql");
        let (doc, runs) = ran(&dir, NOTEBOOK);
        save(&notebook, &doc, runs).unwrap();

        let edited = NOTEBOOK.replace("count(*)", "sum(n)");
        let (holds, since) = verdicts(&dir, &notebook, &edited)[2].clone().unwrap();
        assert_eq!(holds, Holds::Changed);
        assert_eq!(since, ["the cell was edited since it ran"]);

        // A new cell above moves the others down; their runs follow them.
        let moved = NOTEBOOK.replace("-- %%\nCREATE", "-- %%\nSELECT 42;\n\n-- %%\nCREATE");
        let now = verdicts(&dir, &notebook, &moved);
        assert!(now[1].is_none(), "the new cell never ran");
        assert_eq!(now[2].as_ref().unwrap().0, Holds::Unchanged);
        assert_eq!(now[3].as_ref().unwrap().0, Holds::Unchanged);
    }

    #[test]
    fn what_cannot_be_checked_says_so() {
        let dir = scratch("unchecked");
        let text = "-- %%\nATTACH 'x.duckdb' AS x;\n\n\
            -- %%\nSELECT * FROM 'https://example.com/a.csv';\n\n\
            -- %%\nSELECT * FROM somewhere;\n";
        let notebook = dir.join("n.sql");
        let (doc, runs) = ran(&dir, text);
        save(&notebook, &doc, runs).unwrap();
        let now = verdicts(&dir, &notebook, text);
        for (ix, words) in [
            (0, "cannot be told"),
            (1, "remote"),
            (2, "no cell on record makes"),
        ] {
            let (holds, since) = now[ix].clone().unwrap();
            assert_eq!(holds, Holds::Unchecked, "cell {}", ix + 1);
            assert!(since[0].contains(words), "{since:?}");
        }
    }

    #[test]
    fn a_partial_run_keeps_the_other_cells_last_runs() {
        let dir = scratch("partial");
        std::fs::write(dir.join("o.csv"), "n\n1\n").unwrap();
        let notebook = dir.join("orders.sql");
        let (doc, runs) = ran(&dir, NOTEBOOK);
        save(&notebook, &doc, runs).unwrap();
        let first = load(&notebook).unwrap();

        // Only cell 3 runs again.
        let (doc, runs) = ran(&dir, NOTEBOOK);
        let only: Vec<CellRun> = runs.into_iter().filter(|r| r.index == 3).collect();
        save(&notebook, &doc, only).unwrap();
        let second = load(&notebook).unwrap();
        assert_eq!(second["cells"].as_array().unwrap().len(), 2);
        assert_eq!(second["cells"][0]["ran_at"], first["cells"][0]["ran_at"]);
    }

    #[test]
    fn a_record_holds_no_sql_and_no_credentials() {
        let dir = scratch("secret");
        let text = "-- %%\nCREATE SECRET s (TYPE s3, KEY_ID 'AKIA', SECRET 'hush');\n\
            SELECT 'hush';\n";
        let notebook = dir.join("n.sql");
        let (doc, runs) = ran(&dir, text);
        save(&notebook, &doc, runs).unwrap();
        let written = std::fs::read_to_string(record_path(&notebook)).unwrap();
        assert!(
            !written.contains("AKIA") && !written.contains("hush"),
            "{written}"
        );
        assert!(!written.contains("SELECT"), "{written}");
        let (holds, _) = verdicts(&dir, &notebook, text)[0].clone().unwrap();
        assert_eq!(holds, Holds::Unchecked);
    }
}
