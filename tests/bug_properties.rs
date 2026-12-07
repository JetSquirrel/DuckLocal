//! Regression properties for DuckLocal's CLI and LSP. The historical coverage
//! inventory is in `bug_history_catalog.md`.

#[path = "bug_properties/harness.rs"]
mod harness;

use std::collections::HashSet;
use std::io::Read as _;
use std::path::Path;

use flate2::read::GzDecoder;
use harness::{check_property, try_check_property, LspSession, Sandbox, Shrink};
use serde_json::Value;

const TEST_URI: &str = "file:///proptest/dashboard.dash";

// ---------------------------------------------------------------------------
// 0. Harness self-test: prove determinism and minimal counterexample shrinking
// ---------------------------------------------------------------------------

#[test]
fn proptest_harness_shrinks_counterexample_to_minimal() {
    let report = try_check_property(
        "harness_shrink_self_test",
        200,
        0x1234_5678,
        |rng, _| {
            let n = rng.gen_range_usize(1, 20);
            let mut xs = Vec::with_capacity(n);
            for _ in 0..n {
                xs.push(rng.gen_range_i64(0, 500));
            }
            xs
        },
        |xs| {
            // Intentional bug: fails whenever any element >= 42.
            if xs.iter().any(|&v| v >= 42) {
                Err("contains element >= 42".into())
            } else {
                Ok(())
            }
        },
    )
    .expect_err("self-test property must fail and shrink");

    assert_eq!(report.minimal, vec![42]);
    assert!(report.shrink_steps > 0);
}

// ---------------------------------------------------------------------------
// 1. LSP & `.dash` parser/completion/hover/definition UTF-8 / UTF-16 safety
//    Covers: BUG-010, BUG-018, BUG-034, BUG-064
// ---------------------------------------------------------------------------

