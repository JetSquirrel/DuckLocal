# DuckLocal 0.3.2 invariant audit

The original audit at `a77064f` reported 133 conditions across SQL, dashboards, math, state and persistence. It classified 44 as proved, 28 as conditional and 61 as refuted. These are historical classifications. The recovered summary table has 100 rows. The original review also describes grouped conditions in its narrative. Source locations refer to the audit snapshot.

The current CLI and LSP regression suite lives in [tests/invariants_audit.rs](tests/invariants_audit.rs). Internal checks live with their implementations. Passing examples establish coverage of those inputs only.

## Verification on the audit branch

The executable audit contains 17 CLI/LSP regression checks. Internal tests cover numeric sorting, chart layout, decimal rounding, UTF-8 history dates, spreadsheet conversion and S3 canonical query ordering. The retained regression programs assert the desired behavior against the implementation.

Review remains open for historical findings without a corresponding implementation check. These include persistence across concurrent recent-file updates, watch behavior on coarse-timestamp filesystems, and platform-specific installer behavior. A draft PR allows those items to be tracked separately from the verified changes.

The original line inventory counted 37,199 runtime lines under `src/`. The same inventory script now counts 33,711, a reduction of 3,488. Test-only code and the feature-gated scroll benchmark are excluded in both counts. The 8,500-line lower bound of the Tier 2 estimate still requires a further reduction of 5,012 runtime lines.

## Historical classifications

