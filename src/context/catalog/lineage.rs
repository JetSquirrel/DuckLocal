//! What a piece of SQL rests on, told without its data: which files and
//! tables it reads, what it creates, and how to tell later whether a file it
//! read has changed. Plus the one check that keeps text which may hold a
//! credential out of anything written down or handed to an agent.
//!
//! A notebook's run record (`crate::workspace::notebook::run`) is built from these, and
//! the agent handoff (`crate::context::catalog::connections`, `crate::workspace::handoff`) reads its
//! sources and redaction from here too, so they all agree on what a query
//! reads and on what counts as a secret.

use std::path::Path;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// How many files of a glob get looked at.
const MAX_GLOB_FILES: usize = 10_000;
/// The largest file whose contents are hashed into its fingerprint. A hash
/// survives a copy, a checkout or a sync, which reset the modification time;
/// past this size reading the whole file on every check costs too much, and
/// size and time have to do.
const MAX_HASHED_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) const REDACTED: &str = "[not recorded: may hold credentials]";

fn format_digest(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    format_digest(&Sha256::digest(bytes))
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format_digest(&hasher.finalize()))
}

pub(crate) fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

pub(crate) fn capped(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Whether text may hold a credential. Errs towards keeping it out: a column
/// called `secret_santa` costs a query's text, and a key in a file costs more.
pub(crate) fn may_hold_credentials(text: &str) -> bool {
    let lower = text.to_lowercase();
    if [
        "secret",
        "password",
        "passwd",
        "key_id",
        "access_key",
        "api_key",
        "apikey",
        "token",
        "credential",
        // DuckDB's own keys, for encrypted Parquet and database files.
        "add_parquet_key",
        "footer_key_value",
        "encryption_key",
    ]
    .iter()
    .any(|word| lower.contains(word))
    {
        return true;
    }
    // user:password@host in a connection string or URL.
    lower.split("://").skip(1).any(|rest| {
        let authority = rest.split(['/', ' ', '\'', '"']).next().unwrap_or("");
        authority.contains('@') && authority.contains(':')
    })
}

/// A hash of `text` so a later revision can be told apart, unless it may
/// hold credentials: a hash of a short secret can be guessed.
pub(crate) fn safe_hash(text: &str) -> Option<String> {
    (!may_hold_credentials(text)).then(|| hash(text.as_bytes()))
}

/// An address only, without anything that may be a key in the query string or
/// a password before the host.
pub(crate) fn safe_address(address: &str) -> String {
    address
        .split('?')
        .next()
        .filter(|address| !may_hold_credentials(address))
        .unwrap_or(REDACTED)
        .to_string()
}

/// A file's identity for telling later whether it changed: its size and
/// modification time, and a hash of its contents when it is small enough —
/// never the contents themselves.
pub(crate) fn fingerprint(path: &Path) -> Value {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let mut print = json!({
                "exists": true,
                "size": metadata.len(),
                "modified": metadata
                    .modified()
                    .ok()
                    .map(|time| chrono::DateTime::<chrono::Local>::from(time).to_rfc3339()),
            });
            if metadata.is_file() && metadata.len() <= MAX_HASHED_BYTES {
                if let Ok(digest) = hash_file(path) {
                    print["sha256"] = json!(digest);
                }
            }
            print
        }
        Err(_) => json!({"exists": false}),
    }
}

/// Whether two fingerprints are of the same contents: by hash when both have
/// one, which a copy or a checkout keeps; by size and time otherwise.
pub(crate) fn same_print(then: &Value, now: &Value) -> bool {
    if then["exists"] != now["exists"] {
        return false;
    }
    match (then["sha256"].as_str(), now["sha256"].as_str()) {
        (Some(then), Some(now)) => then == now,
        _ => ["size", "modified", "files"]
            .iter()
            .all(|field| then[*field] == now[*field]),
    }
}

fn is_remote(reference: &str) -> bool {
    reference.contains("://")
}

