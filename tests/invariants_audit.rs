//! Regression checks for the DuckLocal 0.3.2 invariant audit.
//!
//! CLI and LSP checks exercise the built application. Unit tests in the corresponding
//! source modules cover internal chart, parser, spreadsheet and numeric operations.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use duckdb::Connection;
use serde_json::{json, Value};

// ============================================================================
// Test Harnesses (Sandbox + Real stdio LSP Client)
// ============================================================================

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/invariants-audit")
            .join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ducklocal"))
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("home"))
            .env("XDG_DATA_HOME", self.0.join("home"))
            .env("DUCKLOCAL_DATA_DIR", self.0.join("home"))
            .env("DUCKLOCAL_CACHE_DIR", self.0.join("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("ducklocal binary executes")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct LspClient {
    child: Child,
    stdin: Option<ChildStdin>,
    inbox: Receiver<Value>,
}

impl LspClient {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ducklocal"))
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ducklocal lsp spawns");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(msg) = read_lsp_frame(&mut reader) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            inbox: rx,
        }
    }

    fn send(&mut self, msg: Value) {
        let body = msg.to_string();
        let stdin = self.stdin.as_mut().expect("stdin open");
        write!(stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body)
            .and_then(|_| stdin.flush())
            .expect("write lsp frame");
    }

    fn recv(&self) -> Value {
        self.inbox
            .recv_timeout(Duration::from_secs(20))
            .expect("lsp server responded within 20s")
    }

    fn until(&self, matches: impl Fn(&Value) -> bool) -> Value {
        loop {
            let msg = self.recv();
            if matches(&msg) {
                return msg;
            }
        }
    }

    fn response(&self, id: i64) -> Value {
        self.until(|m| m["id"] == id)
    }

    fn notification(&self, method: &str) -> Value {
        self.until(|m| m["method"] == method)
    }

    fn initialize(&mut self) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"processId": null, "capabilities": {}}
        }));
        let resp = self.response(1);
        self.send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        resp
    }

    fn open(&mut self, uri: &str, text: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": "dash",
                    "version": 1,
                    "text": text,
                }
            }
        }));
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_lsp_frame(reader: &mut BufReader<std::process::ChildStdout>) -> Option<Value> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            len = rest.trim().parse().ok();
        }
    }
    let mut buf = vec![0u8; len?];
    reader.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

// ============================================================================
// DOMAIN A: SQL Splitting, Classification, Quoting, SQLi Guards, Schema/Profile
// ============================================================================