#[test]
fn prop_lsp_never_panics_on_arbitrary_dash_and_multibyte_cursors() {
    let mut lsp = LspSession::spawn(None);
    lsp.open_and_diagnose(TEST_URI, "").unwrap();

    // First verify card attributes and text/note/tone are always offered inside a plot block.
    let card_doc = "query \"q\" {\n  sql = <<SQL\nSELECT 1 AS v\nSQL\n}\nplot \"p\" {\n  \n}\n";
    lsp.change_and_diagnose(TEST_URI, card_doc).unwrap();
    let comp = lsp.complete(TEST_URI, 6, 2).unwrap();
    let labels: HashSet<String> = comp["result"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|item| item["label"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "format",
        "delta",
        "delta_format",
        "down_is_good",
        "note",
        "tone",
        "text",
        "tooltip",
        "size",
        "size_scale",
    ] {
        assert!(
            labels.contains(expected),
            "missing LSP plot completion attribute {expected:?}; got {labels:?}"
        );
    }

    check_property(
        "lsp_arbitrary_dash_multibyte_cursors",
        250,
        |rng, idx| {
            let line_count = rng.gen_range_usize(1, 10);
            let mut lines = Vec::with_capacity(line_count);
            for l in 0..line_count {
                match rng.gen_range_usize(0, 6) {
                    0 => lines.push(format!(
                        "query \"{}\" {{",
                        rng.gen_unicode_string(10).replace(['"', '\\'], "")
                    )),
                    1 => lines.push(format!(
                        "  title = \"{}\"",
                        rng.gen_unicode_string(16).replace(['"', '\\'], "")
                    )),
                    2 => lines.push(format!(
                        "plot \"p{idx}_{l}\" {{ query = query.{}",
                        rng.gen_unicode_string(6)
                    )),
                    3 => lines.push("  sql = <<SQL".into()),
                    4 => lines.push(format!("  # {}", rng.gen_unicode_string(18))),
                    _ => lines.push(rng.gen_unicode_string(24)),
                }
            }
            let doc = lines.join("\n");
            // Choose a cursor including (0,0), mid-line (potentially mid-surrogate UTF-16),
            // and past-end-of-line/file positions.
            let target_line = match rng.gen_range_usize(0, 5) {
                0 => 0,
                1 => (line_count + 3) as u32,
                _ => rng.gen_range_usize(0, line_count) as u32,
            };
            let target_col = match rng.gen_range_usize(0, 5) {
                0 => 0,
                1 => 200,
                _ => {
                    let line_u16 = lines
                        .get(target_line as usize)
                        .map(|s| s.encode_utf16().count())
                        .unwrap_or(0);
                    if line_u16 == 0 {
                        0
                    } else {
                        rng.gen_range_usize(0, line_u16 + 2) as u32
                    }
                }
            };
            (doc, target_line, target_col)
        },
        |(doc, line, col)| {
            let diags = lsp.change_and_diagnose(TEST_URI, doc)?;
            for d in &diags {
                let s = &d["range"]["start"];
                let e = &d["range"]["end"];
                let sl = s["line"].as_u64().ok_or("missing start.line")?;
                let sc = s["character"].as_u64().ok_or("missing start.character")?;
                let el = e["line"].as_u64().ok_or("missing end.line")?;
                let ec = e["character"].as_u64().ok_or("missing end.character")?;
                if (sl, sc) > (el, ec) {
                    return Err(format!("inverted diagnostic range: {d}"));
                }
            }
            let comp = lsp.complete(TEST_URI, *line, *col)?;
            if comp.get("error").is_some() {
                return Err(format!("completion returned RPC error: {comp}"));
            }
            if let Some(items) = comp["result"].as_array() {
                for item in items {
                    if let Some(range) = item.pointer("/textEdit/range") {
                        let sl = range["start"]["line"].as_u64().unwrap_or(0);
                        let sc = range["start"]["character"].as_u64().unwrap_or(0);
                        let el = range["end"]["line"].as_u64().unwrap_or(0);
                        let ec = range["end"]["character"].as_u64().unwrap_or(0);
                        if (sl, sc) > (el, ec) {
                            return Err(format!("inverted completion textEdit range: {item}"));
                        }
                    }
                }
            }
            let hover = lsp.hover(TEST_URI, *line, *col)?;
            if hover.get("error").is_some() {
                return Err(format!("hover returned RPC error: {hover}"));
            }
            let def = lsp.definition(TEST_URI, *line, *col)?;
            if def.get("error").is_some() {
                return Err(format!("definition returned RPC error: {def}"));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// Documented dashboard SQL and filter behavior.
#[test]
fn dashboard_requires_readonly_queries() {
    let sb = Sandbox::new("readonly");
    for (sql, valid) in [("SELECT 42 AS v", true), ("CREATE TABLE t(v INT)", false)] {
        let path = sb.write("board.dash", format!("query \"q\" {{ sql = \"{sql}\" }}\nplot \"p\" {{ type = \"table\" query = query.q }}"));
        let out = sb.run(&["check", path.to_str().unwrap()], None);
        assert_eq!(
            out.status.success(),
            valid,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn prop_dash_check_unpickable_filter_caught_before_click() {
    let sb = Sandbox::new("dash-check-unpickable");
    sb.write(
        "orders.csv",
        "channel,region,amount\nWeb,East,10\nApp,West,20\n",
    );

    // Property: ANY filter whose picking query computes an aliased column missing from
    // another query reading `$filter` MUST be caught by `ducklocal check` before any click (BUG-053).
    check_property(
        "dash_unpickable_filter_caught_before_click",
        20,
        |rng, _| {
            let alias = rng.gen_ident("computed_", 3, 7);
            let fname = rng.gen_ident("flt_", 3, 7);
            (alias, fname)
        },
        |(alias, fname)| {
            if alias.is_empty() || fname.is_empty() {
                return Ok(());
            }
            let spec = format!(
                "source \"orders\" {{\n  path = \"orders.csv\"\n}}\n\
                 query \"picker\" {{\n  sql = <<SQL\nSELECT CASE WHEN amount > 15 THEN 'hi' ELSE 'lo' END AS {alias}, count(*) AS n FROM orders GROUP BY 1\nSQL\n}}\n\
                 plot \"p_pick\" {{\n  type = \"bar\"\n  query = query.picker\n  x = {alias}\n  y = n\n}}\n\
                 filter \"{fname}\" {{\n  plot = plot.p_pick\n}}\n\
                 query \"narrowed\" {{\n  sql = <<SQL\nSELECT channel, sum(amount) AS total FROM orders WHERE ${fname} GROUP BY 1\nSQL\n}}\n\
                 plot \"p_tbl\" {{\n  type = \"table\"\n  query = query.narrowed\n}}\n"
            );
            let dash_path = sb.write("unpickable.dash", &spec);
            let out = sb.run(&["check", dash_path.to_str().unwrap()], None);
            if out.status.success() {
                return Err("check unexpectedly succeeded on unpickable filter column".into());
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.contains(alias) || !stderr.contains(fname) {
                return Err(format!(
                    "error should name both filter {fname:?} and missing column {alias:?}: {stderr}"
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_dash_check_catches_runtime_cast_errors_without_database() {
    let sb = Sandbox::new("dash-check-cast");

    // Property: `check` without `--database` runs queries against `source` files and
    // catches runtime row conversion failures hidden from `DESCRIBE` (BUG-070, BUG-090).
    check_property(
        "dash_check_catches_runtime_cast_errors_without_database",
        15,
        |rng, _| {
            let good_rows = rng.gen_range_usize(1, 20);
            let bad_token = rng.gen_ident("bad_", 3, 7);
            (good_rows, bad_token)
        },
        |(good_rows, bad_token)| {
            if bad_token.is_empty() {
                return Ok(());
            }
            let mut csv_body = String::from("k,val\n");
            for i in 0..*good_rows {
                csv_body.push_str(&format!("r{i},{i}\n"));
            }
            csv_body.push_str(&format!("boom,{bad_token}\n"));
            sb.write("cast_fail.csv", &csv_body);
            let spec = "source \"s\" {\n  path = \"cast_fail.csv\"\n}\n\
                        query \"q\" {\n  sql = <<SQL\nSELECT k, CAST(val AS INTEGER) AS n FROM s\nSQL\n}\n\
                        plot \"p\" {\n  type = \"table\"\n  query = query.q\n}\n";
            let dash = sb.write("cast_fail.dash", spec);
            let out = sb.run(&["check", dash.to_str().unwrap()], None);
            if out.status.success() {
                return Err("check should fail on runtime CAST error in CSV rows".into());
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 4. `.dash` typo suggestions, Damerau-Levenshtein transpositions, and hints
//    Covers: BUG-040, BUG-042, BUG-045, BUG-046, BUG-054
// ---------------------------------------------------------------------------

#[test]
fn prop_dash_typo_suggestions_and_transpositions() {
    let mut lsp = LspSession::spawn(None);
    lsp.open_and_diagnose(TEST_URI, "").unwrap();

    const PLOT_ATTRS: &[&str] = &[
        "title",
        "query",
        "format",
        "series",
        "tooltip",
        "delta_format",
        "down_is_good",
        "size_scale",
    ];
    const PLOT_TYPES: &[&str] = &["line", "area", "scatter", "table", "card", "text"];

    check_property(
        "dash_typo_suggestions",
        250,
        |rng, idx| {
            let kind = idx % 6;
            match kind {
                // Misspelled plot attribute (incl. adjacent transpositions like `titel`, `qeuery`).
                0 => {
                    let target = *rng.choose(PLOT_ATTRS);
                    let typo = rng.gen_single_typo(target);
                    (kind, target.to_string(), typo)
                }
                // Misspelled plot type.
                1 => {
                    let target = *rng.choose(PLOT_TYPES);
                    let typo = rng.gen_single_typo(target);
                    (kind, target.to_string(), typo)
                }
                // Quoted query = "name" instead of query = query.name.
                2 => {
                    let qname = rng.gen_ident("sales_", 2, 6);
                    (kind, qname.clone(), qname)
                }
                // Top-level `card "x" {}` or `text "x" {}` block mistake (BUG-054).
                3 => {
                    let blk = if rng.gen_bool() { "card" } else { "text" };
                    let pname = rng.gen_ident("p_", 2, 5);
                    (kind, blk.to_string(), pname)
                }
                // Transposed/1-edit reference to a defined query name.
                4 => {
                    let qname = rng.gen_ident("revenue_", 3, 6);
                    let typo = rng.gen_single_typo(&qname);
                    (kind, qname, typo)
                }
                // Transposed/1-edit reference to a defined `$filter` name.
                _ => {
                    let fname = rng.gen_ident("channel_", 3, 6);
                    let typo = rng.gen_single_typo(&fname);
                    (kind, fname, typo)
                }
            }
        },
        |(kind, target, typo)| {
            let doc = match kind {
                0 => {
                    if PLOT_ATTRS.contains(&typo.as_str()) {
                        return Ok(());
                    }
                    format!(
                        "query \"q\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                         plot \"p\" {{\n  type = \"table\"\n  query = query.q\n  {typo} = \"v\"\n}}\n"
                    )
                }
                1 => {
                    if [
                        "bar", "line", "area", "scatter", "pie", "map", "table", "card", "text",
                    ]
                    .contains(&typo.as_str())
                    {
                        return Ok(());
                    }
                    format!(
                        "query \"q\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                         plot \"p\" {{\n  type = \"{typo}\"\n  query = query.q\n}}\n"
                    )
                }
                2 => format!(
                    "query \"{target}\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                     plot \"p\" {{\n  type = \"table\"\n  query = \"{target}\"\n}}\n"
                ),
                3 => format!("{target} \"{typo}\" {{\n  title = \"Hi\"\n}}\n"),
                4 => format!(
                    "query \"{target}\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                     plot \"p\" {{\n  type = \"table\"\n  query = query.{typo}\n}}\n"
                ),
                _ => format!(
                    "query \"q1\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                     plot \"p1\" {{\n  type = \"table\"\n  query = query.q1\n}}\n\
                     filter \"{target}\" {{\n  plot = plot.p1\n}}\n\
                     query \"q2\" {{\n  sql = <<SQL\nSELECT 1 AS a WHERE ${typo}\nSQL\n}}\n\
                     plot \"p2\" {{\n  type = \"table\"\n  query = query.q2\n}}\n"
                ),
            };
            let diags = lsp.change_and_diagnose(TEST_URI, &doc)?;
            if diags.is_empty() {
                return Err(format!(
                    "expected diagnostic for kind={kind} target={target} typo={typo}"
                ));
            }
            let combined: String = diags
                .iter()
                .filter_map(|d| d["message"].as_str())
                .collect::<Vec<_>>()
                .join(" | ");
            match kind {
                2 => {
                    let expected = format!("query = query.{target}");
                    if !combined.contains(&expected) {
                        return Err(format!("expected {expected:?} suggestion, got: {combined}"));
                    }
                }
                3 => {
                    let expected = format!("type = \"{target}\"");
                    if !combined.contains(&expected) {
                        return Err(format!("expected {expected:?} hint, got: {combined}"));
                    }
                }
                _ => {
                    if !combined.contains(target.as_str()) {
                        return Err(format!(
                            "expected diagnostic to suggest {target:?} for typo {typo:?}, got: {combined}"
                        ));
                    }
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 5. `ducklocal check`: relative SQL paths from spec folder (independent of CWD),
//    row counts, `empty` & `unresolved` lists, `--summary`, multi-error reporting
//    Covers: BUG-050, BUG-054, BUG-057, BUG-070, BUG-090
// ---------------------------------------------------------------------------

#[test]
fn prop_dash_check_reports_all_mistakes_row_counts_and_relative_paths() {
    let sb = Sandbox::new("dash-check-paths");
    let elsewhere = sb.root.join("other_cwd");
    std::fs::create_dir_all(&elsewhere).unwrap();

    check_property(
        "dash_check_relative_paths_and_counts",
        20,
        |rng, idx| {
            let n_rows = rng.gen_range_usize(1, 25);
            let quote_in_name = rng.gen_bool();
            let folder = format!("dash_{idx}");
            (folder, n_rows, quote_in_name)
        },
        |(folder, n_rows, quote_in_name)| {
            if folder.is_empty() || *n_rows == 0 {
                return Ok(());
            }
            let fname = if *quote_in_name {
                "o'brien.csv"
            } else {
                "sales.csv"
            };
            let mut csv = String::from("item,qty\n");
            for i in 0..*n_rows {
                csv.push_str(&format!("i{i},{}\n", i + 1));
            }
            sb.write(&format!("{folder}/data/{fname}"), &csv);
            let escaped = fname.replace('\'', "''");
            let spec = format!(
                "source \"src_tbl\" {{\n  path = \"data/{fname}\"\n}}\n\
                 query \"q_direct\" {{\n  sql = <<SQL\nSELECT item, qty FROM 'data/{escaped}'\nSQL\n}}\n\
                 query \"q_empty\" {{\n  sql = <<SQL\nSELECT item, qty FROM src_tbl WHERE qty < 0\nSQL\n}}\n\
                 query \"q_unresolved\" {{\n  sql = <<SQL\nSELECT * FROM table_only_in_external_db\nSQL\n}}\n\
                 plot \"p1\" {{\n  type = \"table\"\n  query = query.q_direct\n}}\n\
                 plot \"p2\" {{\n  type = \"table\"\n  query = query.q_empty\n}}\n\
                 plot \"p3\" {{\n  type = \"table\"\n  query = query.q_unresolved\n}}\n"
            );
            let dash = sb.write(&format!("{folder}/board.dash"), &spec);

            // Run from a COMPLETELY different working directory so relative paths in SQL
            // and `source` MUST resolve against the `.dash` folder, not CWD (BUG-057).
            let out = sb.run_in(&elsewhere, &["check", dash.to_str().unwrap()], None);
            if !out.status.success() {
                return Err(format!(
                    "check failed from different CWD: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let val: Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            let q_direct = val["queries"]
                .as_array()
                .and_then(|a| a.iter().find(|q| q["name"] == "q_direct"))
                .ok_or("missing q_direct in output")?;
            if q_direct["rows"].as_u64() != Some(*n_rows as u64) {
                return Err(format!(
                    "expected q_direct.rows == {n_rows}, got {q_direct}"
                ));
            }
            let empty: Vec<&str> = val["empty"]
                .as_array()
                .map(|a| a.iter().filter_map(|e| e["query"].as_str()).collect())
                .unwrap_or_default();
            if empty != vec!["q_empty"] {
                return Err(format!("expected empty=[\"q_empty\"], got {empty:?}"));
            }
            let unresolved: Vec<&str> = val["unresolved"]
                .as_array()
                .map(|a| a.iter().filter_map(|u| u["query"].as_str()).collect())
                .unwrap_or_default();
            if unresolved != vec!["q_unresolved"] {
                return Err(format!(
                    "expected unresolved=[\"q_unresolved\"], got {unresolved:?}"
                ));
            }

            // `--summary` must print exactly one line of valid JSON with matching counts & ok=true.
            let sum_out = sb.run_in(
                &elsewhere,
                &["check", dash.to_str().unwrap(), "--summary"],
                None,
            );
            if !sum_out.status.success() {
                return Err(format!(
                    "check --summary failed: {}",
                    String::from_utf8_lossy(&sum_out.stderr)
                ));
            }
            let stdout_str = String::from_utf8_lossy(&sum_out.stdout);
            if stdout_str.trim().lines().count() != 1 {
                return Err(format!("--summary must be one line: {stdout_str:?}"));
            }
            let sum: Value =
                serde_json::from_str(stdout_str.trim()).map_err(|e| format!("bad summary: {e}"))?;
            if sum["ok"] != true || sum["queries"] != 3 || sum["plots"] != 3 || sum["sources"] != 1
            {
                return Err(format!("unexpected summary counts: {sum}"));
            }
            Ok(())
        },
    );

    // Multi-error reporting: two failing queries in one `.dash` must BOTH be reported at once.
    check_property(
        "dash_check_reports_all_failing_queries_at_once",
        10,
        |rng, _| {
            let q1 = rng.gen_ident("bad_a_", 2, 5);
            let q2 = rng.gen_ident("bad_b_", 2, 5);
            (q1, q2)
        },
        |(q1, q2)| {
            let spec = format!(
                "query \"{q1}\" {{\n  sql = <<SQL\nSELECT CAST('not_a_num' AS INTEGER) AS x\nSQL\n}}\n\
                 query \"{q2}\" {{\n  sql = <<SQL\nSELECT CAST('also_bad' AS DATE) AS d\nSQL\n}}\n\
                 plot \"p1\" {{\n  type = \"table\"\n  query = query.{q1}\n}}\n\
                 plot \"p2\" {{\n  type = \"table\"\n  query = query.{q2}\n}}\n"
            );
            let dash = sb.write("multi_fail.dash", &spec);
            let out = sb.run(&["check", dash.to_str().unwrap()], None);
            if out.status.success() {
                return Err("expected multi_fail.dash to fail".into());
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.contains(q1) || !stderr.contains(q2) {
                return Err(format!(
                    "check must report BOTH {q1} and {q2} in one run: {stderr}"
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// A quoted semicolon is ordinary string data for the query command.
#[test]
fn query_preserves_quoted_semicolons() {
    let sb = Sandbox::new("semicolons");
    for text in [";", "a;b", "a;;b", "数据;表"] {
        let sql = format!("SELECT '{text}' AS v");
        let out = sb.run(&["query", "--sql", &sql], None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["rows"][0][0], text);
    }
}

// 7. `INTERVAL` formatting matches DuckDB's own `CAST(... AS VARCHAR)`
//    Covers: BUG-063
// ---------------------------------------------------------------------------

#[test]
fn prop_interval_formatting_matches_duckdb_cast() {
    let sb = Sandbox::new("interval-fmt");

    // 10 batches × 30 generated intervals = 300 generated INTERVAL cases per run,
    // shrinking down to the exact failing `(months, days, micros)` tuple!
    check_property(
        "interval_matches_duckdb_cast",
        10,
        |rng, batch| {
            let mut rows = Vec::with_capacity(30);
            if batch == 0 {
                // Seed key edge cases in batch 0 alongside random intervals.
                rows.push((0i32, 0i32, 0i64));
                rows.push((0, 1, 7_200_000_000));
                rows.push((14, 0, 0));
                rows.push((0, 0, -500_000));
                rows.push((0, 0, 3_600_000_000_000)); // 1000:00:00
                rows.push((-13, -2, -3_661_000_001));
            }
            while rows.len() < 30 {
                let months = match rng.gen_range_usize(0, 4) {
                    0 => 0,
                    _ => rng.gen_range_i64(-600, 600) as i32,
                };
                let days = match rng.gen_range_usize(0, 4) {
                    0 => 0,
                    _ => rng.gen_range_i64(-500, 500) as i32,
                };
                let micros = match rng.gen_range_usize(0, 5) {
                    0 => 0,
                    1 => rng.gen_range_i64(-1_000_000, 1_000_000),
                    2 => rng.gen_range_i64(-86_400_000_000, 86_400_000_000),
                    _ => rng.gen_range_i64(-4_000_000_000_000, 4_000_000_000_000),
                };
                rows.push((months, days, micros));
            }
            rows
        },
        |intervals| {
            if intervals.is_empty() {
                return Ok(());
            }
            let values: Vec<String> = intervals
                .iter()
                .map(|(m, d, us)| {
                    format!(
                        "(INTERVAL '{m} months' + INTERVAL '{d} days' + INTERVAL '{us} microseconds')"
                    )
                })
                .collect();
            let sql = format!(
                "SELECT iv, CAST(iv AS VARCHAR) AS expected FROM (VALUES {}) AS t(iv)",
                values.join(", ")
            );
            let out = sb.run(&["query", "--format", "md", "--sql", &sql], None);
            if !out.status.success() {
                return Err(format!(
                    "interval query failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let md = String::from_utf8_lossy(&out.stdout);
            let data_lines: Vec<&str> = md
                .lines()
                .filter(|l| l.starts_with('|'))
                .skip(2) // header + separator
                .collect();
            if data_lines.len() != intervals.len() {
                return Err(format!(
                    "expected {} markdown rows, got {}",
                    intervals.len(),
                    data_lines.len()
                ));
            }
            for (idx, line) in data_lines.iter().enumerate() {
                let cols: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
                if cols.len() != 2 {
                    return Err(format!("malformed md row {idx}: {line:?}"));
                }
                if cols[0] != cols[1] {
                    return Err(format!(
                        "interval {:?} rendered as {:?}, DuckDB CAST gave {:?}",
                        intervals[idx], cols[0], cols[1]
                    ));
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 8. Temporal rendering (`DATE` overflow/infinity, `TIMESTAMP_NS` nanos,
//    `TIMESTAMPTZ` ISO `Z`, fractional `TIME`/`TIMESTAMP`) & DuckDB 2.0 `NULL`
//    Covers: BUG-026, BUG-047, BUG-048, BUG-049, BUG-050, BUG-076
// ---------------------------------------------------------------------------

#[test]
fn prop_date_timestamp_ns_timestamptz_and_untyped_null_rendering() {
    let sb = Sandbox::new("temporal-null");

    // 10 batches × 25 generated temporal tuples = 250 generated cases.
    check_property(
        "temporal_and_null_rendering",
        10,
        |rng, batch| {
            let mut items = Vec::with_capacity(25);
            if batch == 0 {
                // Edge nanoseconds: 1ns, 100ns, 999_999_999ns, whole second.
                items.push((2026i32, 1u32, 1u32, 1u32));
                items.push((1970, 1, 1, 999_999_999));
                items.push((2026, 12, 31, 500_000_000));
                items.push((2000, 2, 29, 123_456_789));
            }
            while items.len() < 25 {
                let year = rng.gen_range_i64(1970, 2200) as i32;
                let month = rng.gen_range_usize(1, 13) as u32;
                let day = rng.gen_range_usize(1, 29) as u32;
                let nanos = rng.gen_range_usize(1, 1_000_000_000) as u32;
                items.push((year, month, day, nanos));
            }
            items
        },
        |items| {
            if items.is_empty() {
                return Ok(());
            }
            let values: Vec<String> = items
                .iter()
                .map(|(y, m, d, ns)| {
                    format!(
                        "(DATE '{y:04}-{m:02}-{d:02}', \
                          TIMESTAMP_NS '{y:04}-{m:02}-{d:02} 10:20:30.{ns:09}', \
                          TIMESTAMPTZ '{y:04}-{m:02}-{d:02} 10:20:30+00', \
                          TIME '10:20:30.5')"
                    )
                })
                .collect();
            let sql = format!(
                "SELECT d, ts_ns, tz, tm FROM (VALUES {}) AS t(d, ts_ns, tz, tm)",
                values.join(", ")
            );
            let json = sb.query_json(&sql)?;
            let rows = json["rows"].as_array().ok_or("missing rows")?;
            if rows.len() != items.len() {
                return Err(format!(
                    "row count mismatch: {} vs {}",
                    rows.len(),
                    items.len()
                ));
            }
            for (i, ((y, m, d, ns), row)) in items.iter().zip(rows).enumerate() {
                // 1. DATE ISO matches exact YYYY-MM-DD.
                let expected_date = format!("{y:04}-{m:02}-{d:02}");
                if row[0]["iso"].as_str() != Some(expected_date.as_str()) {
                    return Err(format!("row {i} DATE iso mismatch: {}", row[0]));
                }
                // 2. TIMESTAMP_NS preserves nanosecond digits (BUG-047).
                let ts_iso = row[1]["iso"].as_str().ok_or("missing ts_ns iso")?;
                let expected_frac = format!("{ns:09}");
                let expected_frac_trimmed = expected_frac.trim_end_matches('0');
                if !ts_iso.ends_with(expected_frac_trimmed) {
                    return Err(format!(
                        "row {i} TIMESTAMP_NS lost nanosecond precision: expected suffix {expected_frac_trimmed:?}, got {ts_iso:?}"
                    ));
                }
                // 3. TIMESTAMPTZ JSON carries ISO ending in `Z` (BUG-050).
                let tz_iso = row[2]["iso"].as_str().ok_or("missing tz iso")?;
                if !tz_iso.ends_with('Z') {
                    return Err(format!("row {i} TIMESTAMPTZ iso must end in Z: {tz_iso:?}"));
                }
                // 4. Fractional TIME preserves `.5` (BUG-076).
                let tm_iso = row[3]["iso"].as_str().ok_or("missing time iso")?;
                if !tm_iso.contains(".5") {
                    return Err(format!("row {i} fractional TIME truncated: {tm_iso:?}"));
                }
            }
            Ok(())
        },
    );

    // Extreme dates (`DATE 'infinity'`, `DATE '-infinity'`) & untyped NULL / struct-with-NULL
    // must never panic or crash under DuckDB 2.0 (BUG-026, BUG-048, BUG-049).
    for sql in [
        "SELECT DATE 'infinity' AS pos, DATE '-infinity' AS neg",
        "SELECT NULL AS n, {'a': NULL, 'b': 1} AS s",
    ] {
        for fmt in ["json", "md"] {
            let out = sb.run(&["query", "--format", fmt, "--sql", sql], None);
            assert!(
                out.status.success(),
                "{sql} ({fmt}) crashed/failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 9. `ducklocal query`: `--limit`, `total_rows`, `total_rows_exact`, format
//    aliases (`MD`/`markdown`), Markdown numeric right-alignment, and tail errors
//    Covers: BUG-041, BUG-046, BUG-059, BUG-089
// ---------------------------------------------------------------------------

#[test]
fn prop_query_limit_total_rows_and_hidden_tail_errors() {
    let sb = Sandbox::new("query-limit");

    check_property(
        "query_limit_and_total_rows",
        30,
        |rng, _| {
            let total = rng.gen_range_usize(1, 250);
            let limit = rng.gen_range_usize(1, 250);
            let fmt_idx = rng.gen_range_usize(0, 6);
            (total, limit, fmt_idx)
        },
        |(total, limit, fmt_idx)| {
            const FMTS: &[&str] = &["json", "JSON", "md", "MD", "markdown", "Markdown"];
            let fmt = FMTS[*fmt_idx % FMTS.len()];
            let limit_s = limit.to_string();
            let sql = format!(
                "SELECT range AS id, 'row_' || CAST(range AS VARCHAR) AS label FROM range({total})"
            );
            let out = sb.run(
                &["query", "--limit", &limit_s, "--format", fmt, "--sql", &sql],
                None,
            );
            if !out.status.success() {
                return Err(format!(
                    "query failed for total={total} limit={limit} fmt={fmt}: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            if fmt.eq_ignore_ascii_case("json") {
                let v: Value =
                    serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
                let expected_rows = (*total).min(*limit) as u64;
                if v["row_count"].as_u64() != Some(expected_rows) {
                    return Err(format!("expected row_count={expected_rows}, got {v}"));
                }
                let expected_trunc = *total > *limit;
                if v["truncated"].as_bool() != Some(expected_trunc) {
                    return Err(format!("expected truncated={expected_trunc}, got {v}"));
                }
                if v["total_rows"].as_u64() != Some(*total as u64)
                    || v["total_rows_exact"].as_bool() != Some(true)
                {
                    return Err(format!("expected total_rows={total} exact=true, got {}", v));
                }
            } else {
                // Markdown format: numeric column `id` right-aligned (`---:`), text left-aligned (BUG-046).
                let md = String::from_utf8_lossy(&out.stdout);
                let sep_line = md.lines().nth(1).ok_or("missing markdown separator line")?;
                let parts: Vec<&str> = sep_line
                    .trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .collect();
                if parts.len() != 2 || !parts[0].ends_with(':') || parts[1].ends_with(':') {
                    return Err(format!(
                        "expected numeric col right-aligned and text left-aligned, got {sep_line:?}"
                    ));
                }
            }
            Ok(())
        },
    );

    // Runtime error occurring strictly PAST `--limit` MUST fail the query (BUG-059).
    check_property(
        "query_tail_error_past_limit_never_hidden",
        15,
        |rng, _| {
            let limit = rng.gen_range_usize(1, 20);
            let fail_at = limit + rng.gen_range_usize(1, 50);
            (limit, fail_at)
        },
        |(limit, fail_at)| {
            let total = fail_at + 5;
            let sql = format!(
                "SELECT CASE WHEN range = {fail_at} THEN CAST('boom' AS INTEGER) ELSE range END AS x FROM range({total})"
            );
            let limit_s = limit.to_string();
            let out = sb.run(&["query", "--limit", &limit_s, "--sql", &sql], None);
            if out.status.success() {
                return Err(format!(
                    "query silently succeeded despite error at row {fail_at} past limit {limit}"
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 10. CLI argument walker, flag typo suggestions, English-only errors,
//     `open --state --no-launch`, and 80-column `--help`
//     Covers: BUG-040, BUG-044, BUG-045, BUG-046, BUG-098, BUG-099
// ---------------------------------------------------------------------------

#[test]
fn prop_cli_arg_walker_flag_suggestions_and_english_errors() {
    let sb = Sandbox::new("cli-args");

    // Every subcommand's `--help` must keep every line <= 80 columns (BUG-044).
    for args in [
        &["--help"][..],
        &["query", "--help"][..],
        &["schema", "--help"][..],
        &["profile", "--help"][..],
        &["open", "--help"][..],
        &["check", "--help"][..],
        &["comments", "--help"][..],
        &["presence", "--help"][..],
        &["lsp", "--help"][..],
    ] {
        let out = sb.run(args, None);
        assert!(out.status.success(), "{args:?} failed");
        let help = String::from_utf8_lossy(&out.stdout);
        for (ix, line) in help.lines().enumerate() {
            let width = unicode_width::UnicodeWidthStr::width(line);
            assert!(
                width <= 80,
                "{args:?} help line {} exceeds 80 cols ({width}): {line:?}",
                ix + 1
            );
        }
    }

    // `open --state --no-launch` must NEVER be refused as an argument error (BUG-044).
    let open_out = sb.run(&["open", "--state", "--no-launch"], None);
    if !open_out.status.success() {
        let err: Value = serde_json::from_slice(&open_out.stderr).unwrap();
        assert_ne!(
            err["error"]["kind"], "argument",
            "open --state --no-launch must not be rejected as argument error: {err}"
        );
    }

    // Property: misspelled flags, duplicate flags, invalid --limit, --database :memory:,
    // --read-write without --database, and missing files ALWAYS produce valid English JSON
    // errors with actionable suggestions.
    const KNOWN_QUERY_FLAGS: &[&str] = &["--limit", "--database", "--format", "--sql-file"];

    check_property(
        "cli_arg_errors_and_suggestions",
        60,
        |rng, idx| {
            let mode = idx % 6;
            match mode {
                // Single-edit / transposed query flag (BUG-040).
                0 => {
                    let target = *rng.choose(KNOWN_QUERY_FLAGS);
                    let body = target.trim_start_matches("--");
                    let typo = format!("--{}", rng.gen_single_typo(body));
                    (mode, target.to_string(), typo)
                }
                // Invalid --limit values (BUG-046: names the bad value, never "fitting usize").
                1 => {
                    let bad = match rng.gen_range_usize(0, 4) {
                        0 => "0".to_string(),
                        1 => format!("-{}", rng.gen_range_usize(1, 50)),
                        2 => rng.gen_ident("abc", 1, 5),
                        _ => "99999999999999999999999999999".to_string(),
                    };
                    (mode, String::new(), bad)
                }
                // Missing --database file (BUG-045: names file + hints --read-write).
                2 => {
                    let missing = format!("{}.duckdb", rng.gen_ident("missing_db_", 3, 6));
                    (mode, missing.clone(), missing)
                }
                // Missing data file in `schema` (BUG-046: English, never Chinese!).
                3 => {
                    let missing = format!("{}.csv", rng.gen_ident("missing_csv_", 3, 6));
                    (mode, missing.clone(), missing)
                }
                // `--database :memory:` rejection across commands (BUG-098).
                4 => (mode, ":memory:".to_string(), ":memory:".to_string()),
                // `--read-write` without `--database` (BUG-098).
                _ => (mode, "--read-write".to_string(), "--read-write".to_string()),
            }
        },
        |(mode, target, arg)| {
            let out = match mode {
                0 => sb.run(&["query", "--sql", "SELECT 1", arg, "1"], None),
                1 => sb.run(&["query", "--sql", "SELECT 1", "--limit", arg], None),
                2 => sb.run(&["query", "--database", arg, "--sql", "SELECT 1"], None),
                3 => sb.run(&["schema", arg], None),
                4 => sb.run(
                    &["query", "--database", ":memory:", "--sql", "SELECT 1"],
                    None,
                ),
                _ => sb.run(&["query", "--read-write", "--sql", "SELECT 1"], None),
            };
            if out.status.success() {
                return Err(format!("expected failure for mode={mode} arg={arg:?}"));
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            let err: Value = serde_json::from_str(stderr.trim())
                .map_err(|e| format!("non-JSON stderr for mode={mode}: {e} ({stderr:?})"))?;
            let msg = err["error"]["message"].as_str().unwrap_or("");
            let hint = err["error"]["hint"].as_str().unwrap_or("");
            // Must speak English — no CJK characters in CLI errors (BUG-046).
            if msg
                .chars()
                .chain(hint.chars())
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
            {
                return Err(format!("CLI emitted Chinese error text: {err}"));
            }
            match mode {
                0 => {
                    if !KNOWN_QUERY_FLAGS.contains(&arg.as_str())
                        && !msg.contains(target.as_str())
                        && !hint.contains(target.as_str())
                    {
                        return Err(format!(
                            "expected suggestion {target:?} for typo {arg:?}, got {err}"
                        ));
                    }
                }
                1 => {
                    if msg.contains("fitting usize") || !msg.contains(arg.as_str()) {
                        return Err(format!(
                            "--limit error should name bad value {arg:?} without 'fitting usize': {err}"
                        ));
                    }
                }
                2 if !msg.contains(arg.as_str()) || !hint.contains("--read-write") => {
                    return Err(format!(
                        "missing --database should name {arg:?} and hint --read-write: {err}"
                    ));
                }
                _ => {}
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 11. SQL error hints: bare keyword aliases, DuckDB 2.0 lambda arrows, and
//     CSV sniffer late-row type failures
//     Covers: BUG-036, BUG-057
// ---------------------------------------------------------------------------

#[test]
fn prop_sql_hints_keyword_alias_csv_sniffer_and_lambda_arrow() {
    let sb = Sandbox::new("sql-hints");

    // 1. DuckDB 2.0 lambda arrow `x -> e` hint (BUG-036).
    check_property(
        "lambda_arrow_hint",
        15,
        |rng, _| {
            let var = rng.gen_ident("v", 1, 4);
            let add = rng.gen_range_i64(1, 99);
            (var, add)
        },
        |(var, add)| {
            let sql = format!("SELECT list_transform([1, 2, 3], {var} -> {var} + {add})");
            let out = sb.run(&["query", "--sql", &sql], None);
            if out.status.success() {
                return Err("expected DuckDB 2.0 to reject `->` lambda".into());
            }
            let err: Value =
                serde_json::from_slice(&out.stderr).map_err(|e| format!("bad JSON: {e}"))?;
            let hint = err["error"]["hint"].as_str().unwrap_or("");
            if !hint.contains("lambda ") {
                return Err(format!("expected `lambda ...:` rewrite hint, got {err}"));
            }
            Ok(())
        },
    );

    // 2. Bare keyword aliases (`SELECT 1 at`, `SELECT count(*) at`) get keyword alias hint,
    //    while missing-clause `SELECT * FROM` must NOT get an alias hint (BUG-057).
    check_property(
        "keyword_alias_hint",
        15,
        |rng, _| {
            let val = rng.gen_range_i64(1, 500);
            let bare = rng.gen_bool();
            (val, bare)
        },
        |(val, bare)| {
            let sql = if *bare {
                format!("SELECT {val} at")
            } else {
                format!("SELECT {val} FROM")
            };
            let out = sb.run(&["query", "--sql", &sql], None);
            if out.status.success() {
                return Err(format!("expected syntax error for {sql:?}"));
            }
            let err: Value =
                serde_json::from_slice(&out.stderr).map_err(|e| format!("bad JSON: {e}"))?;
            let hint = err["error"]["hint"].as_str().unwrap_or("");
            if *bare {
                if !hint.contains("AS at") {
                    return Err(format!("expected `AS at` hint for {sql:?}, got {err}"));
                }
            } else if hint.contains("column alias") {
                return Err(format!(
                    "misleading alias hint on incomplete clause {sql:?}: {err}"
                ));
            }
            Ok(())
        },
    );

    // 3. CSV typed as numeric from first rows that hits a short marker past sample_size
    //    gets `read_csv(..., nullstr = '...')` hint instead of `schema --stats` (BUG-036).
    check_property(
        "csv_sniffed_type_hint",
        8,
        |rng, _| {
            const MARKERS: &[&str] = &["NA", "N/A", "null", "none", "-", "?"];
            (*rng.choose(MARKERS)).to_string()
        },
        |marker| {
            let mut csv = String::from("id,metric\n");
            for i in 0..2500 {
                csv.push_str(&format!("{i},{i}\n"));
            }
            csv.push_str(&format!("2500,{marker}\n"));
            let path = sb.write("late_na.csv", &csv);
            let sql = format!(
                "SELECT sum(metric) FROM read_csv_auto('{}', sample_size = 100)",
                path.to_str().unwrap().replace('\'', "''")
            );
            let out = sb.run(&["query", "--sql", &sql], None);
            if out.status.success() {
                return Err(format!("expected conversion error for marker {marker:?}"));
            }
            let err: Value =
                serde_json::from_slice(&out.stderr).map_err(|e| format!("bad JSON: {e}"))?;
            let hint = err["error"]["hint"].as_str().unwrap_or("");
            if !hint.contains(&format!("nullstr = '{marker}'")) {
                return Err(format!("expected nullstr = '{marker}' hint, got {err}"));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 12. `ducklocal schema`: natural reading-order sorting, empty files, glob-as-one,
//     case-insensitive Windows CWD relative targets, multi-relation `--stats`,
//     and `--table` typo suggestions
//     Covers: BUG-038, BUG-039, BUG-041, BUG-045, BUG-050, BUG-065, BUG-081, BUG-082
// ---------------------------------------------------------------------------

#[test]
fn prop_schema_natural_order_empty_files_case_cwd_and_table_suggestions() {
    let sb = Sandbox::new("schema-props");

    // 1. Natural reading order of numbered/mixed-case files in a folder (BUG-039).
    check_property(
        "schema_natural_reading_order",
        15,
        |rng, idx| {
            let mut nums: Vec<usize> = Vec::new();
            while nums.len() < 6 {
                let n = rng.gen_range_usize(1, 150);
                if !nums.contains(&n) {
                    nums.push(n);
                }
            }
            let mixed_case = rng.gen_bool();
            (idx, nums, mixed_case)
        },
        |(idx, nums, mixed_case)| {
            if nums.len() < 2 {
                return Ok(());
            }
            let dir_rel = format!("nat_{idx}");
            let dir = sb.root.join(&dir_rel);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for (k, n) in nums.iter().enumerate() {
                let prefix = if *mixed_case && k % 2 == 1 {
                    "Day"
                } else {
                    "day"
                };
                sb.write(&format!("{dir_rel}/{prefix}{n}.csv"), "x\n1\n");
            }
            let out = sb.run(&["schema", &dir_rel], None);
            if !out.status.success() {
                return Err(format!(
                    "schema failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let val: Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            let mut expected = nums.clone();
            expected.sort_unstable();
            let actual: Vec<usize> = val["relations"]
                .as_array()
                .ok_or("missing relations")?
                .iter()
                .filter_map(|r| {
                    let name = r["name"].as_str()?;
                    let stem = Path::new(name).file_stem()?.to_str()?;
                    let digits: String = stem.chars().filter(char::is_ascii_digit).collect();
                    digits.parse().ok()
                })
                .collect();
            if actual != expected {
                return Err(format!(
                    "expected natural order {expected:?}, got {actual:?} (relations={})",
                    val["relations"]
                ));
            }

            // Also verify `schema <dir> --stats` lists available relation names in error/hint (BUG-038).
            let stats_out = sb.run(&["schema", &dir_rel, "--stats"], None);
            if stats_out.status.success() {
                return Err("schema --stats on 6 files should require --table".into());
            }
            let err_text = String::from_utf8_lossy(&stats_out.stderr);
            let first_num = format!("{}", expected[0]);
            if !err_text.contains(&first_num) {
                return Err(format!(
                    "multi-relation --stats error should list relation names: {err_text}"
                ));
            }
            Ok(())
        },
    );

    // 2. Zero-byte CSV reports 0 rows, empty columns, and empty-file message (BUG-041),
    //    never DuckDB's stand-in `column0`.
    let empty_csv = sb.write("empty_data.csv", "");
    let empty_out = sb.run(&["schema", empty_csv.to_str().unwrap()], None);
    assert!(
        empty_out.status.success(),
        "{}",
        String::from_utf8_lossy(&empty_out.stderr)
    );
    let empty_val: Value = serde_json::from_slice(&empty_out.stdout).unwrap();
    let rel = &empty_val["relations"][0];
    assert_eq!(rel["rows"], 0);
    assert_eq!(rel["column_count"], 0);
    assert!(
        !empty_val.to_string().contains("column0"),
        "zero-byte file must not emit stand-in column0: {empty_val}"
    );

    // 3. Glob over homogeneous CSVs reads as ONE relation (kind="glob") + supports `--stats` (BUG-050, BUG-082).
    sb.write("glob_dir/part_1.csv", "k,v\na,1\n");
    sb.write("glob_dir/part_2.csv", "k,v\nb,2\n");
    let glob_pattern = sb.root.join("glob_dir").join("part_*.csv");
    let glob_out = sb.run(&["schema", glob_pattern.to_str().unwrap()], None);
    assert!(
        glob_out.status.success(),
        "{}",
        String::from_utf8_lossy(&glob_out.stderr)
    );
    let glob_val: Value = serde_json::from_slice(&glob_out.stdout).unwrap();
    assert_eq!(glob_val["relations"].as_array().unwrap().len(), 1);
    assert_eq!(glob_val["relations"][0]["kind"], "glob");
    assert_eq!(glob_val["relations"][0]["files"], 2);

    // 4. Case-differing CWD on Windows still prints relative target paths (BUG-065).
    #[cfg(windows)]
    {
        let upper_cwd = std::path::PathBuf::from(sb.root.to_string_lossy().to_uppercase());
        let file = sb.write("case_check.csv", "a\n1\n");
        let out = sb.run_in(&upper_cwd, &["schema", file.to_str().unwrap()], None);
        assert!(out.status.success());
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        let from = val["relations"][0]["from"].as_str().unwrap();
        assert!(
            !from.contains(":\\") && !from.contains(":/"),
            "schema should show relative path under case-differing CWD, got from={from:?}"
        );
    }

    // 5. `schema --database <db> --table <typo>` suggests the intended table (BUG-040, BUG-045).
    let db = sb.root.join("tables.duckdb");
    let create = sb.run(
        &[
            "query",
            "--database",
            db.to_str().unwrap(),
            "--read-write",
            "--sql",
            "CREATE TABLE customer_orders (id INT, amount DOUBLE)",
        ],
        None,
    );
    assert!(create.status.success());

    check_property(
        "schema_table_typo_suggestions",
        15,
        |rng, _| rng.gen_single_typo("customer_orders"),
        |typo| {
            let out = sb.run(
                &[
                    "schema",
                    "--database",
                    db.to_str().unwrap(),
                    "--table",
                    typo,
                ],
                None,
            );
            if out.status.success() {
                return Err(format!("expected --table {typo:?} to fail"));
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.contains("customer_orders") {
                return Err(format!(
                    "expected suggestion 'customer_orders' for typo {typo:?}, got {stderr}"
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 13. `schema --stats` / `profile`: `TIMESTAMPTZ` without ICU & CSV `null_marker`
//     Covers: BUG-028, BUG-037
// ---------------------------------------------------------------------------

#[test]
fn prop_profile_timestamptz_without_icu_and_csv_null_markers() {
    let sb = Sandbox::new("profile-props");

    // 1. Random `TIMESTAMPTZ` day distributions profile cleanly without ICU (BUG-028).
    check_property(
        "profile_timestamptz_without_icu",
        15,
        |rng, idx| {
            let count = rng.gen_range_usize(2, 12);
            let mut offsets = Vec::with_capacity(count);
            for _ in 0..count {
                offsets.push(rng.gen_range_usize(0, 30));
            }
            (idx, offsets)
        },
        |(idx, offsets)| {
            if offsets.is_empty() {
                return Ok(());
            }
            let db = sb.root.join(format!("tz_{idx}.duckdb"));
            let _ = std::fs::remove_file(&db);
            let vals: Vec<String> = offsets
                .iter()
                .map(|d| {
                    format!(
                        "(to_timestamp({}))",
                        1_767_225_600i64 + (*d as i64) * 86_400
                    )
                })
                .collect();
            let create_sql = format!(
                "CREATE TABLE ev AS SELECT ts FROM (VALUES {}) AS t(ts)",
                vals.join(", ")
            );
            let c = sb.run(
                &[
                    "query",
                    "--database",
                    db.to_str().unwrap(),
                    "--read-write",
                    "--sql",
                    &create_sql,
                ],
                None,
            );
            if !c.status.success() {
                return Err(format!(
                    "setup failed: {}",
                    String::from_utf8_lossy(&c.stderr)
                ));
            }
            let out = sb.run(
                &[
                    "schema",
                    "--database",
                    db.to_str().unwrap(),
                    "--table",
                    "ev",
                    "--stats",
                ],
                None,
            );
            if !out.status.success() {
                return Err(format!(
                    "schema --stats failed on TIMESTAMPTZ: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let val: Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            let col = &val["columns"][0];
            let unique_days: HashSet<usize> = offsets.iter().copied().collect();
            let min_d = *unique_days.iter().min().unwrap();
            let max_d = *unique_days.iter().max().unwrap();
            let expected_covered = unique_days.len() as u64;
            let expected_span = (max_d - min_d + 1) as u64;
            let expected_missing = expected_span - expected_covered;
            if col["covered_days"].as_u64() != Some(expected_covered)
                || col["span_days"].as_u64() != Some(expected_span)
                || col["missing_days"].as_u64() != Some(expected_missing)
            {
                return Err(format!(
                    "expected covered={expected_covered} span={expected_span} missing={expected_missing}, got {col}"
                ));
            }
            Ok(())
        },
    );

    // 2. Text column of numbers + one short missing marker reports `null_marker` & hint (BUG-037).
    check_property(
        "profile_detects_csv_null_marker",
        12,
        |rng, _| {
            const MARKERS: &[&str] = &["NA", "N/A", "NULL", "--", "none", "."];
            let marker = (*rng.choose(MARKERS)).to_string();
            let num_rows = rng.gen_range_usize(10, 40);
            let marker_rows = rng.gen_range_usize(1, 8);
            (marker, num_rows, marker_rows)
        },
        |(marker, num_rows, marker_rows)| {
            if marker.is_empty() || *num_rows == 0 || *marker_rows == 0 {
                return Ok(());
            }
            let mut csv = String::from("id,score\n");
            for i in 0..*num_rows {
                csv.push_str(&format!("{i},{}.5\n", i + 1));
            }
            for j in 0..*marker_rows {
                csv.push_str(&format!("{},{marker}\n", num_rows + j));
            }
            let path = sb.write("markers.csv", &csv);
            let out = sb.run(&["schema", path.to_str().unwrap(), "--stats"], None);
            if !out.status.success() {
                return Err(format!(
                    "schema --stats failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let val: Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            let score = &val["columns"][1];
            if score["null_marker"].as_str() != Some(marker.as_str())
                || score["null_marker_rows"].as_u64() != Some(*marker_rows as u64)
            {
                return Err(format!(
                    "expected null_marker {marker:?} x {marker_rows}, got {score}"
                ));
            }
            let hint = val["hint"].as_str().unwrap_or("");
            if !hint.contains("nullstr") {
                return Err(format!("expected read_csv nullstr hint, got {val}"));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 14. `ducklocal comments`: atomic writes (no temp files), numeric thread IDs,
//     and refusal to start threads on non-existent plots
//     Covers: BUG-021, BUG-043
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CommentCase {
    idx: usize,
    plot_a: String,
    plot_b: String,
    fake_plot: String,
    body: String,
    reply: String,
}

impl Shrink for CommentCase {
    fn shrink(&self) -> Vec<Self> {
        let mut out = Vec::new();
        for body in self
            .body
            .shrink()
            .into_iter()
            .filter(|s| !s.trim().is_empty())
        {
            let mut c = self.clone();
            c.body = body;
            out.push(c);
        }
        for reply in self
            .reply
            .shrink()
            .into_iter()
            .filter(|s| !s.trim().is_empty())
        {
            let mut c = self.clone();
            c.reply = reply;
            out.push(c);
        }
        out
    }
}

#[test]
fn prop_comments_atomic_writes_numeric_ids_and_real_plots_only() {
    let sb = Sandbox::new("comments-props");

    check_property(
        "comments_lifecycle_and_atomic_writes",
        18,
        |rng, idx| CommentCase {
            idx,
            plot_a: rng.gen_ident("plot_a_", 2, 5),
            plot_b: rng.gen_ident("plot_b_", 2, 5),
            fake_plot: rng.gen_ident("ghost_", 2, 5),
            body: format!("Note {} {}", idx, rng.gen_ident("msg_", 2, 8)),
            reply: format!("Reply {} {}", idx, rng.gen_ident("ans_", 2, 8)),
        },
        |case| {
            let CommentCase {
                idx,
                plot_a,
                plot_b,
                fake_plot,
                body,
                reply,
            } = case;
            let dir_rel = format!("cmt_{idx}");
            let dir = sb.root.join(&dir_rel);
            let _ = std::fs::remove_dir_all(&dir);
            let spec = format!(
                "query \"q\" {{\n  sql = <<SQL\nSELECT 1 AS a\nSQL\n}}\n\
                 plot \"{plot_a}\" {{\n  type = \"table\"\n  query = query.q\n}}\n\
                 plot \"{plot_b}\" {{\n  type = \"table\"\n  query = query.q\n}}\n"
            );
            let dash = sb.write(&format!("{dir_rel}/d.dash"), &spec);
            let dash_s = dash.to_str().unwrap();

            // 1. Adding comment on non-existent plot MUST fail and list real plots (BUG-043).
            let bad = sb.run(
                &["comments", dash_s, "--add", fake_plot, "--text", body],
                None,
            );
            if bad.status.success() {
                return Err(format!("--add succeeded on ghost plot {fake_plot:?}"));
            }
            let bad_err = String::from_utf8_lossy(&bad.stderr);
            if !bad_err.contains(plot_a) || !bad_err.contains(plot_b) {
                return Err(format!(
                    "refusal should list real plot names {plot_a:?}/{plot_b:?}: {bad_err}"
                ));
            }
            if dir.join("d.dash.comments.json").exists() {
                return Err("failed --add must not create sidecar comments file".into());
            }

            // 2. Add on real plot, then reply/resolve/reopen using bare numeric ID `1` (BUG-043).
            let added = sb.run(&["comments", dash_s, "--add", plot_a, "--text", body], None);
            if !added.status.success() {
                return Err(format!(
                    "--add on real plot failed: {}",
                    String::from_utf8_lossy(&added.stderr)
                ));
            }
            let replied = sb.run(
                &[
                    "comments",
                    dash_s,
                    "--reply",
                    "1",
                    "--text",
                    reply,
                    "--resolve",
                ],
                None,
            );
            if !replied.status.success() {
                return Err(format!(
                    "--reply 1 --resolve failed: {}",
                    String::from_utf8_lossy(&replied.stderr)
                ));
            }
            let reopened = sb.run(&["comments", dash_s, "--reopen", "1"], None);
            if !reopened.status.success() {
                return Err(format!(
                    "--reopen 1 failed: {}",
                    String::from_utf8_lossy(&reopened.stderr)
                ));
            }

            // 3. List returns thread `c1` with both messages intact.
            let listed = sb.run(&["comments", dash_s], None);
            if !listed.status.success() {
                return Err(format!(
                    "comments list failed: {}",
                    String::from_utf8_lossy(&listed.stderr)
                ));
            }
            let val: Value =
                serde_json::from_slice(&listed.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            let threads = val["threads"].as_array().ok_or("missing threads")?;
            if threads.len() != 1 || threads[0]["id"] != "c1" {
                return Err(format!("expected 1 open thread c1, got {val}"));
            }
            let comments = threads[0]["comments"]
                .as_array()
                .ok_or("missing comments")?;
            if comments.len() != 2
                || comments[0]["text"].as_str() != Some(body.trim())
                || comments[1]["text"].as_str() != Some(reply.trim())
            {
                return Err(format!("comment round-trip mismatch: {val}"));
            }

            // 4. Atomic write invariant: NO `.tmp.*` files left in directory (BUG-021).
            let mut files: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            files.sort();
            if files != vec!["d.dash", "d.dash.comments.json"] {
                return Err(format!(
                    "leftover temp files after atomic writes: {files:?}"
                ));
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// 15. Storage version error diagnosis & v1.5.5 backward/forward compatibility
//     Covers: BUG-047, BUG-049, BUG-073
// ---------------------------------------------------------------------------

#[test]
fn prop_storage_version_error_diagnosis_and_compatibility() {
    let sb = Sandbox::new("storage-compat");

    // 1. Non-DuckDB files (SQLite headers and arbitrary bytes) must NEVER falsely claim
    //    the file was created by a newer DuckDB version (BUG-073).
    check_property(
        "storage_error_no_false_too_new",
        25,
        |rng, idx| {
            let is_sqlite = idx % 3 == 0;
            let len = rng.gen_range_usize(16, 128);
            let mut bytes = Vec::with_capacity(len);
            if is_sqlite {
                bytes.extend_from_slice(b"SQLite format 3\0");
            }
            while bytes.len() < len {
                bytes.push((rng.next_u64() & 0xFF) as u8);
            }
            (is_sqlite, bytes)
        },
        |(is_sqlite, bytes)| {
            let path = sb.write("bad.duckdb", bytes);
            let out = sb.run(
                &[
                    "query",
                    "--database",
                    path.to_str().unwrap(),
                    "--sql",
                    "SELECT 1",
                ],
                None,
            );
            if out.status.success() {
                return Err("corrupt/non-DuckDB file unexpectedly opened".into());
            }
            let err: Value =
                serde_json::from_slice(&out.stderr).map_err(|e| format!("bad JSON: {e}"))?;
            let msg = err["error"]["message"].as_str().unwrap_or("");
            if msg.contains("newer") || msg.contains("STORAGE_VERSION") {
                return Err(format!(
                    "non-DuckDB file falsely diagnosed as too new: {msg:?}"
                ));
            }
            if *is_sqlite && !msg.to_ascii_lowercase().contains("sqlite") {
                return Err(format!(
                    "SQLite file should be identified as SQLite: {msg:?}"
                ));
            }
            Ok(())
        },
    );

    // 2. Real DuckDB v1.5.5 fixture opens read-only AND accepts writes under DuckDB 2.0 (BUG-047, BUG-049).
    let gz_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/duckdb-v1.5.5/data.duckdb.gz");
    let mut decoder = GzDecoder::new(std::fs::File::open(&gz_path).unwrap());
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).unwrap();
    let v155_db = sb.write("v155.duckdb", &raw);
    let ro = sb.run(
        &[
            "query",
            "--database",
            v155_db.to_str().unwrap(),
            "--sql",
            "SELECT count(*) AS n FROM duckdb_tables() WHERE NOT internal",
        ],
        None,
    );
    assert!(
        ro.status.success(),
        "v1.5.5 fixture failed to open read-only: {}",
        String::from_utf8_lossy(&ro.stderr)
    );
    let rw = sb.run(
        &[
            "query",
            "--database",
            v155_db.to_str().unwrap(),
            "--read-write",
            "--sql",
            "CREATE TABLE proptest_write_check AS SELECT 1 AS ok",
        ],
        None,
    );
    assert!(
        rw.status.success(),
        "v1.5.5 fixture failed to take writes: {}",
        String::from_utf8_lossy(&rw.stderr)
    );
}

// ---------------------------------------------------------------------------
// 16. Extension auto-install is disabled & `DUCKLOCAL_DATA_DIR` isolation holds
//     Covers: BUG-031, BUG-050, BUG-082
// ---------------------------------------------------------------------------

#[test]
fn prop_database_data_dir_isolation_and_no_extension_autoinstall() {
    let sb = Sandbox::new("isolation");

    check_property(
        "no_extension_autoinstall_and_no_data_dir_leaks",
        20,
        |rng, idx| {
            let db_backed = rng.gen_bool();
            let val = rng.gen_range_i64(-10_000, 10_000);
            (idx, db_backed, val)
        },
        |(idx, db_backed, val)| {
            let sql = format!(
                "SELECT current_setting('autoinstall_known_extensions') AS autoinstall, {val} AS v"
            );
            let out = if *db_backed {
                let db = sb.root.join(format!("iso_{idx}.duckdb"));
                let _ = std::fs::remove_file(&db);
                sb.run(
                    &[
                        "query",
                        "--database",
                        db.to_str().unwrap(),
                        "--read-write",
                        "--sql",
                        &sql,
                    ],
                    None,
                )
            } else {
                sb.run(&["query", "--sql", &sql], None)
            };
            if !out.status.success() {
                return Err(format!(
                    "query failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let v: Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
            if v["rows"][0][0] != Value::Bool(false) {
                return Err(format!(
                    "autoinstall_known_extensions MUST be false, got {}",
                    v["rows"][0][0]
                ));
            }
            if v["rows"][0][1].as_i64() != Some(*val) {
                return Err(format!("value round-trip mismatch: {v}"));
            }
            // Note: `Sandbox::run` also asserts `self.home` (DUCKLOCAL_DATA_DIR & DUCKLOCAL_CACHE_DIR)
            // has 0 files after every invocation.
            Ok(())
        },
    );
}