fn is_glob(reference: &str) -> bool {
    reference.contains(['*', '?', '['])
}

/// A glob's identity: how many files, how much, and the latest change.
fn glob_fingerprint(pattern: &str) -> Value {
    let files = crate::compute::parse::glob(pattern, MAX_GLOB_FILES);
    let mut size = 0u64;
    let mut latest = None;
    for file in &files {
        if let Ok(metadata) = std::fs::metadata(file) {
            size += metadata.len();
            latest = latest.max(metadata.modified().ok());
        }
    }
    json!({
        "exists": !files.is_empty(),
        "files": files.len(),
        "size": size,
        "modified": latest.map(|time| chrono::DateTime::<chrono::Local>::from(time).to_rfc3339()),
    })
}

/// What a local reference fingerprints as now, read from `base`.
fn print_of(reference: &str, base: &Path) -> Value {
    let path = base.join(reference).to_string_lossy().replace('\\', "/");
    if is_glob(reference) {
        glob_fingerprint(&path)
    } else {
        fingerprint(Path::new(&path))
    }
}

/// A source as recorded: what it was called and what it was. A local one is
/// kept as written, relative paths read from `base`, so the record still
/// holds when the folder moves; a remote one keeps only its address.
pub(crate) fn source_entry(reference: &str, base: &Path) -> Value {
    if is_remote(reference) {
        return json!({"ref": safe_address(reference), "remote": true});
    }
    json!({"ref": reference, "seen": print_of(reference, base)})
}

/// How a recorded source compares with now, read from `base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceStatus {
    Same,
    Changed,
    Missing,
    /// Cannot be looked at from here: a remote source.
    Unknown,
}

pub(crate) fn source_status(source: &Value, base: &Path) -> SourceStatus {
    if source["remote"] == json!(true) {
        return SourceStatus::Unknown;
    }
    let Some(reference) = source["ref"].as_str() else {
        return SourceStatus::Unknown;
    };
    let now = print_of(reference, base);
    if now["exists"] != json!(true) {
        SourceStatus::Missing
    } else if same_print(&source["seen"], &now) {
        SourceStatus::Same
    } else {
        SourceStatus::Changed
    }
}

/// What a SELECT names, by DuckDB's parser.
#[derive(Debug, Default)]
pub(crate) struct Reads {
    /// Sorted and without duplicates; a name a WITH defines is no table.
    pub files_and_tables: Vec<String>,
    /// The catalogs and schemas tables were qualified with.
    pub qualifiers: Vec<String>,
    /// Those of the names given with no qualifier.
    pub bare: Vec<String>,
    /// A table function that is not a known reader, which may read anything.
    pub other_function: bool,
}

/// Every file and table a SELECT reads, by DuckDB's parser. `None` for a
/// statement the parser will not serialize: only a SELECT serializes.
pub(crate) fn reads_of(sql: &str) -> Option<Reads> {
    let text = crate::compute::parse::tree_of(sql).ok()?;
    let tree: Value = serde_json::from_str(&text).ok()?;
    if tree["error"] == json!(true) {
        return None;
    }
    let mut walk = References::default();
    walk.visit(&tree);
    if walk.opaque {
        return None;
    }
    // A name a WITH defines is no table.
    let mut found = walk.found;
    found.retain(|name| !walk.defined.contains(name));
    found.sort();
    found.dedup();
    let mut bare = walk.bare;
    bare.retain(|name| !walk.defined.contains(name));
    walk.qualifiers.sort();
    walk.qualifiers.dedup();
    Some(Reads {
        files_and_tables: found,
        qualifiers: walk.qualifiers,
        bare,
        other_function: walk.other_function,
    })
}

#[derive(Default)]
struct References {
    found: Vec<String>,
    /// The names WITH clauses define.
    defined: Vec<String>,
    /// A reader takes something other than one path, such as a list or an
    /// expression: better to say the sources are unknown than to list some.
    opaque: bool,
    qualifiers: Vec<String>,
    bare: Vec<String>,
    other_function: bool,
}

