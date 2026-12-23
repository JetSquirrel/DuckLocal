# DuckLocal CLI reference

## Quick reference

| To | Run |
|---|---|
| See what can be queried | `ducklocal schema ./data/` (files, folders, globs), `--database DB`, `--table NAME` for one relation whole, `--full` |
| Profile columns before presenting them | `ducklocal schema FILE --stats [--columns a,b]`; add `--correlations` to see which numbers move together |
| Run one statement | `ducklocal query --sql "…"` or `--sql-file FILE` (`-` is stdin), `[--limit N] [--format md\|html] [--database DB [--read-write]]` |
| Run SQL built from data | add `--restricted --allow-read PATH` (below) |
| Check a dashboard spec | `ducklocal check FILE.dash [--preview] [--pick NAME=VALUE] [--set NAME=TEXT] [--summary]`: [check.md](check.md) |
| Ask a semantic model | `ducklocal metrics`, `metrics compile\|query`: [metrics.md](metrics.md) |
| Run or resume a notebook | `ducklocal notebook run\|cells FILE.sql`: [notebook.md](notebook.md) |
| Show work in, or read, the window | `ducklocal open …`, `ducklocal open --state`: [window.md](window.md) |
| Propose, comments, presence, project | [dashboard-collab.md](dashboard-collab.md) |