| Audit ID | Original location | Condition | Original classification |
|---|---|---|---|
| `INV-SQL-01` | `src/query.rs` | Markdown export escapes table delimiters after literal backslashes | `REFUTED` |
| `INV-SQL-02` | `src/query.rs:1062-1104` | Every `validate_readonly_sql` query has `returns_rows == true` | `REFUTED` |
| `INV-SQL-03` | `src/query.rs:712-779` | `error_byte_range` maps CRLF SQL errors & rejects `LINE 0:` | `REFUTED` |
| `INV-SQL-04` | `src/script.rs:127-135` | `script::split` matches DuckDB `;` boundaries on `$` identifiers | `REFUTED` |
| `INV-SQL-05` | `src/spec/filter.rs:70-187` | `placeholders` ignores mid-ident `$` and digit-leading `$1$` | `REFUTED` |
| `INV-SQL-06` | `src/spec/source.rs:42-85` | `source::expand` preserves valid SQL across comments/semicolons/CTEs | `REFUTED` |
| `INV-SQL-07` | `src/schema_cli.rs:530-541` | `schema_cli::quote` emits valid SQL after `FROM` for all table names | `REFUTED` |
| `INV-SQL-08` | `src/db.rs:516-540` | `database_alias_of` never collides case-insensitively with `main` | `REFUTED` |
| `INV-SQL-09` | `src/db.rs:576-592` | `detach_database_of` switches off active DB regardless of alias casing | `REFUTED` |
| `INV-SQL-10` | `src/profile.rs:75-106,166,438` | `profile` handles dotted tables, `DATE 'infinity'`, and large spreads | `REFUTED` |
| `INV-SQL-11` | `src/overview.rs:264-299` | `distribution_sql` produces valid `equi_width_bins` for `TIMESTAMP_NS` | `REFUTED` |
| `INV-SQL-12` | `src/ui/sidebar/sql.rs:70-93` | `table_info_text` emits exact 2-cell Markdown rows for all schemas | `REFUTED` |
| `INV-SQL-13` | `src/spec/prepare.rs:764-821` | `group_thousands`/`round_fraction` preserves large `DECIMAL` digits | `REFUTED` |
| `INV-SQL-14` | `src/query.rs:1084-1089` | `is_subquery(sql)` iff `sql` is a safe read-only `FROM (...)` subquery | `REFUTED` |
| `INV-SQL-15` | `src/cli.rs:612-654` | `validate_sql` RAII FFI teardown order & single-statement soundness | `PROVED` |
| `INV-SQL-16` | `src/query.rs:123-152,227-233` | JSON integer exactness (`±(2^53-1)`) & non-finite float tagging | `PROVED` |
| `INV-SQL-17` | `src/query.rs:417-444,1289,1349` | `split_seconds`/`format_date`/`format_interval` overflow-free totality | `PROVED` |
| `INV-SQL-18` | `src/query.rs:55-121,610-689` | `run_cli_of`/`run_of` row/cell budgets & bounded `COUNT_AHEAD` | `PROVED` |
| `INV-SQL-19` | `src/script.rs:46-231` | `script::split` strict termination & UTF-8 char-boundary span safety | `PROVED` |
| `INV-SQL-20` | `src/spec/prepare.rs:672-721` | `fill_missing_days` bounded `<= MAX_BARS` & overflow-free `NaiveDate` | `PROVED` |
| `INV-SQL-21` | `src/cli.rs:335-355` | `edit_distance` totality, symmetry, $\Theta(\|a\|\|b\|)$ termination | `PROVED` |
| `INV-SQL-22` | `src/db.rs:99-117` | `expand_tilde` UTF-8 boundary & `compact_home_under` path boundary | `PROVED` |
| `INV-SQL-23` | `src/query.rs:712-779` | `error_byte_range` panic-free UTF-8 char-boundary spans | `PROVED` |
| `INV-SQL-24` | `src/query.rs:588,820,899,1043` | `explain_of`/`profile_of`/`export_of` anti-smuggling & `run_searching` restore | `PROVED_CONDITIONAL` |
| `INV-SQL-25` | `src/query.rs:1337`, `sidebar/sql.rs:55` | `format_time` non-negative domain; `alter_column_type_sql` local trust | `PROVED_CONDITIONAL` |
| `INV-MATH-01` | `src/spec/plot.rs:369-394` | `GroupedBars::layout` panic-free for all `bounds.size.width >= 0` | `REFUTED` |
| `INV-SPEC-02` | `src/spec/syntax.rs:566-628` | `syntax::parse` terminates cleanly without stack overflow | `REFUTED` |
| `INV-SPEC-03` | `src/spec/comments.rs:80-96` | `Comments::add` never overflows `u64` or duplicates thread IDs | `REFUTED` |
| `INV-MATH-04` | `src/ui/results.rs:251-285` | `sorted_rows` comparator is a strict weak order with `-inf < x < inf` | `REFUTED` |
| `INV-MATH-05` | `src/spec/format.rs:55-151` | `NumberFormat::full`/`ticks` preserve finiteness & sign on finite `f64` | `REFUTED` |
| `INV-MATH-06` | `src/ui/chart.rs:552-618` | `pie_slices` emits strictly positive finite `f32` values | `REFUTED` |
| `INV-MATH-07` | `src/spec/wheel.rs:119-163` | `table_scrolled` yields clamped edges to `Stack` without reverse-scroll | `REFUTED` |
| `INV-SPEC-09` | `src/spec/model.rs:304-338` | `Spec::locate` resolves innermost block/ref using `end_col` | `REFUTED` |
| `INV-SPEC-10` | `src/spec/model.rs:1372-1391` | `model::is_numeric` accepts only scalar numeric types (not `INTEGER[]`) | `REFUTED` |
| `INV-SPEC-11` | `src/spec/model.rs:703-725` | `model::query` rejects duplicate `sql` attributes | `REFUTED` |
| `INV-SPEC-12` | `src/spec/complete.rs:180-208` | `inside_heredoc` ignores `<<DELIM` inside comments/strings | `REFUTED` |
| `INV-SPEC-13` | `src/spec/complete.rs:284-291` | `block_at` respects cursor column on single-line blocks | `REFUTED` |
| `INV-SPEC-14` | `src/spec/lsp.rs:370-377,533-551` | `lsp::complete_at` replaces CJK prefixes & stays within EOL | `REFUTED` |
| `INV-SPEC-15` | `src/spec/lsp.rs:581-603`, `syntax.rs:206` | `lsp::position_of` excludes `\r` on CRLF diagnostic spans | `REFUTED` |
| `INV-SPEC-16` | `src/spec/presence.rs:205-229` | Initial `Did::Read(plots)` capped at `MAX_LOG_ENTRIES` (64) | `REFUTED` |
| `INV-MATH-17` | `src/spec/view.rs:1719`, `plot.rs:916` | `render_pie` finite share on `1e308`; `SeriesPlot` non-inverted x-range | `REFUTED` |
| `INV-MATH-18` | `src/ui/results.rs:103-105,593` | `render_td` ElementId injective for `>= 10_000` columns | `REFUTED` |
| `INV-MATH-C1`..`C12` | `plot.rs`, `tiles.rs`, `geo.rs`, `view.rs`, `results.rs`, `highlight.rs`, `presence.rs` | 12 conditional bounds/finiteness/partition invariants (all callers audited) | `PROVED_CONDITIONAL` |
| `INV-MATH-P1`..`P23` | `source.rs`, `syntax.rs`, `model.rs`, `highlight.rs`, `complete.rs`, `lsp.rs`, `comments.rs`, `presence.rs`, `wheel.rs`, `view.rs`, `plot.rs`, `geo.rs`, `tiles.rs`, `chart.rs`, `results.rs`, `inspect.rs`, `scale.rs` | 23 unconditional termination, UTF-8/UTF-16 safety, float/tick/quantile/scale/JSON-format proofs | `PROVED` |
| `INV-STATE-01` | `src/state.rs:89-93,141-162` | `toggle_sidebar` eventual persistence ordering (`SeqCst` + mutex) | `PROVED_CONDITIONAL` |
| `INV-STATE-02` | `src/state.rs:485-527,639-701` | Row-count cache key injectivity, view existence soundness, workbook sheets | `REFUTED` |
| `INV-STATE-03` | `src/state.rs:304-350`, `history.rs:392` | Attached-DB dual-store atomicity & case-insensitive detach cleanup | `REFUTED` |
| `INV-STATE-04` | `src/state.rs:84,186-202` | `open_requests` non-negativity & liveness | `PROVED_CONDITIONAL` |
| `INV-STOR-01` | `src/storage.rs:45-77` | `file_kind` / `kind_of` bounded 116-byte read & slice panic-freedom | `PROVED` |
| `INV-STOR-02` | `src/storage.rs:81-120` | `explain_open_failure` version monotonicity (`Some > None` bug) | `REFUTED` |
| `INV-HIST-01` | `src/history.rs:11,99-194` | Migration downgrade guard, v4 DDL idempotency, `COMMIT` rollback | `REFUTED` |
| `INV-HIST-02` | `src/history.rs:231-237` | `recent_of` `usize -> i64` limit cast non-negativity | `REFUTED` |
| `INV-HIST-03` | `src/history.rs:158-161,401-422` | `get_setting_of` non-NULL `VARCHAR` safety | `PROVED_CONDITIONAL` |
| `INV-REC-01` | `src/recents.rs:16,37-112` | Canonical `remove`, concurrent RMW linearizability, `list() <= MAX` | `REFUTED` |
| `INV-QTAB-01` | `src/query_tabs.rs:26-44` | `from_json` total safety & `active < tabs.len()` | `PROVED` |
| `INV-WATCH-01` | `src/spec/watch.rs:10-65` | Debounce "two unchanged polls" & same-len coarse-mtime detection | `REFUTED` |
| `INV-WATCH-02` | `src/spec/watch.rs:43-66` | `Debounce::observe` panic-freedom & at-most-once firing per burst | `PROVED` |
| `INV-STAB-01` | `src/spec/tabs.rs:15-29`, `app.rs:176` | Renamed dashboard `OpenDocument.title` survives relaunch | `REFUTED` |
| `INV-SACT-01` | `src/ui/sidebar/actions.rs:119-153` | `remove_files` drops only owned view in main DB atomically | `REFUTED` |
| `INV-SACT-02` | `src/ui/sidebar/actions.rs:27-53` | `refresh_catalog` single-flight guard | `PROVED_CONDITIONAL` |
| `INV-SEXT-01` | `src/ui/sidebar/extensions.rs:32-108` | Stale extension-list rejection & action mutual exclusion | `PROVED_CONDITIONAL` |
| `INV-SMOD-01` | `src/ui/sidebar/mod.rs:353-359` | `render_history_item` `&date[5..]` UTF-8 char-boundary safety | `REFUTED` |
| `INV-SMODL-01` | `src/ui/sidebar/model.rs:7-24,78-107` | `SchemaNodeKind::is_section` partition & `new` default purity | `PROVED` |
| `INV-SS3-01` | `src/ui/sidebar/s3.rs:141-195,257-265` | S3 lazy-load `Failed` retryability & no permanent `Loading` wedge | `REFUTED` |
| `INV-SSEL-01` | `src/ui/sidebar/selection.rs:10-85` | `FileSelection` uniqueness & `targets` non-emptiness | `PROVED_CONDITIONAL` |
| `INV-SSEL-02` | `src/ui/sidebar/selection.rs:89-133` | `ColumnPick` single-table homogeneity, uniqueness, rank order | `PROVED` |
| `INV-STREE-01` | `src/ui/sidebar/tree.rs:113,208,306` | Tree node ID injectivity & local-file cross-DB binding isolation | `REFUTED` |
| `INV-STREE-02` | `src/ui/sidebar/tree.rs:335-359` | `filter_tree` structural termination & empty-query identity | `PROVED` |
| `INV-COMP-01` | `src/ui/completion.rs:379-392` | `identifier_insert` emits valid SQL for all catalog identifiers | `REFUTED` |
| `INV-COMP-02` | `src/ui/completion.rs:398-422` | `identifier_prefix_before` UTF-8 boundary safety & bounded scan | `PROVED` |
| `INV-COMP-03` | `src/ui/completion.rs:253-353` | `collect_candidates` `<= 50` cap, uniqueness, case-folding | `PROVED_CONDITIONAL` |
| `INV-WS-01` | `src/ui/workspace.rs:197-1027` | `Workspace` non-empty strip & `0 <= active < tabs.len()` | `PROVED` |
| `INV-WS-02` | `src/ui/workspace.rs:421,603-605` | Tab ID monotonicity, no `u64` overflow, & uniqueness | `REFUTED` |
| `INV-WS-03` | `src/ui/workspace.rs:402-415,563,663` | Quit persistence serialized against in-flight background writes | `REFUTED` |
| `INV-WS-04` | `src/ui/workspace.rs:734-762` | `remove_secondary_enter_newline` char-boundary & non-underflow | `PROVED_CONDITIONAL` |
| `INV-APP-01` | `src/app.rs:31-58` | `file_url_path` authority whitelist & Windows drive-letter decode | `REFUTED` |
| `INV-S3-01` | `src/s3.rs:17,87-127` | `list_objects` pagination termination & `MAX_LIST_ENTRIES` cap | `REFUTED` |
| `INV-S3-02` | `src/s3.rs:137-160,199-230,332-377` | AWS SigV4 query sort order, endpoint path/port normalization, host check | `REFUTED` |
| `INV-S3-03` | `src/s3.rs:214,344` | `sigv4_authorization` `&amz_date[..8]` char-boundary safety | `PROVED_CONDITIONAL` |
| `INV-REM-01` | `src/remote.rs:658-664` | `ducklocal open` preserves `~/...` tilde resolution | `REFUTED` |
| `INV-REM-02` | `src/remote.rs:300-324` | Atomic `gui-endpoint.json` publication & Windows ACL/rename safety | `REFUTED` |
| `INV-REM-03` | `src/remote.rs:400-446` | `read_bounded_line` byte cap & wall-clock deadline enforcement | `PROVED_CONDITIONAL` |
| `INV-REM-04` | `src/remote.rs:125,334-386` | `accept_loop` `<= 16` concurrent handler threads & leak-free permit | `PROVED` |
| `INV-XLS-01` | `src/excel.rs:58-77,109-134` | `column_names` DuckDB case-insensitive uniqueness & non-empty ident | `REFUTED` |
| `INV-XLS-02` | `src/excel.rs:64-101` | Excel table replacement atomicity on mid-import failure | `REFUTED` |
| `INV-XLS-03` | `src/excel.rs:174,245-278` | Lossless `Data::DateTimeIso` coercion & sub-second preservation | `REFUTED` |
| `INV-XLS-04` | `src/excel.rs:187-190` | `as_i64_float` exact IEEE-754 integer conversion | `PROVED` |
| `INV-ENC-01` | `src/ui/encoding.rs:29-31,112-215` | `applies_to` guarantees binder-safe `Encoding::sql` | `REFUTED` |
| `INV-ENC-02` | `src/ui/encoding.rs:245-252` | `Encoding::dash` preserves SQL string verbatim (`\r\n` stripped) | `REFUTED` |
| `INV-ENC-03` | `src/ui/encoding.rs:221-264` | `Encoding::dash` heredoc delimiter collision freedom & termination | `PROVED_CONDITIONAL` |
| `INV-DDB-01` | `src/duckdb_contract.rs:58-757` | Bundled DuckDB v2.0.0 settings & contract alignment | `PROVED_CONDITIONAL` |
| `INV-SRC-01` | `src/sources.rs:14-95,139-266` | Glob data-file filtering, bounded walk, multi-DB reporting, verbatim paths | `REFUTED` |
| `INV-SRC-02` | `src/sources.rs:100-133` | `natural_cmp` strict weak order for `slice::sort_by` | `PROVED` |
| `INV-SRC-03` | `src/sources.rs:270-297` | `match_pattern` $O(PN)$ polynomial termination (no ReDoS) | `PROVED` |
| `INV-EXT-01` | `src/extensions.rs:99-116` | `apply_of` SQL injection prevention | `PROVED_CONDITIONAL` |
| `INV-SET-01` | `src/setup.rs:183-235` | Windows `Path` `REG_EXPAND_SZ` preservation, idempotency, `;` safety | `REFUTED` |
| `INV-SET-02` | `src/setup.rs:17-18,291-314` | `claude_skill_status` checks both `SKILL.md` and `references/cli.md` | `REFUTED` |
| `INV-SET-03` | `src/setup.rs:102-172` | Unix `install_command` non-overwrite & symlink atomicity | `REFUTED` |
| `INV-CRSH-01` | `src/crash.rs:4-183`, `Cargo.toml:92` | Crash report uniqueness, clock-rollback survival, multi-window log | `REFUTED` |
| `INV-WIN-01` | `src/windows.rs:4-28` | Win32 inherited handle preservation across `AttachConsole` | `PROVED_CONDITIONAL` |