impl References {
    fn visit(&mut self, node: &Value) {
        match node {
            Value::Object(map) => {
                let kind = map.get("type").and_then(Value::as_str);
                if kind == Some("BASE_TABLE") {
                    if let Some(name) = map.get("table_name").and_then(Value::as_str) {
                        self.found.push(name.to_string());
                        let qualifiers: Vec<&str> = ["catalog_name", "schema_name"]
                            .iter()
                            .filter_map(|field| map.get(*field).and_then(Value::as_str))
                            .filter(|qualifier| !qualifier.is_empty())
                            .collect();
                        if qualifiers.is_empty() {
                            self.bare.push(name.to_string());
                        }
                        self.qualifiers
                            .extend(qualifiers.into_iter().map(str::to_string));
                    }
                }
                if kind == Some("TABLE_FUNCTION") {
                    let function = &map["function"];
                    let name = function["function_name"].as_str().unwrap_or("");
                    if name.starts_with("read_") || name.ends_with("_scan") {
                        let first = &function["arguments"][0]["expression"]["literal"];
                        match first["text"].as_str() {
                            Some(path) => self.found.push(path.to_string()),
                            None => self.opaque = true,
                        }
                    } else if !matches!(name, "range" | "generate_series" | "unnest") {
                        self.other_function = true;
                    }
                }
                if let Some(defined) = map.get("cte_map").and_then(|cte| cte["map"].as_array()) {
                    self.defined.extend(
                        defined
                            .iter()
                            .filter_map(|cte| cte["key"].as_str().map(str::to_string)),
                    );
                }
                map.values().for_each(|child| self.visit(child));
            }
            Value::Array(items) => items.iter().for_each(|item| self.visit(item)),
            _ => {}
        }
    }
}

/// A name that reads a file rather than a table: as DuckDB would take it,
/// relative names read from `base`.
pub(crate) fn names_a_file(reference: &str, base: &Path) -> bool {
    is_remote(reference)
        || is_glob(reference)
        || reference.contains(['/', '\\'])
        || Path::new(reference).extension().is_some()
        || base.join(reference).is_file()
}

/// What one statement reads and makes.
#[derive(Debug, Default)]
pub(crate) struct Lineage {
    /// The table or view it creates or fills, by its last name part.
    pub creates: Option<String>,
    /// What it reads; `None` when that cannot be told from its text.
    pub reads: Option<Reads>,
}

