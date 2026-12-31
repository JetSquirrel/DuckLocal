//! What DuckLocal relies on DuckDB to do, checked against the bundled one.
//!
//! Most of DuckLocal's DuckDB use is ordinary SQL that any release runs. A
//! few places lean on something narrower — a message's wording, a catalog
//! function's columns, how the C API counts statements, which statements
//! `json_serialize_sql` will serialize, how a value comes back through Arrow —
//! and those are the places a new DuckDB release changes without a compile
//! error. Each test here pins one such assumption and names the code that
//! makes it, so when the `duckdb` dependency moves (2.0 above all) a failure
//! says which assumption broke and where to look, rather than a dashboard
//! check or an open-file message quietly going wrong.
//!
//! Some of what is pinned is behaviour DuckLocal would rather not have (a
//! nanosecond timestamp shown to the microsecond, say). It is pinned as it
//! is, marked as such: a change to it is a change to look at either way.
//!
//! `files_written_by_v1_5_5_still_open` reads databases this release wrote,
//! kept gzipped under `tests/fixtures/duckdb-v1.5.5/`. Today that is
//! trivially true; its point is the day the dependency is newer.

use std::path::{Path, PathBuf};

use duckdb::Connection;

use crate::compute::query::{run_of, QueryOutcome};

fn mem() -> Connection {
    Connection::open_in_memory().unwrap()
}

/// The message DuckDB fails `sql` with.
fn error_of(conn: &Connection, sql: &str) -> String {
    match conn.prepare(sql) {
        Ok(mut statement) => statement
            .query([])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| panic!("{sql:?} did not fail")),
        Err(e) => e.to_string(),
    }
}