Exit 0 is success, 2 a mistake in the arguments, statement count or spec, 1 an SQL, database or I/O failure; an error is one JSON object on stderr, `{"error":{"kind","message","hint"}}` ([Output](#output)).

## Invocation

```bash
ducklocal --help
ducklocal --version
ducklocal query --help
ducklocal query --sql "SELECT 1 AS n"
ducklocal query --sql "SELECT 1 AS n" --format md
ducklocal query --sql "SELECT * FROM 'sales.csv'" --format html > sales.html
ducklocal query --sql-file analysis.sql --limit 100
ducklocal query --sql-file - < analysis.sql
ducklocal query --database warehouse.duckdb --sql "SHOW TABLES"
```

`--format json` (default) is the contract below; `--format md` renders the same result as a Markdown table to read or quote: dates and timestamps in ISO form, DECIMALs with their digits, `NULL` as `NULL`, `|` escaped and newlines as `<br>` so a cell cannot break the table, `_0 rows._` after an empty result and `_Truncated at N of M rows…_` (`of at least M` when the count stopped) when a limit cut it short. `--format html` renders the same values as one self-contained page (inline style and script, nothing fetched) with the row and column counts, the SQL behind it, sortable columns, a row filter and the same truncation note; it opens from disk and can be published as is, for example on GitHub Pages. Use JSON whenever a program parses the value; the counts and digits are the same either way.

Use exactly one `--sql`/`--sql-file`. A file is UTF-8, `-` means stdin. Exactly one SQL statement is accepted using DuckDB's real parser; comment/quoted semicolons work and scripts are rejected before execution. Flags cannot repeat. Unknown flags, missing values, and invalid limits fail. Use separate option values, not `--flag=value`.

`--limit N` is positive, defaults to 1000, and caps output rows. A 2,000,000-cell budget also applies. Past the cap, rows are counted without being read, up to 100,000 more, for `total_rows`; this is not a computation or memory limit. Paths resolve against the working directory. Quote shell paths and escape SQL apostrophes by doubling them: `'O''Brien.csv'`. Quote SQL identifiers with double quotes.

Without `--database`, each call has a new in-memory database. `--database PATH` opens an existing file read-only. `--read-write` requires `--database` and authorizes database writes/creation at that path, not parent directory creation. Do not silently fall back to memory after open/lock errors. When DuckDB refuses a database file, the error message first gives the reason read from the file's header (newer DuckDB, v0.9-era file, SQLite, not a database) and what to run instead; relay it rather than retrying. No GUI history/settings/registered views are read or changed. A GUI path named like a command (`query`, `schema`, `open`, `check`, and the hidden `profile`, `lsp`) must be written with `./`, e.g. `./query`.

`--target athena://REGION/WORKGROUP` is experimental: the engine it runs on is in preview at AWS. Builds before 0.8.0, and ones made without the `athena` feature, answer that they have no Athena target. It sends the SQL to Amazon Athena's DuckDB engine, which bills the run, so use it only when the person asked for it by name. It takes one statement, no `--database` and no `--restricted`, and the result's `execution` then names the region, workgroup, Athena's `execution_id` and its `usage`. Every result's `execution` says where it ran; `"target": "local"` is this machine.

## Map what can be queried

```bash
ducklocal schema ./data/                         # files, folders, globs
ducklocal schema --database warehouse.duckdb     # tables and views
ducklocal schema warehouse.duckdb --table orders # one relation, whole
ducklocal schema ./logs/ --full                  # everything, however large
```

One JSON object: `{detail, relations, without_columns, files_truncated?, hint?}`. Each relation has `name`, `kind` (`file`, `table`, `view` or `workbook`), `from` — the SQL that reads it, ready to follow `FROM` (a quoted path for a file, a quoted identifier where needed) — `rows`, `column_count` and, unless summarized, `columns: [{name, type}]`. `rows` is the catalog's estimate for a table, exact for Parquet, and `null` where it would need a scan (CSV/JSON, views). Up to 12 relations and 400 columns, `detail` is `"full"`; past that it is `"summary"`: the 5 relations with the most rows keep their columns, the rest list name, kind, rows and column count, and `hint` says to use `--table NAME` or `--full`. PATHs expand like a drop on the GUI (folders recursively, hidden files skipped, at most 256 files — past that the listing and `--table` have `files_truncated: true` and the `hint` says so); a PATH that is a database file is the same as `--database`. A workbook is listed with its `sheets` and no columns — `--stats` reads its first sheet. `--table` takes a relation's `name`, a file's name (`orders.csv`), or a file's name without its extensions (`orders`) when only one file listed has it; two such files are exit 2 with both named. A missing PATH or an unknown `--table` is exit 2.
## Column statistics

```bash
ducklocal schema sales.csv --stats
ducklocal schema --database warehouse.duckdb --table "my orders" --stats
ducklocal schema wide.parquet --stats --columns region,amount
ducklocal schema sales.csv --stats --correlations
```

A glob whose matches are all one format is one relation (`kind: "glob"`, `files` its match count, `from` the quoted glob), read as a `.dash` `source` reads it; a glob over mixed formats, and a folder, list their files one by one.

`--stats` profiles one relation: the only one the arguments name, or the one `--table` picks (two or more without `--table` is exit 2). The relation is a data file (`csv`/`tsv`/`txt`/`parquet`/`json`/`ndjson`/`jsonl`) or a glob over such files, a workbook (`xlsx`/`xls`/`xlsb`/`ods`; its first sheet is imported as a TEMP table and profiled), or, with `--database`, a table/view name; a dotted name is `schema.table` and each part is quoted. It cannot be combined with `--full`. `--columns NAMES` (comma-separated, matched ignoring case; an unknown name is exit 2) profiles only those columns, in that order, and the object adds `column_count`, the relation's total. Without it every column is profiled; a wide relation is read in batches of columns, so thousands of columns cost time, not memory. If a profile still runs out of memory (columns each holding millions of distinct values or long text), the error's `hint` says to profile fewer columns with `--columns`. `ducklocal profile TARGET [--database PATH]` is the older, deprecated spelling of the same report.

One JSON object: `target`, `relation`, `row_count`, `elapsed_ms`, and `columns` in relation order. Per column `name`, `type`, `nulls`, `distinct`, `unique` (only when `distinct` equals `row_count`), `min`, `max` as text; numeric columns add `decimals` (the digits after the point actually used, not the declared scale), `median` (a value the column holds, never an interpolation) and `max_over_median`; DATE/TIMESTAMP columns add `covered_days`, `span_days` and `missing_days`. `LIST`/`STRUCT`/`MAP`/`UNION` columns report `nulls` only. A text column that holds numbers and one short word besides — R's `NA`, `N/A`, `-` — adds `null_marker` (the word) and `null_marker_rows`, and the object gains a `hint` naming those columns and the `read_csv(..., nullstr = ...)` that reads them as numbers: such a column's `nulls` is 0 and its `min`/`max` sort as text until it is read that way.

`--correlations` (with `--stats`) adds `correlations`: `pairs`, how many pairs of numeric columns have one, and `strongest`, up to 20 of them as `{"columns": [a, b], "r": 0.93, "rows": n}`, by the size of Pearson's `r` over the `rows` where both hold a finite value. It pairs at most 32 numeric columns (more is exit 2: pick them with `--columns`) and costs one more pass. Use it to decide what to look at, not as the answer: `r` sees straight lines only, an id or a running total correlates with anything that grows, and neither says what causes what. Query the pair before reporting it.

Read it before choosing how to present a column. `missing_days` above 0 means the series has holes, so a continuous line or an evenly spaced axis would misstate it. A large `max_over_median` means a linear scale rounds the small values to nothing. `decimals` is what a number should be formatted to; `DECIMAL(38,10)` holding two-decimal money reports 2.

A CSV whose reader typed a column from its first rows and then met a word it could not convert fails with a `hint` naming that word as `nullstr`, or `sample_size = -1` for a longer value.

Statistics are exact and scan the whole relation; `--limit` does not apply. It is a read, but a full one: on a very large file it costs a full pass.
## Discover, aggregate, convert

Confirm the actual schema before using `amount`:

```bash
ducklocal query --sql "DESCRIBE SELECT * FROM 'sales.csv'"
ducklocal query --sql "SELECT * FROM 'sales.csv'" --limit 20
ducklocal query --sql "SELECT sum(amount) AS total FROM 'sales.csv'"
ducklocal query --sql "DESCRIBE SELECT * FROM 'events.json'"
```

Only after authorizing the destination and checking for an existing file:

```bash
ducklocal query --sql "COPY (SELECT * FROM 'sales.csv') TO 'sales.parquet' (FORMAT PARQUET)"
ducklocal query --sql "SELECT count(*), sum(amount) FROM 'sales.parquet'"
```

Explicit authorized persistence across calls:

```bash
ducklocal query --database warehouse.duckdb --read-write --sql "CREATE TABLE sales AS SELECT * FROM 'sales.csv'"
ducklocal query --database warehouse.duckdb --sql "SELECT count(*) FROM sales"
```
## Restricted queries

```bash
ducklocal query --restricted --allow-read ./data --sql "SELECT * FROM 'data/sales.csv'"
ducklocal query --restricted --database app.duckdb --timeout 10 --memory-limit 512MB --sql "SELECT count(*) FROM orders"
```

`--restricted` runs one SELECT (`FROM`, `VALUES`, `SHOW`, `DESCRIBE` and `SUMMARIZE` count; `EXPLAIN`, `PRAGMA` and top-level `PIVOT` do not, and a PIVOT that names its values works as a subquery: `SELECT * FROM (PIVOT t ON a IN ('x', 'y') USING sum(b))`) that can read only the `--database` file and the files and folders named by `--allow-read` (repeatable; each must exist). DuckDB refuses every other file, every URL, every extension, and any change of settings. `--timeout` (default 60 seconds) and `--memory-limit` (default `2GB`, nothing spills to disk) bound it. JSON output adds `restricted`: `{allow_read, timeout_seconds, memory_limit}`. Exit 1 with kind `policy_denied` (refused; never retried unrestricted), `policy_setup` (the limits could not be applied; nothing ran), `timeout` or `resource_limit`; exit 2 for `--read-write` with `--restricted`, or `--allow-read`, `--timeout` or `--memory-limit` without it. It binds the SQL, not the command line, and is not an operating-system sandbox; `schema`, `profile`, `project check` and `open --run` do not run restricted. `docs/agent-security.md` has the threat model and limits per platform.

CSV, JSON, and Parquet work with bundled support; no extra DuckDB CLI is required. Extensions are not automatically installed, though already installed extensions may autoload. Explicit INSTALL/LOAD requires authorization. Read-only database mode does not prevent filesystem/network side effects: COPY may write output even from a read-only database. Never automatically retry writes.
## JSONL and nested JSON

Gzipped text files (`.json.gz`, `.csv.gz`) count as data files too. `read_ndjson_objects` is the reader for newline-delimited JSON (one object per line, `.jsonl`/`.ndjson`); `read_json`/`read_json_auto` read JSON documents (an array or a single object). Name the reader explicitly for a JSONL file rather than relying on auto-detection. `json_extract_string(col, '$.a.b[0].c')` walks a nested path — object keys and array indexes — and answers VARCHAR:

```bash
ducklocal query --sql "SELECT json_extract_string(event, '$.payload.items[0].sku') AS sku, count(*) AS n FROM read_ndjson_objects('events.jsonl') GROUP BY 1 ORDER BY n DESC"
```

Use `json_extract` instead when the leaf is not a string and you want it as JSON.
## Output

Success is one JSON object on stdout:

```json
{"columns":[{"name":"n","type":"Int32"}],"rows":[[1]],"row_count":1,"truncated":false,"total_rows":1,"total_rows_exact":true,"elapsed_ms":1,"execution":{"target":"local","engine":"duckdb","version":"v2.0.1"}}
```

Columns/row arrays preserve order and duplicate names. `type` uses Arrow debug names, not SQL type names. `row_count` is the number returned. `total_rows` is how many rows the statement produced, so a truncated preview still answers "how many?" without a second `COUNT(*)`; when `total_rows_exact` is false the count stopped 100,000 rows past the cap and `total_rows` is only a lower bound. Neither is an affected-row count. Zero-row results retain columns. DDL/DML are real result sets, often with a `Count` column; INSERT/COPY typically return `[[N]]`, CREATE TABLE often returns zero rows. `elapsed_ms` covers preparation, execution, and row encoding, not connection/input setup. `execution` says where the query ran: `target` is `local` (this machine's embedded DuckDB, the only target today), with the `engine` and its `version`. Where the data came from is a separate question: a local run can read remote files.

- NULL → `null`; text/enum → strings; booleans/finite floats → native JSON.
- Integers within ±9,007,199,254,740,991 → numbers; larger values → `{"encoding":"integer","value":"..."}` exact decimal text. Decimal → `{"encoding":"decimal","value":"123.450"}`.
- Blob/geometry → `{"encoding":"hex","value":"00ff"}` lowercase bytes (WKB for geometry).
- Date → `{"encoding":"date","unit":"Day","value":"1","iso":"1970-01-02"}` days since 1970-01-01. Timestamp → `{"encoding":"timestamp","unit":"Microsecond","value":"1792458123500000","iso":"2026-10-20T01:02:03.5"}` counts since Unix epoch. Time → `{"encoding":"time","unit":"Microsecond","value":"123456","iso":"00:00:00.123456"}` since midnight. Units can be Second/Millisecond/Microsecond/Nanosecond as appropriate; counts are exact strings, including infinity sentinels. `iso` is the same value as ISO 8601 text for reading, with as many fraction digits as the unit holds (nine for Nanosecond); a timestamp from a column with a time zone (Arrow metadata) is a UTC instant and its `iso` ends in `Z`.
- Interval → `{"encoding":"interval","months":1,"days":2,"nanos":"3000"}`.
- Nonfinite floats → `{"encoding":"float","value":"NaN"}`, `"inf"`, or `"-inf"`.
- List/array → recursively encoded arrays. Struct → `{"encoding":"struct","fields":[["name",VALUE],...]}`. Map → `{"encoding":"map","entries":[[KEY,VALUE],...]}`. Nested NULL remains null, never the string `"NULL"`.
- Union → `{"encoding":"union-value","value":VALUE}`; active value only, not the member tag, so not a lossless union round trip.
- Non-null nested HUGEINT/UHUGEINT/DECIMAL(38,0) fails because the pinned Arrow wrapper cannot reliably distinguish them. Explicitly CAST these fields to VARCHAR in SQL rather than risk precision/sign loss. Other unsupported types fail clearly too.

Temporal values are counts, not text. When a person reads the output rather than a program — a dashboard, a report — CAST the column to VARCHAR in SQL (`CAST(made_at AS VARCHAR)`) for the ISO form. (`--format md` already renders dates and timestamps readably.)

Check exit status before parsing. Codes: 0 success, 2 arguments/statement count, 1 SQL/database/I/O/output error. Errors are one object on stderr with empty stdout:

```json
{"error":{"kind":"sql","message":"...","hint":"..."}}
```

`hint` is present when there is a known next step — a misspelled flag's likely meaning, `--read-write` for a write refused on a read-only database, `ducklocal schema` for a table that does not exist, `TRY_CAST` for a value that will not convert — and absent otherwise.

Kinds: `argument`, `sql`, `database`, `io`, `output`, `spec` for a `.dash` mistake, and `not_running`/`refused`/`timeout`/`launch` for `open`. Help/version are plain text. A broken stdout pipe cannot guarantee a complete/empty stream. Errors may follow already-performed side effects; inspect before retrying. Never report a failed query as empty data or use truncated previews as complete statistics.