/// What `sql`, one statement, reads and makes. DuckDB's parser serializes
/// only a SELECT, so a statement that makes a table from one —
/// `CREATE TABLE t AS …`, `CREATE VIEW v AS …`, `INSERT INTO t …` — is read
/// for its name and its query, which is then read as a SELECT. Settings and
/// extensions read nothing. Anything else is unknown.
pub(crate) fn lineage_of(sql: &str) -> Lineage {
    let words = Words::new(sql);
    let head: Vec<(String, usize)> = words.take(16).collect();
    let word = |i: usize| head.get(i).map(|(w, _)| w.as_str()).unwrap_or("");
    let nothing = || Some(Reads::default());
    match word(0) {
        "select" | "from" | "with" | "(" | "values" | "pivot" | "unpivot" | "summarize"
        | "describe" | "show" => Lineage {
            creates: None,
            reads: reads_of(sql),
        },
        "set" | "reset" | "load" | "install" | "use" => Lineage {
            creates: None,
            reads: nothing(),
        },
        "create" => {
            let mut i = 1;
            if word(i) == "or" && word(i + 1) == "replace" {
                i += 2;
            }
            if matches!(word(i), "temp" | "temporary") {
                i += 1;
            }
            if !matches!(word(i), "table" | "view") {
                return Lineage::default();
            }
            i += 1;
            if word(i) == "if" && word(i + 1) == "not" && word(i + 2) == "exists" {
                i += 3;
            }
            let Some((name, next)) = qualified_name(&head, i) else {
                return Lineage::default();
            };
            let mut i = next;
            let body = if word(i) == "(" {
                // A column list: a table with no query reads nothing, a
                // view's names its columns before AS.
                match matching_paren(sql, head[i].1) {
                    Some(end) => after_as(sql, end),
                    None => return Lineage::default(),
                }
            } else if word(i) == "as" {
                i += 1;
                head.get(i).map(|(_, at)| &sql[*at..])
            } else {
                return Lineage::default();
            };
            Lineage {
                creates: Some(name),
                reads: match body {
                    Some(body) => reads_of(body),
                    None => nothing(),
                },
            }
        }
        "insert" => {
            let mut i = 1;
            if word(i) == "or" && matches!(word(i + 1), "replace" | "ignore") {
                i += 2;
            }
            if word(i) != "into" {
                return Lineage::default();
            }
            let Some((name, next)) = qualified_name(&head, i + 1) else {
                return Lineage::default();
            };
            let mut i = next;
            if word(i) == "by" && matches!(word(i + 1), "name" | "position") {
                i += 2;
            }
            let mut start = head.get(i).map(|(_, at)| *at);
            if word(i) == "(" {
                start = start
                    .and_then(|at| matching_paren(sql, at))
                    .and_then(|end| Words::new(&sql[end..]).next().map(|(_, at)| end + at));
            }
            let body = start.map(|at| &sql[at..]).unwrap_or("");
            let first = Words::new(body).next().map(|(w, _)| w).unwrap_or_default();
            let reads = match first.as_str() {
                "default" | "values" => nothing(),
                "select" | "from" | "with" | "(" => reads_of(body),
                _ => None,
            };
            Lineage {
                creates: Some(name),
                reads,
            }
        }
        _ => Lineage::default(),
    }
}

/// A possibly dotted name starting at word `i`: its last part, and the word
/// after it.
fn qualified_name(head: &[(String, usize)], i: usize) -> Option<(String, usize)> {
    let mut i = i;
    let mut last = name_part(&head.get(i)?.0)?;
    i += 1;
    while head.get(i).is_some_and(|(w, _)| w == ".") {
        last = name_part(&head.get(i + 1)?.0)?;
        i += 2;
    }
    Some((last, i))
}

fn name_part(word: &str) -> Option<String> {
    if let Some(quoted) = word.strip_prefix('"') {
        return Some(quoted.trim_end_matches('"').replace("\"\"", "\""));
    }
    word.chars()
        .next()
        .filter(|c| c.is_alphabetic() || *c == '_')
        .map(|_| word.to_string())
}