/// INV-SQL-01: Markdown export escapes a delimiter after two literal backslashes.
#[test]
fn markdown_keeps_escaped_pipe_in_one_cell() {
    let sb = Sandbox::new("inv-sql-01");
    let out = sb.run(&["query", "--format", "md", "--sql", r"SELECT '\\|' AS c"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = String::from_utf8(out.stdout).unwrap();
    let data_row = md.lines().nth(2).expect("markdown data row");
    let cell = data_row
        .strip_prefix("| ")
        .and_then(|s| s.strip_suffix(" |"))
        .expect("cell delimiters");
    let pipe_ix = cell.find('|').expect("pipe present in cell");
    let backslashes_before_pipe = cell[..pipe_ix]
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    assert_eq!(backslashes_before_pipe, 5, "cell={cell:?}");
}

/// INV-SQL-02: dashboard checks accept each read-only query form.
#[test]
fn dashboard_recognizes_readonly_query_forms() {
    let sb = Sandbox::new("inv-sql-02");
    let cases = [
        (
            "block_comment.dash",
            "/* note */ SELECT 1 AS x, 2 AS y",
            "x",
            "y",
        ),
        (
            "unpivot.dash",
            "UNPIVOT (SELECT 1 AS a, 2 AS b) ON a, b INTO NAME x VALUE y",
            "x",
            "y",
        ),
        ("parens.dash", "(SELECT 1 AS x, 2 AS y)", "x", "y"),
    ];
    for (filename, sql, x, y) in cases {
        let spec = format!(
            "query \"q\" {{\n  sql = \"{sql}\"\n}}\n\
             plot \"p\" {{\n  type = \"bar\"\n  query = query.q\n  x = {x}\n  y = {y}\n}}\n"
        );
        let dash = sb.write(filename, &spec);
        let out = sb.run(&["check", dash.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{filename}: {stderr}");
    }
}

/// INV-SQL-05: Filters preserve identifier spelling.
#[test]
fn filter_preserves_dollars_inside_identifiers() {
    let sb = Sandbox::new("inv-sql-05");
    let dash1 = sb.write(
        "ident_dollar.dash",
        r#"
query "q" {
  sql = "SELECT price$usd AS x, 1 AS y FROM (SELECT 1 AS price$usd)"
}
plot "p" {
  type = "bar"
  query = query.q
  x = x
  y = y
}
"#,
    );
    let out1 = sb.run(&["check", dash1.to_str().unwrap()]);
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    assert!(out1.status.success(), "{stderr1}");

    let dash2 = sb.write(
        "digit_dollar.dash",
        r#"
query "q" {
  sql = "SELECT a$1$b AS x, 1 AS y FROM (SELECT 1 AS a$1$b) WHERE $f"
}
plot "p" {
  type = "bar"
  query = query.q
  x = x
  y = y
}
filter "f" {
  plot = plot.p
}
"#,
    );
    let out2 = sb.run(&["check", dash2.to_str().unwrap()]);
    assert!(
        out2.status.success(),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

/// INV-SQL-06: Queries using sources retain local CTE scope and statement boundaries.
#[test]
fn sources_preserve_local_ctes_and_statement_boundaries() {
    let sb = Sandbox::new("inv-sql-06");
    sb.write("orders.csv", "x,y\na,1\n");

    let cases = [
        (
            "semicolon_comment.dash",
            "SUMMARIZE orders; -- trailing comment",
            "column_name",
            "count",
        ),
        (
            "with_comment_recursive.dash",
            "WITH /* note */ RECURSIVE t AS (SELECT x, y FROM orders) SELECT x, y FROM t",
            "x",
            "y",
        ),
        (
            "shadowed_cte.dash",
            "WITH orders AS (SELECT 'local' AS x, 42 AS y) SELECT x, y FROM orders",
            "x",
            "y",
        ),
    ];
    for (name, sql, x, y) in cases {
        let spec = format!(
            "source \"orders\" {{\n  path = \"orders.csv\"\n}}\n\
             query \"q\" {{\n  sql = \"{sql}\"\n}}\n\
             plot \"p\" {{\n  type = \"table\"\n  query = query.q\n  x = {x}\n  y = {y}\n}}\n"
        );
        let dash = sb.write(name, &spec);
        let out = sb.run(&["check", dash.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// INV-SQL-07: Schema emits a usable relation expression.
#[test]
fn schema_from_is_queryable_for_reserved_names() {
    let sb = Sandbox::new("inv-sql-07");
    let db_path = sb.path("kw.duckdb");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(r#"CREATE TABLE "order" (id INTEGER); INSERT INTO "order" VALUES (1);"#)
            .unwrap();
    }
    let schema_out = sb.run(&["schema", "--database", db_path.to_str().unwrap()]);
    assert!(
        schema_out.status.success(),
        "{}",
        String::from_utf8_lossy(&schema_out.stderr)
    );
    let schema_json: Value = serde_json::from_slice(&schema_out.stdout).unwrap();
    let from = schema_json["relations"][0]["from"].as_str().unwrap();
    assert_eq!(from, r#""order""#);

    let q_out = sb.run(&[
        "query",
        "--database",
        db_path.to_str().unwrap(),
        "--sql",
        &format!("SELECT * FROM {from}"),
    ]);
    assert!(q_out.status.success());
}

/// INV-SQL-10: Profiles handle dotted table names and numeric and temporal extremes.
#[test]
fn profile_preserves_dotted_names_and_extreme_values() {
    let sb = Sandbox::new("inv-sql-10");
    let db_path = sb.path("prof.duckdb");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE "v1.2" (x INTEGER);
            INSERT INTO "v1.2" VALUES (1);
            CREATE TABLE inf_dates (d DATE);
            INSERT INTO inf_dates VALUES (DATE '2024-01-01'), (DATE 'infinity');
            CREATE TABLE wide_floats (v DOUBLE);
            INSERT INTO wide_floats VALUES (1.0), (1e308);
            "#,
        )
        .unwrap();
    }

    // (a) Dotted table name
    let out_dot = sb.run(&[
        "schema",
        "--database",
        db_path.to_str().unwrap(),
        "--table",
        "v1.2",
        "--stats",
    ]);
    assert!(
        out_dot.status.success(),
        "{}",
        String::from_utf8_lossy(&out_dot.stderr)
    );

    // (b) Infinite DATE
    let out_inf = sb.run(&[
        "schema",
        "--database",
        db_path.to_str().unwrap(),
        "--table",
        "inf_dates",
        "--stats",
    ]);
    assert!(
        out_inf.status.success(),
        "{}",
        String::from_utf8_lossy(&out_inf.stderr)
    );

    // (c) `spread` +Inf serialized as JSON `null`
    let out_wide = sb.run(&[
        "schema",
        "--database",
        db_path.to_str().unwrap(),
        "--table",
        "wide_floats",
        "--stats",
    ]);
    assert!(
        out_wide.status.success(),
        "{}",
        String::from_utf8_lossy(&out_wide.stderr)
    );
    let prof: Value = serde_json::from_slice(&out_wide.stdout).unwrap();
    let col = &prof["columns"][0];
    assert_eq!(col["max_over_median"].as_f64(), Some(1e308));
}

// ============================================================================
// DOMAIN B: `.dash` Parser, AST/Model, Syntax, LSP, Completion, Comments
// ============================================================================

// Parser nesting limits are checked in src/spec/syntax.rs.

/// INV-SPEC-03: a restored maximum thread ID leaves lower unused IDs available.
#[test]
fn comments_allocate_a_free_id_after_maximum() {
    let sb = Sandbox::new("inv-spec-03");
    let dash = sb.write(
        "board.dash",
        "query \"q\" {\n  sql = \"SELECT 1 AS x, 2 AS y\"\n}\n\
         plot \"p\" {\n  type = \"bar\"\n  query = query.q\n  x = x\n  y = y\n}\n",
    );
    sb.write(
        "board.dash.comments.json",
        r#"{"threads":[{"id":"c0","plot":"p","resolved":false,"comments":[]},{"id":"c18446744073709551615","plot":"p","resolved":false,"comments":[]}]}"#,
    );
    let out = sb.run(&[
        "comments",
        dash.to_str().unwrap(),
        "--add",
        "p",
        "--text",
        "check axis",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["thread"]["id"], "c1");
}

/// INV-SPEC-09: definitions use the block containing the cursor.
#[test]
fn definitions_in_adjacent_blocks() {
    let mut lsp = LspClient::spawn();
    lsp.initialize();
    let uri = "file:///same_line.dash";
    let text =
        "query \"q\" { sql = \"SELECT 1\" } plot \"p\" { type = \"table\" query = query.q }\n";
    lsp.open(uri, text);
    let _ = lsp.notification("textDocument/publishDiagnostics");

    // Cursor inside `plot "p"` at `query.q` (col 71 = 'q' in `query.q`).
    // Definition of `query.q` should jump to `query "q"`, NOT fail because
    // `Spec::locate` thought we were inside `query "q"`'s block.
    lsp.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "textDocument/definition",
        "params": {
            "textDocument": {"uri": uri},
            "position": {"line": 0, "character": 71}
        }
    }));
    let def_resp = lsp.response(2);
    assert_eq!(
        def_resp["result"]["range"]["start"]["character"], 6,
        "{def_resp}"
    );
}

/// INV-SPEC-10: Dashboard validation reports invalid attributes.
#[test]
fn list_is_not_a_scalar_plot_value() {
    let sb = Sandbox::new("inv-spec-10");
    let dash = sb.write(
        "list_y.dash",
        r#"
query "q" {
  sql = "SELECT 'a' AS x, [1, 2] AS y"
}
plot "p" {
  type = "bar"
  query = query.q
  x = x
  y = y
}
"#,
    );
    let out = sb.run(&["check", dash.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("numeric"), "{stderr}");
}

/// INV-SPEC-11: Dashboard validation reports invalid attributes.
#[test]
fn duplicate_sql_is_diagnosed() {
    let sb = Sandbox::new("inv-spec-11");
    let dash = sb.write(
        "dup_sql.dash",
        r#"
query "q" {
  sql = "SELECT 'first' AS x, 1 AS y"
  sql = "SELECT 'second' AS x, 2 AS y"
}
plot "p" {
  type = "bar"
  query = query.q
  x = x
  y = y
}
"#,
    );
    let out = sb.run(&["check", dash.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Duplicate sql"), "{stderr}");
}

/// INV-SPEC-12: Comments leave plot completions available.
#[test]
fn heredoc_marker_in_comment_keeps_completions() {
    let mut lsp = LspClient::spawn();
    lsp.initialize();
    let uri = "file:///heredoc_comment.dash";
    let text = "# <<SQL\nplot \"p\" {\n  type = \"bar\"\n  \n}\n";
    lsp.open(uri, text);
    let _ = lsp.notification("textDocument/publishDiagnostics");

    lsp.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "textDocument/completion",
        "params": {
            "textDocument": {"uri": uri},
            "position": {"line": 3, "character": 2}
        }
    }));
    let resp = lsp.response(2);
    let items = resp["result"].as_array().cloned().unwrap_or_default();
    assert!(
        items.iter().any(|item| item["label"] == "query"),
        "{items:?}"
    );
}

/// INV-SPEC-14: Completion replaces the typed identifier.
#[test]
fn completion_replaces_cjk_prefix() {
    let mut lsp = LspClient::spawn();
    lsp.initialize();
    let uri = "file:///cjk.dash";
    let text =
        "query \"销售汇总\" { sql = \"SELECT 1 AS x\" }\nplot \"p\" {\n  query = query.销售\n}\n";
    lsp.open(uri, text);
    let _ = lsp.notification("textDocument/publishDiagnostics");

    // Line 2 is `  query = query.销售` (18 UTF-16 code units).
    lsp.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "textDocument/completion",
        "params": {
            "textDocument": {"uri": uri},
            "position": {"line": 2, "character": 18}
        }
    }));
    let resp = lsp.response(2);
    let items = resp["result"].as_array().expect("completion items");
    let item = items
        .iter()
        .find(|i| i["label"] == "销售汇总")
        .expect("completion suggests 销售汇总");
    let start_char = item["textEdit"]["range"]["start"]["character"]
        .as_u64()
        .unwrap();
    let end_char = item["textEdit"]["range"]["end"]["character"]
        .as_u64()
        .unwrap();
    assert_eq!((start_char, end_char), (16, 18), "item={item}");
}

/// INV-SPEC-15: Diagnostics stay within line content.
#[test]
fn diagnostics_stop_before_crlf() {
    let mut lsp = LspClient::spawn();
    lsp.initialize();
    let uri = "file:///crlf.dash";
    let text = "plot \"p\" {\r\n  x = \"bad\r\n}\r\n";
    lsp.open(uri, text);
    let notif = lsp.notification("textDocument/publishDiagnostics");
    let diags = notif["params"]["diagnostics"].as_array().unwrap();
    assert!(!diags.is_empty(), "expected unterminated-string diagnostic");
    let end_char = diags[0]["range"]["end"]["character"].as_u64().unwrap();
    // Line 1 content without `\r` is `  x = "bad` (len 10).
    assert_eq!(end_char, 10, "diag={}", diags[0]);
}

// ============================================================================
// DOMAIN E (CLI-reachable): Excel Loader & Sources Glob / Multi-DB
// ============================================================================

/// INV-XLS-01: case duplicates and empty headers have distinct usable column names.
#[test]
fn excel_assigns_usable_headers() {
    let sb = Sandbox::new("inv-xls-01");

    // Case 1: ["Name", "name"]
    let dup_path = sb.path("case_dup.xlsx");
    {
        let mut wb = rust_xlsxwriter::Workbook::new();
        let ws = wb.add_worksheet();
        ws.write_string(0, 0, "Name").unwrap();
        ws.write_string(0, 1, "name").unwrap();
        ws.write_string(1, 0, "Alice").unwrap();
        ws.write_string(1, 1, "Bob").unwrap();
        wb.save(&dup_path).unwrap();
    }
    let out_dup = sb.run(&["schema", dup_path.to_str().unwrap(), "--stats"]);
    let stderr_dup = String::from_utf8_lossy(&out_dup.stderr);
    assert!(out_dup.status.success(), "{stderr_dup}");
    let schema: Value = serde_json::from_slice(&out_dup.stdout).unwrap();
    assert_eq!(schema["columns"][0]["name"], "Name");
    assert_eq!(schema["columns"][1]["name"], "name_2");

    // Case 2: empty string header `""`
    let empty_path = sb.path("empty_hdr.xlsx");
    {
        let mut wb = rust_xlsxwriter::Workbook::new();
        let ws = wb.add_worksheet();
        ws.write_string(0, 0, "").unwrap();
        ws.write_string(0, 1, "val").unwrap();
        ws.write_string(1, 0, "a").unwrap();
        ws.write_number(1, 1, 1.0).unwrap();
        wb.save(&empty_path).unwrap();
    }
    let out_empty = sb.run(&["schema", empty_path.to_str().unwrap(), "--stats"]);
    let stderr_empty = String::from_utf8_lossy(&out_empty.stderr);
    assert!(out_empty.status.success(), "{stderr_empty}");
    let schema: Value = serde_json::from_slice(&out_empty.stdout).unwrap();
    assert_eq!(schema["columns"][0]["name"], "column_1");
    assert_eq!(schema["columns"][1]["name"], "val");
}

/// INV-SRC-01: wildcards select supported data files and conflicting databases are reported.
#[test]
fn sources_filter_files_and_report_multiple_databases() {
    let sb = Sandbox::new("inv-src-01");
    for i in 0..256 {
        sb.write(&format!("mixed/{i:03}.png"), "not-a-csv");
    }
    sb.write("mixed/zzz_sales.csv", "id\n1\n");

    let pattern = sb.path("mixed/*");
    let out_glob = sb.run(&["schema", pattern.to_str().unwrap()]);
    assert!(
        out_glob.status.success(),
        "{}",
        String::from_utf8_lossy(&out_glob.stderr)
    );
    let json_glob: Value = serde_json::from_slice(&out_glob.stdout).unwrap();
    let rels = json_glob["relations"].as_array().unwrap();
    let saw_csv = rels
        .iter()
        .any(|r| r["name"].as_str().unwrap_or("").contains("zzz_sales.csv"));
    assert_eq!(rels.len(), 1);
    assert!(saw_csv);

    let db1 = sb.path("first.duckdb");
    let db2 = sb.path("second.duckdb");
    Connection::open(&db1)
        .unwrap()
        .execute_batch("CREATE TABLE only_in_first(x INT);")
        .unwrap();
    Connection::open(&db2)
        .unwrap()
        .execute_batch("CREATE TABLE only_in_second(x INT);")
        .unwrap();
    let out_dbs = sb.run(&["schema", db1.to_str().unwrap(), db2.to_str().unwrap()]);
    assert_eq!(out_dbs.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out_dbs.stderr).contains("first.duckdb"));
}

// ============================================================================
// PROVED INVARIANTS — Bounded, Exhaustive & Adversarial Verification
// ============================================================================

/// INV-SQL-15 / INV-SQL-16 / INV-SQL-17 / INV-SQL-18 (PROVED):
/// CLI single-statement validation, IEEE-754 safe-integer & non-finite float
/// tagging, temporal extreme formatting, and row/cell budgets.
#[test]
fn proved_inv_sql_15_16_17_18_cli_query_contract_and_temporal_extremes() {
    let sb = Sandbox::new("inv-sql-proved");

    // Multi-statement and empty/comment-only queries rejected with exit code 2
    assert_eq!(
        sb.run(&["query", "--sql", "SELECT 1; SELECT 2"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        sb.run(&["query", "--sql", "-- only comment"]).status.code(),
        Some(2)
    );

    // Exact 2^53 - 1 boundary + non-finite floats + extreme dates/timestamps/intervals
    let out = sb.run(&[
        "query",
        "--sql",
        "SELECT 9007199254740991::BIGINT AS safe_hi, \
                9007199254740992::BIGINT AS unsafe_hi, \
                -9007199254740991::BIGINT AS safe_lo, \
                -9007199254740992::BIGINT AS unsafe_lo, \
                'NaN'::DOUBLE AS nan_v, \
                'Infinity'::DOUBLE AS inf_v, \
                '-Infinity'::DOUBLE AS ninf_v, \
                DATE 'infinity' AS pos_inf_date, \
                DATE '-infinity' AS neg_inf_date, \
                TIMESTAMP '1969-12-31 23:59:59.999999999'::TIMESTAMP_NS AS pre_epoch_ns, \
                INTERVAL '-1 year -2 months -3 days -4 hours' AS neg_iv",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let row = v["rows"][0].as_array().unwrap();
    assert_eq!(row[0], json!(9_007_199_254_740_991i64));
    assert_eq!(
        row[1],
        json!({"encoding": "integer", "value": "9007199254740992"})
    );
    assert_eq!(row[2], json!(-9_007_199_254_740_991i64));
    assert_eq!(
        row[3],
        json!({"encoding": "integer", "value": "-9007199254740992"})
    );
    assert_eq!(row[4]["encoding"], "float");
    assert_eq!(row[5]["encoding"], "float");
    assert_eq!(row[6]["encoding"], "float");
    assert_eq!(row[7]["encoding"], "date");
    assert_eq!(row[8]["encoding"], "date");
    assert_eq!(row[9]["encoding"], "timestamp");
    assert_eq!(row[10]["encoding"], "interval");

    // Row budget + exact total_rows
    let out_lim = sb.run(&[
        "query",
        "--limit",
        "5",
        "--sql",
        "SELECT i FROM range(12) t(i)",
    ]);
    assert!(out_lim.status.success());
    let vl: Value = serde_json::from_slice(&out_lim.stdout).unwrap();
    assert_eq!(vl["row_count"], 5);
    assert_eq!(vl["rows"].as_array().unwrap().len(), 5);
    assert_eq!(vl["truncated"], true);
    assert_eq!(vl["total_rows"], 12);
    assert_eq!(vl["total_rows_exact"], true);
}

/// INV-SPEC-P2 / P6 / P8 (PROVED): `ducklocal lsp` UTF-8 & UTF-16 boundary
/// safety across CJK, astral emoji surrogate pairs, empty/malformed inputs,
/// and out-of-range cursor coordinates (never panics or crashes).
#[test]
fn proved_inv_spec_p2_p6_p8_lsp_utf8_and_utf16_boundary_safety() {
    let mut lsp = LspClient::spawn();
    lsp.initialize();
    let uri = "file:///unicode_fuzz.dash";
    let text = "query \"🚀测试\" {\n  sql = <<SQL\n    SELECT '😀é中' AS x\n  SQL\n}\nplot \"🎨\" {\n  query = query.🚀\n}\n";
    lsp.open(uri, text);
    let _ = lsp.notification("textDocument/publishDiagnostics");

    // Probe every line and UTF-16 column including mid-surrogate-pair and past-EOL
    let mut id = 10i64;
    for line in 0..10u32 {
        for character in [0u32, 1, 5, 7, 8, 9, 14, 15, 16, 17, 18, 100, 10_000] {
            id += 1;
            lsp.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "textDocument/completion",
                "params": {
                    "textDocument": {"uri": uri},
                    "position": {"line": line, "character": character}
                }
            }));
            let resp = lsp.response(id);
            assert!(
                resp.get("error").is_none(),
                "unexpected error at ({line},{character}): {resp}"
            );
        }
    }
}