/// The columns `function` returns, by name.
fn columns_of(conn: &Connection, function: &str) -> Vec<String> {
    let mut statement = conn
        .prepare(&format!("DESCRIBE SELECT * FROM {function}"))
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The catalog functions' columns the sidebar, the schema command, the
/// extension list, `open_file` and alias picking select by name
/// (`schema.rs`, `db.rs`, `extensions.rs`).
#[test]
fn catalog_functions_return_the_columns_read() {
    let conn = mem();
    let expected: &[(&str, &[&str])] = &[
        (
            "duckdb_databases()",
            &[
                "database_name",
                "database_oid",
                "path",
                "type",
                "readonly",
                "internal",
                "tags",
            ],
        ),
        (
            "duckdb_tables()",
            &[
                "database_name",
                "schema_name",
                "table_name",
                "estimated_size",
                "comment",
            ],
        ),
        (
            "duckdb_views()",
            &[
                "database_name",
                "schema_name",
                "view_name",
                "internal",
                "comment",
            ],
        ),
        (
            "duckdb_columns()",
            &[
                "database_name",
                "schema_name",
                "table_name",
                "column_name",
                "data_type",
            ],
        ),
        (
            "duckdb_extensions()",
            &[
                "extension_name",
                "loaded",
                "installed",
                "install_mode",
                "extension_version",
                "installed_from",
                "description",
            ],
        ),
    ];
    for (function, wanted) in expected {
        let have = columns_of(&conn, function);
        for column in *wanted {
            assert!(
                have.iter().any(|c| c == column),
                "{function} has no {column}: {have:?}"
            );
        }
    }
    // `db.rs` reads a file database's storage version from its tags.
    let dir = scratch("tags");
    let path = dir.join("tagged.duckdb");
    let conn = Connection::open(&path).unwrap();
    let storage: Option<String> = conn
        .query_row(
            "SELECT tags['storage_version'] FROM duckdb_databases() \
             WHERE database_name = current_database()",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        storage.as_deref().is_some_and(|v| v.starts_with('v')),
        "{storage:?}"
    );
}

/// `spec::names_a_missing_table` lets `ducklocal check` without a database
/// list a query on an unknown table as unresolved instead of failing it. It
/// reads the message's words.
#[test]
fn a_missing_table_is_told_from_other_failures() {
    let conn = mem();
    conn.execute_batch("CREATE TABLE t(a INTEGER)").unwrap();
    for sql in [
        "SELECT * FROM nope",
        "SELECT * FROM main.nope",
        "SELECT * FROM nodb.nope",
    ] {
        let message = error_of(&conn, sql);
        assert!(
            crate::workspace::spec::names_a_missing_table(&message),
            "{sql}: {message}"
        );
    }
    for sql in [
        "SELECT nope FROM t",
        "SELECT 1 +",
        "SELECT CAST('x' AS INTEGER)",
    ] {
        let message = error_of(&conn, sql);
        assert!(
            !crate::workspace::spec::names_a_missing_table(&message),
            "{sql}: {message}"
        );
    }
}

/// `cli::validate_sql` is the gate that keeps `ducklocal query` and every
/// dashboard query to one statement, through the C API's
/// `duckdb_extract_statements`: a `COPY …; SELECT …` must never get past it.
#[test]
fn the_c_api_counts_statements() {
    let one = [
        "SELECT 1",
        "SELECT 1;",
        "SELECT 1;;",
        "SELECT ';' AS s",
        "SELECT 1 -- ; a comment\n",
        "SELECT 1 /* ; */",
    ];
    for sql in one {
        assert!(crate::workspace::cli::validate_sql(sql).is_ok(), "{sql:?}");
    }
    for (sql, count) in [
        ("SELECT 1; SELECT 2", 2),
        ("COPY (SELECT 1) TO 'x.csv'; SELECT 2", 2),
        ("", 0),
        ("   ", 0),
        ("-- only a comment", 0),
    ] {
        let message = crate::workspace::cli::validate_sql(sql)
            .unwrap_err()
            .message()
            .to_string();
        assert_eq!(
            message,
            format!("Expected exactly one SQL statement; found {count}"),
            "{sql:?}"
        );
    }
    let message = crate::workspace::cli::validate_sql("SELEC 1")
        .unwrap_err()
        .message()
        .to_string();
    assert!(message.starts_with("Parser Error"), "{message}");
}

/// `spec::validate_query_sql` takes "only reads" from `json_serialize_sql`,
/// which serializes SELECT-shaped statements and refuses the rest; `PIVOT`
/// is its one false refusal, let through by name. Were a release to
/// serialize `PIVOT`, the carve-out could go; were it to serialize a write,
/// the gate would open.
#[test]
fn json_serialize_sql_refuses_all_but_reads() {
    let conn = mem();
    let refused = |sql: &str| -> bool {
        conn.query_row(
            "SELECT coalesce(json_serialize_sql(?1::VARCHAR)::JSON->>'error' = 'true', true)",
            [sql],
            |row| row.get(0),
        )
        .unwrap()
    };
    for sql in [
        "SELECT 1",
        "FROM t",
        "WITH s AS (SELECT 1) SELECT * FROM s",
        "VALUES (1)",
        "TABLE t",
        "SHOW TABLES",
        "DESCRIBE t",
        "SUMMARIZE t",
    ] {
        assert!(!refused(sql), "{sql} is a read");
    }
    for sql in [
        "INSERT INTO t VALUES (1)",
        "COPY t TO 'x.csv'",
        "ATTACH 'x.duckdb'",
        "SET threads = 1",
        "CALL pragma_version()",
        "CREATE TABLE u(a INTEGER)",
        // Not a write; refused all the same, hence the carve-out.
        "PIVOT t ON a USING sum(b)",
    ] {
        assert!(refused(sql), "{sql} is refused");
    }
    // End to end, the gate keeps its promise either way.
    assert!(
        crate::workspace::spec::validate_query_sql("PIVOT t ON a IN ('x', 'y') USING sum(b)")
            .is_ok()
    );
    assert!(
        crate::workspace::spec::validate_query_sql("UNPIVOT t ON a, b INTO NAME k VALUE v").is_ok()
    );
    assert!(
        crate::workspace::spec::validate_query_sql("FROM t PIVOT (sum(b) FOR a IN ('x'))").is_ok()
    );
    assert!(crate::workspace::spec::validate_query_sql("COPY t TO 'x.csv'").is_err());
    assert!(crate::workspace::spec::validate_query_sql("SELECT 1; DROP TABLE t").is_err());
}

/// Since DuckDB 2.0 a PIVOT without an `IN` list is one statement to the C
/// API, nested or not (1.x made it two: finding the values to pivot on came
/// first), so `cli::validate_sql` lets it through like any other query.
/// The dashboard gate's carve-out then takes one that leads; a nested one
/// still fails `json_serialize_sql` and is told to name its values.
#[test]
fn a_pivot_without_values_is_one_statement() {
    for sql in [
        "PIVOT t ON a USING sum(b)",
        "SELECT * FROM (PIVOT t ON a USING sum(b))",
        "WITH p AS (PIVOT t ON a USING sum(b)) SELECT * FROM p",
    ] {
        assert!(crate::workspace::cli::validate_sql(sql).is_ok(), "{sql}");
    }
    assert!(crate::workspace::spec::validate_query_sql("PIVOT t ON a USING sum(b)").is_ok());
    let nested =
        crate::workspace::spec::validate_query_sql("SELECT * FROM (PIVOT t ON a USING sum(b))");
    assert!(nested.unwrap_err().contains("names its values with IN"));
    let message = crate::workspace::cli::validate_sql("SELECT 1; SELECT 2")
        .unwrap_err()
        .message()
        .to_string();
    assert_eq!(message, "Expected exactly one SQL statement; found 2");
}

/// How each type comes back through Arrow (`query.rs`'s
/// `value_to_string`), beyond the everyday types `borrowed_and_owned_cell_
/// formatting_agree` covers: the wide integers, the other timestamp units,
/// the time zone types, and the types Arrow has no plain form for.
#[test]
fn every_type_renders_as_pinned() {
    let conn = mem();
    let sql = "SELECT
        170141183460469231731687303715884105727::HUGEINT AS hugeint,
        340282366920938463463374607431768211455::UHUGEINT AS uhugeint,
        123456789012345678901234567890.1234567::DECIMAL(38, 7) AS dec38,
        TIMESTAMP_MS '2024-10-04 07:08:09.123' AS ts_ms,
        TIMESTAMP_S '2024-10-04 07:08:09' AS ts_s,
        TIMESTAMP_NS '2024-10-04 07:08:09.123456789' AS ts_ns,
        TIMESTAMPTZ '2024-10-04 07:08:09+02' AS tstz,
        TIMETZ '07:08:09+02' AS timetz,
        '4ac7a9e9-607c-4c8a-84f3-843f0191e3fd'::UUID AS uuid,
        'b'::ENUM('a', 'b') AS enum,
        union_value(n := 3)::UNION(n INTEGER, s VARCHAR) AS onion,
        [1, 2, 3]::INTEGER[3] AS arr,
        '{\"a\": 1}'::JSON AS json,
        INTERVAL 3 DAY AS days,
        INTERVAL '1 day 2 hours' AS day_hours,
        INTERVAL 0 SECOND AS nothing,
        '0101'::BIT AS bit,
        12345678901234567890123456789012345678901234567890::BIGNUM AS bignum";
    let QueryOutcome::Rows(result) = run_of(&conn, sql).unwrap() else {
        panic!("expected rows");
    };
    let rendered: Vec<(&str, &str)> = result
        .columns
        .iter()
        .zip(&result.rows[0])
        .map(|(c, v)| (c.name.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        rendered,
        [
            ("hugeint", "170141183460469231731687303715884105727"),
            ("uhugeint", "340282366920938463463374607431768211455"),
            ("dec38", "123456789012345678901234567890.1234567"),
            ("ts_ms", "2024-10-04 07:08:09.123"),
            ("ts_s", "2024-10-04 07:08:09"),
            ("ts_ns", "2024-10-04 07:08:09.123456789"),
            // Lossy today: the instant in UTC, with no zone said.
            ("tstz", "2024-10-04 05:08:09"),
            // Lossy today: the offset is dropped.
            ("timetz", "07:08:09"),
            ("uuid", "4ac7a9e9-607c-4c8a-84f3-843f0191e3fd"),
            ("enum", "b"),
            ("onion", "3"),
            ("arr", "[1, 2, 3]"),
            ("json", "{\"a\": 1}"),
            ("days", "3 days"),
            ("day_hours", "1 day 02:00:00"),
            ("nothing", "00:00:00"),
            // Unreadable today: Arrow hands both over as bytes, typed as
            // Binary like any BLOB. `arrow_lossless_conversion` does not
            // help: duckdb-rs ignores the extension type it adds (and the
            // same setting turns TIMETZ into 8 opaque bytes).
            ("bit", "<blob 2 bytes>"),
            ("bignum", "<blob 24 bytes>"),
        ]
    );
    // Arrow's names for them, which the result header shows.
    let types: Vec<&str> = result
        .columns
        .iter()
        .map(|c| c.duck_type.as_str())
        .collect();
    assert_eq!(
        types[0], "Decimal128(38, 0)",
        "HUGEINT arrives as a decimal"
    );
    assert_eq!(types[6], "Timestamp(Microsecond, Some(\"UTC\"))");
}

/// The bundled build loads `json` and `parquet` (the crate features) and
/// has no ICU: a TIMESTAMPTZ does not cast to DATE, which is why
/// `examples/usage_dashboard` casts through VARCHAR. A build with ICU would
/// make that detour unnecessary, and this fail.
#[test]
fn the_build_has_json_and_parquet_and_no_icu() {
    let conn = mem();
    let loaded: Vec<String> = conn
        .prepare("SELECT extension_name FROM duckdb_extensions() WHERE loaded")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for name in ["json", "parquet"] {
        assert!(
            loaded.iter().any(|l| l == name),
            "{name} not loaded: {loaded:?}"
        );
    }
    let message = error_of(
        &conn,
        "SELECT CAST(TIMESTAMPTZ '2024-10-04 07:08:09+02' AS DATE)",
    );
    assert!(message.contains("Unimplemented type for cast"), "{message}");
}

/// `storage::explain_open_failure` explains a refusal only when DuckDB
/// blamed the file's version. The version messages themselves cannot be
/// produced here — the header is checksummed, so a patched version number
/// reads as corruption — and are pinned as quoted in `storage.rs`; what can
/// be checked is that corruption is not mistaken for a version.
#[test]
fn a_corrupt_header_is_not_called_a_version() {
    let dir = scratch("corrupt");
    let path = dir.join("patched.duckdb");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE t AS SELECT 1 AS n; CHECKPOINT;")
            .unwrap();
    }
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[12..20].copy_from_slice(&9_999u64.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let message = Connection::open(&path).err().unwrap().to_string();
    assert!(message.contains("Corrupt database file"), "{message}");
    assert!(
        !crate::storage::duckdb_file::refused_for_its_version(&message),
        "{message}"
    );
}

/// Databases written by DuckDB v1.5.5 — a user's data and DuckLocal's own
/// history store — open, read back, and take writes. Each is unpacked to a
/// scratch copy first, so nothing here can rewrite the committed fixture.
#[test]
fn files_written_by_v1_5_5_still_open() {
    let dir = scratch("fixtures");
    let copy = |name: &str| {
        let to = dir.join(name);
        let gz = std::fs::File::open(fixtures().join(format!("{name}.gz"))).unwrap();
        let mut out = std::fs::File::create(&to).unwrap();
        std::io::copy(&mut flate2::read::GzDecoder::new(gz), &mut out).unwrap();
        to
    };

    let conn = Connection::open(copy("data.duckdb")).unwrap();
    let QueryOutcome::Rows(result) =
        run_of(&conn, "SELECT * FROM sales.orders ORDER BY id").unwrap()
    else {
        panic!("expected rows");
    };
    assert_eq!(result.rows, fixture_rows());
    let view: i64 = conn
        .query_row("SELECT total FROM sales.order_total", [], |r| r.get(0))
        .unwrap();
    assert_eq!(view, 3);
    let comment: String = conn
        .query_row(
            "SELECT comment FROM duckdb_tables() WHERE table_name = 'orders'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(comment, "written by DuckDB v1.5.5");
    conn.execute_batch("INSERT INTO sales.orders (id) VALUES (4)")
        .unwrap();
    drop(conn);

    let conn = Connection::open(copy("history.duckdb")).unwrap();
    // Already at the current schema version: preparing it is a no-op.
    crate::storage::history::prepare_schema(&conn).unwrap();
    let recent = crate::storage::history::recent_of(&conn, 10).unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].sql, "SELECT 42");
    assert_eq!(recent[0].row_count, Some(1));
    let files = crate::storage::history::attached_files_of(&conn).unwrap();
    assert_eq!(files[0].view_name, "orders");
    assert_eq!(
        crate::storage::history::get_setting_of(&conn, "language")
            .unwrap()
            .as_deref(),
        Some("zh")
    );
}

/// `sales.orders` as `run_of` renders it: every row of the fixture.
fn fixture_rows() -> Vec<Vec<String>> {
    [
        [
            "1",
            "9007199254740993",
            "12.500",
            "web",
            "true",
            "2026-09-01",
            "2026-09-01 08:30:00",
            "2026-09-01 06:30:00",
            "1 day 02:00:00",
            "4ac7a9e9-607c-4c8a-84f3-843f0191e3fd",
            "[1, 2]",
            "{x: 1, y: a}",
            "{k: 1}",
            "b",
            "<blob 3 bytes>",
        ],
        [
            "2",
            "-1",
            "0.000",
            "柜面",
            "false",
            "1970-01-01",
            "1970-01-01 00:00:00",
            "1970-01-01 00:00:00",
            "00:00:00",
            "00000000-0000-0000-0000-000000000000",
            "[]",
            "{x: 0, y: }",
            "{}",
            "a",
            "<blob 0 bytes>",
        ],
        [
            "3", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL",
            "NULL", "NULL", "NULL", "NULL",
        ],
    ]
    .iter()
    .map(|row| row.iter().map(|c| c.to_string()).collect())
    .collect()
}

/// Writes the fixtures `files_written_by_v1_5_5_still_open` reads. Run only
/// on the release they are named for:
/// `cargo test duckdb_contract::write_fixtures -- --ignored`.
#[test]
#[ignore]
fn write_fixtures() {
    assert_eq!(
        crate::storage::duckdb_file::library_version(),
        "v1.5.5",
        "the fixtures are v1.5.5's"
    );
    let dir = scratch("write-fixtures");

    let conn = Connection::open(dir.join("data.duckdb")).unwrap();
    conn.execute_batch(
        "CREATE SCHEMA sales;
         CREATE TYPE sales.mood AS ENUM ('a', 'b');
         CREATE TABLE sales.orders (
             id INTEGER, big BIGINT, amount DECIMAL(18, 3), channel VARCHAR,
             paid BOOLEAN, day DATE, placed TIMESTAMP, placed_tz TIMESTAMPTZ,
             took INTERVAL, ref UUID, tags INTEGER[], detail STRUCT(x INTEGER, y VARCHAR),
             attrs MAP(VARCHAR, INTEGER), mood sales.mood, raw BLOB);
         COMMENT ON TABLE sales.orders IS 'written by DuckDB v1.5.5';
         INSERT INTO sales.orders VALUES
             (1, 9007199254740993, 12.5, 'web', true, DATE '2026-09-01',
              TIMESTAMP '2026-09-01 08:30:00', TIMESTAMPTZ '2026-09-01 08:30:00+02',
              INTERVAL '1 day 2 hours', '4ac7a9e9-607c-4c8a-84f3-843f0191e3fd',
              [1, 2], {'x': 1, 'y': 'a'}, MAP {'k': 1}, 'b', 'abc'::BLOB),
             (2, -1, 0, '柜面', false, DATE '1970-01-01', TIMESTAMP '1970-01-01',
              TIMESTAMPTZ '1970-01-01 00:00:00+00', INTERVAL 0 SECOND,
              '00000000-0000-0000-0000-000000000000', [], {'x': 0, 'y': ''}, MAP {},
              'a', ''::BLOB),
             (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
              NULL, NULL);
         CREATE VIEW sales.order_total AS SELECT count(*) AS total FROM sales.orders;
         CHECKPOINT;",
    )
    .unwrap();
    drop(conn);

    let conn = Connection::open(dir.join("history.duckdb")).unwrap();
    crate::storage::history::prepare_schema(&conn).unwrap();
    crate::storage::history::record_to(
        &conn,
        &crate::storage::history::HistoryEntry {
            id: 0,
            sql: "SELECT 42".into(),
            started_at: "2026-10-11 12:00:00".into(),
            duration_ms: 3,
            row_count: Some(1),
            ok: true,
            error: None,
            thread: None,
        },
    )
    .unwrap();
    crate::storage::history::register_attached_file_to(&conn, "/data/orders.csv", "orders", "csv")
        .unwrap();
    crate::storage::history::set_setting_of(&conn, "language", "zh").unwrap();
    conn.execute_batch("CHECKPOINT").unwrap();
    drop(conn);

    std::fs::create_dir_all(fixtures()).unwrap();
    for name in ["data.duckdb", "history.duckdb"] {
        let mut file = std::fs::File::open(dir.join(name)).unwrap();
        let out = std::fs::File::create(fixtures().join(format!("{name}.gz"))).unwrap();
        let mut gz = flate2::write::GzEncoder::new(out, flate2::Compression::best());
        std::io::copy(&mut file, &mut gz).unwrap();
        gz.finish().unwrap();
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/duckdb-v1.5.5")
}

/// A fresh directory of its own per test, under the system's temp folder.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join("ducklocal-duckdb-contract")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
/// `restricted` relies on all of this, and the second half is why it has two
/// layers: an allowed directory is writable too, so the settings alone would
/// let `COPY` overwrite the very files `--allow-read` named. Should a release
/// separate reading from writing, or stop refusing any of these, this fails.
#[test]
fn locked_external_access_refuses_all_but_the_allowed_paths() {
    let base = std::env::temp_dir().join(format!("ducklocal_contract_{}", std::process::id()));
    let allowed = base.join("allowed");
    // Named to begin as `allowed` does: the check is by directory, not prefix.
    let beside = base.join("allowed_not");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&beside).unwrap();
    std::fs::write(allowed.join("in.csv"), "n\n1\n").unwrap();
    std::fs::write(beside.join("out.csv"), "n\n2\n").unwrap();
    let path = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let (inside, outside) = (path(&allowed), path(&beside));

    let conn = mem();
    conn.execute_batch(&format!(
        "SET allowed_directories = ['{inside}'];
         SET enable_external_access = false;
         SET lock_configuration = true;"
    ))
    .unwrap();
    let run = |sql: &str| {
        conn.prepare(sql)
            .and_then(|mut statement| statement.query([]).map(|_| ()))
            .map_err(|e| e.to_string())
    };
    run(&format!("SELECT * FROM '{inside}/in.csv'")).unwrap();

    for sql in [
        format!("SELECT * FROM '{outside}/out.csv'"),
        format!("SELECT * FROM '{inside}/../allowed_not/out.csv'"),
        format!("SELECT * FROM glob('{outside}/*')"),
        format!("COPY (SELECT 1) TO '{outside}/written.csv'"),
        "SELECT * FROM 'https://example.com/x.csv'".to_string(),
        "SELECT * FROM 's3://example/x.csv'".to_string(),
        "LOAD httpfs".to_string(),
    ] {
        let error = run(&sql).unwrap_err();
        assert!(error.contains("Permission Error"), "{sql}: {error}");
    }
    for sql in [
        "SET enable_external_access = true",
        "SET allowed_directories = ['/']",
        "SET lock_configuration = false",
        "RESET enable_external_access",
    ] {
        let error = run(sql).unwrap_err();
        assert!(
            error.contains("configuration has been locked"),
            "{sql}: {error}"
        );
    }

    // Pinned, and not wanted: allowed means writable.
    run(&format!("COPY (SELECT 1) TO '{inside}/written.csv'")).unwrap();
    assert!(allowed.join("written.csv").exists());
    assert!(!beside.join("written.csv").exists());
    std::fs::remove_dir_all(&base).ok();
}

/// The limits `docs/agent-security.md` states about paths: DuckDB resolves a
/// link before it compares, so one inside an allowed directory cannot lead out,
/// and a different spelling of an allowed path still works. A hard link is the
/// same file by another name, so nothing can tell: pinned, and not wanted.
#[test]
fn an_allowed_directory_keeps_links_from_leading_out_of_it() {
    let base = std::env::temp_dir().join(format!("ducklocal_links_{}", std::process::id()));
    let allowed = base.join("Allowed Long Name");
    let outside = base.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(allowed.join("in.csv"), "inside").unwrap();
    std::fs::write(outside.join("secret.csv"), "secret").unwrap();

    let mut linked = Vec::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outside.join("secret.csv"), allowed.join("file_link.csv")).unwrap();
        symlink(&outside, allowed.join("dir_link")).unwrap();
        linked.extend(["file_link.csv", "dir_link/secret.csv", "dir_link/*.csv"]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        // Creating these takes a privilege not every Windows account has.
        if symlink_file(outside.join("secret.csv"), allowed.join("file_link.csv")).is_ok() {
            linked.push("file_link.csv");
        }
        if symlink_dir(&outside, allowed.join("dir_link")).is_ok() {
            linked.extend(["dir_link/secret.csv", "dir_link/*.csv"]);
        }
        // A junction takes no privilege.
        let made = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(allowed.join("junction"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        linked.extend(["junction/secret.csv", "junction/*.csv"]);
    }
    std::fs::hard_link(outside.join("secret.csv"), allowed.join("hard.csv")).unwrap();

    let path = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let inside = path(&allowed);
    let conn = mem();
    conn.execute_batch(&format!(
        "SET allowed_directories = ['{inside}'];
         SET enable_external_access = false;
         SET lock_configuration = true;"
    ))
    .unwrap();
    let read = |file: &str| {
        conn.query_row(
            &format!("SELECT string_agg(content, '') FROM read_text('{file}')"),
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .map_err(|e| e.to_string())
    };
    assert_eq!(
        read(&format!("{inside}/in.csv")).unwrap().unwrap(),
        "inside"
    );

    for file in linked {
        let error = read(&format!("{inside}/{file}")).unwrap_err();
        assert!(error.contains("Permission Error"), "{file}: {error}");
    }
    // One link in the way fails the whole recursive glob, rather than skipping.
    let error = read(&format!("{inside}/**/*.csv")).unwrap_err();
    assert!(error.contains("Permission Error"), "{error}");
    let outside_uri = path(&outside.join("secret.csv"));
    let error = read(&format!("file:///{}", outside_uri.trim_start_matches('/'))).unwrap_err();
    assert!(error.contains("Permission Error"), "{error}");

    // Pinned, and not wanted: `docs/agent-security.md` says so.
    assert_eq!(
        read(&format!("{inside}/hard.csv")).unwrap().unwrap(),
        "secret"
    );

    // Windows spells one file many ways, and each means the file it names.
    #[cfg(windows)]
    {
        let upper = inside.to_uppercase();
        assert_eq!(read(&format!("{upper}/IN.CSV")).unwrap().unwrap(), "inside");
        let back = allowed.to_string_lossy().replace('/', "\\");
        let verbatim = format!(r"\\?\{back}\in.csv");
        assert_eq!(read(&verbatim).unwrap().unwrap(), "inside");
        let unc = format!(
            r"\\localhost\{}$\Windows\win.ini",
            back.chars().next().unwrap()
        );
        let error = read(&unc).unwrap_err();
        assert!(error.contains("Permission Error"), "{error}");
    }
    std::fs::remove_dir_all(&base).ok();
}

/// `restricted::Policy::classify` reads this off a failed statement.
#[test]
fn running_out_of_memory_says_so() {
    let conn = mem();
    conn.execute_batch("SET temp_directory = ''; SET memory_limit = '20MB'")
        .unwrap();
    let error = conn
        .query_row(
            "SELECT count(*) FROM (SELECT repeat('x', 1000) s, i FROM range(5000000) t(i) \
             ORDER BY s, i DESC)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_err();
    assert!(error.to_string().contains("Out of Memory Error"), "{error}");
}

/// DuckDB installs a known extension the moment a query needs one — a
/// download — unless told not to, so `duckdb_file::config`, where every DuckLocal
/// connection starts, says so; loading what is already installed stays on.
#[test]
fn connections_never_install_extensions_on_their_own() {
    let setting = |conn: &Connection, name: &str| -> String {
        conn.query_row(
            &format!("SELECT current_setting('{name}')::VARCHAR"),
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let stock = mem();
    assert_eq!(
        setting(&stock, "autoinstall_known_extensions"),
        "true",
        "DuckDB's own default"
    );
    let ours =
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap();
    assert_eq!(setting(&ours, "autoinstall_known_extensions"), "false");
    assert_eq!(setting(&ours, "autoload_known_extensions"), "true");
}

/// DuckDB autoloads ICU while binding the statement that needs it, and that
/// statement then cannot bind the functions ICU overloads (the error names
/// a wrong function, a different one from run to run); the next statement
/// can. `db::preload_extensions` loads ICU first, so the first one works
/// too. Skipped where ICU is not installed, as on CI.
#[test]
fn a_preloaded_icu_formats_a_converted_timestamp_first_time() {
    let sql = "SELECT strftime(TIMESTAMP '2026-10-20 01:02:03' AT TIME ZONE 'UTC', '%m-%d')";
    let installed: bool = mem()
        .query_row(
            "SELECT count(*) > 0 FROM duckdb_extensions() WHERE extension_name = 'icu' AND installed",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if !installed {
        return;
    }
    let preloaded = mem();
    crate::compute::db::preload_extensions(&preloaded);
    let formatted: String = preloaded.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(formatted, "10-20");
}

/// DuckDB 2.0 lets the NULL type leave the binder, and duckdb-rs panics on
/// the Arrow Null it becomes, top-level or nested. `duckdb_file::config` sets
/// `legacy_disable_null_type` to keep it in; this pins both halves, so the
/// day the setting goes (or duckdb-rs learns Null) says so here.
#[test]
fn an_untyped_null_is_typed_by_the_legacy_setting() {
    use duckdb::arrow::datatypes::DataType;
    let sql = "SELECT NULL AS a, {'x': NULL} AS b, [NULL] AS c";
    let types = |conn: &Connection| {
        let mut stmt = conn.prepare(sql).unwrap();
        stmt.execute([]).unwrap();
        (0..3).map(|ix| stmt.column_type(ix)).collect::<Vec<_>>()
    };
    let free = types(&mem());
    assert_eq!(free[0], DataType::Null);
    let configured =
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap();
    assert!(
        !format!("{:?}", types(&configured)).contains("Null"),
        "{:?}",
        types(&configured)
    );
    let outcome = run_of(&configured, sql).unwrap();
    let QueryOutcome::Rows(result) = outcome else {
        panic!("expected rows");
    };
    assert_eq!(result.rows[0][0], "NULL");
}

/// A database DuckLocal creates is written in the format DuckDB 1.x wrote
/// (`v1.0.0+`, as the v1.5.5 fixtures are), not 2.0's own, which 1.x cannot
/// open; `duckdb_file::config` pins `storage_compatibility_version` for it.
#[test]
fn a_new_database_file_opens_in_duckdb_1() {
    let tags = |conn: &Connection| -> String {
        conn.query_row(
            "SELECT tags::VARCHAR FROM duckdb_databases() \
             WHERE NOT internal AND database_name <> 'memory'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let dir = scratch("storage");
    let pinned = Connection::open_with_flags(
        dir.join("pinned.duckdb"),
        crate::storage::duckdb_file::config().unwrap(),
    )
    .unwrap();
    assert_eq!(tags(&pinned), "{storage_version=v1.0.0+}");
    // Unpinned, the default is 2.0's own format.
    let free = Connection::open(dir.join("free.duckdb")).unwrap();
    assert!(tags(&free).contains("v2."), "{}", tags(&free));
}

/// The bundled DuckDB names itself a release, so INSTALL looks for
/// extensions under `v2.0.1/` rather than under its commit, which
/// extensions.duckdb.org does not serve. duckdb-rs 1.20000.0 packaged the
/// v2.0.0 tag as `v2.0.0-dev88614`; 1.20000.1 reports `v2.0.0` itself
/// (duckdb-rs#918), and 1.20001.0 reports `v2.0.1`. A newer bundled commit
/// fails here on purpose.
#[test]
fn bundled_duckdb_is_v2_0_1() {
    let (version, source_id, codename): (String, String, String) = mem()
        .query_row(
            "SELECT library_version, source_id, codename FROM pragma_version()",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(source_id, "8d78114e90", "the bundled DuckDB moved");
    assert_eq!(version, "v2.0.1");
    assert_ne!(codename, "Development Version");
}

/// The pin above lowers what a new file is written as, never what an
/// existing one is read as: a file in 2.0's own format — from the duckdb
/// CLI, Python, or DuckLocal before the pin — opens with `duckdb_file::config`, by
/// path or by ATTACH, and takes writes without being rewritten as 1.x.
#[test]
fn a_file_in_2_0_format_opens_with_the_pinned_config() {
    let dir = scratch("v2_format");
    let path = dir.join("v2.duckdb");
    let _ = std::fs::remove_file(&path);
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE t AS SELECT 1 AS n; CHECKPOINT;")
        .unwrap();

    let pinned =
        Connection::open_with_flags(&path, crate::storage::duckdb_file::config().unwrap()).unwrap();
    pinned
        .execute_batch("INSERT INTO t VALUES (2); CHECKPOINT;")
        .unwrap();
    let (count, tags): (i64, String) = pinned
        .query_row(
            "SELECT (SELECT count(*) FROM t), tags::VARCHAR FROM duckdb_databases()              WHERE database_name = 'v2'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 2);
    assert!(tags.contains("v2."), "{tags}");
    drop(pinned);

    let attached =
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap();
    let path = path.to_str().unwrap().replace('\\', "/");
    attached
        .execute_batch(&format!("ATTACH '{path}' AS other (READ_ONLY)"))
        .unwrap();
    let count: i64 = attached
        .query_row("SELECT count(*) FROM other.t", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 2);
}