/// The byte after the `)` closing the `(` at `open`.
fn matching_paren(sql: &str, open: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let (mut depth, mut i) = (0usize, open);
    while i < bytes.len() {
        if let Some(end) = crate::sql::quoted_or_comment_end(sql, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// What follows an `AS` that is the next word from `at`; `None` when the
/// next word is not one.
fn after_as(sql: &str, at: usize) -> Option<&str> {
    let mut words = Words::new(&sql[at..]);
    match words.next() {
        Some((word, _)) if word == "as" => words.next().map(|(_, start)| &sql[at + start..]),
        _ => None,
    }
}

/// The words of SQL text with where each starts: keywords and names in lower
/// case, a quoted name with its quotes, punctuation one character a word.
/// Comments and string literals are skipped.
struct Words<'a> {
    sql: &'a str,
    at: usize,
}

impl<'a> Words<'a> {
    fn new(sql: &'a str) -> Self {
        Self { sql, at: 0 }
    }
}

impl Iterator for Words<'_> {
    type Item = (String, usize);

    fn next(&mut self) -> Option<Self::Item> {
        let sql = self.sql;
        let bytes = sql.as_bytes();
        loop {
            let ch = sql[self.at..].chars().next()?;
            let start = self.at;
            if crate::sql::sql_space(ch) {
                self.at += ch.len_utf8();
                continue;
            }
            if ch == '"' {
                let end = crate::sql::quoted_or_comment_end(sql, start)?;
                self.at = end;
                return Some((sql[start..end].to_string(), start));
            }
            if let Some(end) = crate::sql::quoted_or_comment_end(sql, start) {
                self.at = end;
                // A comment or a literal is no word.
                if matches!(bytes[start], b'-' | b'/') && end > start + 1 {
                    continue;
                }
                return Some(("'".to_string(), start));
            }
            if crate::sql::identifier_char(ch) {
                let end = sql[start..]
                    .char_indices()
                    .find(|(_, c)| !crate::sql::identifier_char(*c))
                    .map_or(sql.len(), |(n, _)| start + n);
                self.at = end;
                return Some((sql[start..end].to_lowercase(), start));
            }
            self.at += ch.len_utf8();
            return Some((ch.to_string(), start));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_lineage_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(sql: &str) -> Option<Vec<String>> {
        lineage_of(sql).reads.map(|reads| reads.files_and_tables)
    }

    #[test]
    fn credentials_stay_out_and_a_false_alarm_says_so() {
        for sql in [
            "CREATE SECRET s (TYPE s3, KEY_ID 'AKIA', SECRET 'x')",
            "ATTACH 'postgres://me:hunter2@db/x' AS p",
            "SELECT * FROM read_csv('s3://b/x?X-Amz-Security-Token=abc')",
            "SET s3_access_key_id = 'AKIA'",
            "SELECT password FROM users",
            "PRAGMA add_parquet_key('k', 'MDEyMzQ1')",
            "ATTACH 'x.duckdb' AS x (ENCRYPTION_KEY 'hush')",
        ] {
            assert!(may_hold_credentials(sql), "{sql}");
            assert_eq!(safe_hash(sql), None, "{sql}");
        }
        assert!(safe_hash("SELECT sum(n) FROM 'a.csv'").is_some());
        // A plain URL with a port is no password.
        assert!(!may_hold_credentials(
            "SELECT * FROM 'https://host:8080/a.csv'"
        ));
    }

    #[test]
    fn the_parser_says_what_a_select_reads() {
        let refs = files(
            "WITH a AS (SELECT * FROM 'one.csv') SELECT * FROM a, read_parquet('two.parquet') t, \
             orders JOIN '*.json' j ON true",
        )
        .unwrap();
        for expected in ["one.csv", "two.parquet", "orders", "*.json"] {
            assert!(refs.iter().any(|r| r == expected), "{expected} in {refs:?}");
        }
        assert!(
            !refs.iter().any(|r| r == "a"),
            "a CTE is no source: {refs:?}"
        );
        // A list of files is not left half-listed.
        assert_eq!(files("SELECT * FROM read_csv(['a.csv', 'b.csv'])"), None);
        assert_eq!(files("COPY t TO 'x.csv'"), None);
        assert_eq!(files("not sql"), None);
    }

    #[test]
    fn a_statement_that_makes_a_table_is_read_for_its_query() {
        let made = lineage_of("CREATE OR REPLACE TABLE main.\"Orders\" AS SELECT * FROM 'o.csv'");
        assert_eq!(made.creates.as_deref(), Some("Orders"));
        assert_eq!(made.reads.unwrap().files_and_tables, ["o.csv"]);

        let view = lineage_of("create temp view v (a, b) as from t");
        assert_eq!(view.creates.as_deref(), Some("v"));
        assert_eq!(view.reads.unwrap().files_and_tables, ["t"]);

        // A table with columns and no query reads nothing.
        let empty = lineage_of("CREATE TABLE IF NOT EXISTS t (a INT, b VARCHAR)");
        assert_eq!(empty.creates.as_deref(), Some("t"));
        assert!(empty.reads.unwrap().files_and_tables.is_empty());

        let filled = lineage_of("INSERT INTO t BY NAME SELECT * FROM 'more.csv'");
        assert_eq!(filled.creates.as_deref(), Some("t"));
        assert_eq!(filled.reads.unwrap().files_and_tables, ["more.csv"]);
        let listed = lineage_of("INSERT INTO t (a, b) VALUES (1, 'x')");
        assert!(listed.reads.unwrap().files_and_tables.is_empty());

        // Comments before it are no words; settings read nothing.
        let commented = lineage_of("-- totals\n/* by day */ CREATE TABLE d AS FROM 'x.parquet'");
        assert_eq!(commented.creates.as_deref(), Some("d"));
        assert!(lineage_of("SET threads = 4").reads.is_some());

        // What cannot be read is unknown, not empty.
        assert!(lineage_of("COPY t FROM 'x.csv'").reads.is_none());
        assert!(lineage_of("ATTACH 'x.duckdb'").reads.is_none());
        assert!(lineage_of("CREATE MACRO m(a) AS a + 1").reads.is_none());
    }

    #[test]
    fn a_source_is_told_apart_as_it_changes_and_goes() {
        let dir = scratch("source");
        std::fs::write(dir.join("a.csv"), "n\n1\n").unwrap();
        let entry = source_entry("a.csv", &dir);
        assert_eq!(entry["ref"], "a.csv");
        assert_eq!(entry["seen"]["size"], 4);
        assert_eq!(source_status(&entry, &dir), SourceStatus::Same);
        std::fs::write(dir.join("a.csv"), "n\n1\n2\n").unwrap();
        assert_eq!(source_status(&entry, &dir), SourceStatus::Changed);
        std::fs::remove_file(dir.join("a.csv")).unwrap();
        assert_eq!(source_status(&entry, &dir), SourceStatus::Missing);

        // A glob follows the files it matches.
        std::fs::write(dir.join("p1.csv"), "n\n1\n").unwrap();
        let glob = source_entry("p*.csv", &dir);
        assert_eq!(glob["seen"]["files"], 1);
        assert_eq!(source_status(&glob, &dir), SourceStatus::Same);
        std::fs::write(dir.join("p2.csv"), "n\n2\n").unwrap();
        assert_eq!(source_status(&glob, &dir), SourceStatus::Changed);
    }

    #[test]
    fn a_checkout_that_resets_the_time_is_no_change() {
        let dir = scratch("checkout");
        std::fs::write(dir.join("a.csv"), "n\n1\n").unwrap();
        let entry = source_entry("a.csv", &dir);
        assert!(entry["seen"]["sha256"].is_string());
        // As a clone writes it: the same bytes, at a later time.
        let mut seen = entry["seen"].clone();
        seen["modified"] = json!("2001-01-01T00:00:00+00:00");
        let moved = json!({"ref": "a.csv", "seen": seen});
        assert_eq!(source_status(&moved, &dir), SourceStatus::Same);
        // The same size and different bytes is a change.
        std::fs::write(dir.join("a.csv"), "n\n2\n").unwrap();
        assert_eq!(source_status(&entry, &dir), SourceStatus::Changed);
    }

    #[test]
    fn a_recorded_source_moves_with_its_folder() {
        let dir = scratch("moved");
        std::fs::create_dir_all(dir.join("from")).unwrap();
        std::fs::write(dir.join("from/a.csv"), "n\n1\n").unwrap();
        let entry = source_entry("a.csv", &dir.join("from"));
        std::fs::rename(dir.join("from"), dir.join("to")).unwrap();
        assert_eq!(source_status(&entry, &dir.join("to")), SourceStatus::Same);
    }

    #[test]
    fn a_remote_source_keeps_only_its_address() {
        let entry = source_entry("https://example.com/a.csv?sig=abc", Path::new(""));
        assert_eq!(entry["ref"], "https://example.com/a.csv");
        assert_eq!(entry["remote"], true);
        assert_eq!(source_status(&entry, Path::new("")), SourceStatus::Unknown);
        let entry = source_entry("https://me:pw@example.com/a.csv", Path::new(""));
        assert_eq!(entry["ref"], REDACTED);
    }
}
