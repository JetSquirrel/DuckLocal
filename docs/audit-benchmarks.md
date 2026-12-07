# DuckLocal 0.3.2 benchmark comparison

Windows test-profile medians in milliseconds. The baseline comes from the successful ten-group run recorded before implementation. The current run used the same Cargo test profile and one test thread. These measurements include debug-mode application code. The test fixtures and archive timings are local, so ratios should be confirmed independently for release builds.

`cargo test --locked --test perf_benchmarks bench_ -- --nocapture --test-threads=1`

| Benchmark | Baseline (ms) | Current (ms) | Baseline / current |
|---|---:|---:|---:|
| 01a cli::validate_sql x10 queries | 157.565 | 1.783 | 88.37× |
| 01b spec::validate_query_sql x10 queries | 325.356 | 5.740 | 56.68× |
| 02a profile::run table (40 cols x 50k rows) | 190.548 | 221.197 | 0.86× |
| 02b profile::run CSV (40 cols x 20k rows) | 12520.915 | 819.734 | 15.27× |
| 03a results::sorted_rows numeric (100k rows) | 348.035 | 63.464 | 5.48× |
| 03b results::sorted_rows text (100k rows) | 194.705 | 93.015 | 2.09× |
| 04a results::filter ASCII table (100k x 8, 'city_7') | 162.276 | 87.120 | 1.86× |
| 04b results::filter Unicode table (100k x 8, 'order_999') | 161.190 | 30.648 | 5.26× |
| 04c results::filter Unicode table (100k x 8, '上海_仓库_7') | 102.905 | 35.754 | 2.88× |
| 05a query::run_of mixed (100k x 8) | 280.249 | 226.993 | 1.23× |
| 05b query::run_of temporal w/ frac (100k x 6) | 380.319 | 202.623 | 1.88× |
| 05c query::run_cli_of mixed+frac ts (20k x 8) | 240.040 | 192.293 | 1.25× |
| 05d query::format_markdown (20k x 8) | 167.695 | 82.875 | 2.02× |
| 06a spec::syntax::lex long line (2500 list items) | 1125.066 | 1.212 | 928.27× |
| 06b spec::syntax::parse (50q/50p/10f) | 1.343 | 0.959 | 1.40× |
| 06c spec::model::validate (50q/50p/10f) | 0.440 | 0.491 | 0.90× |
| 06d spec::complete::complete at end of large file | 1.567 | 1.251 | 1.25× |
| 06e spec::filter::placeholders (45KB SQL) | 0.323 | 0.359 | 0.90× |
| 07a spec::prepare bar (100k unique bands -> 200) | 172.749 | 87.958 | 1.96× |
| 07b spec::prepare line (100k rows, 10 series) | 77.394 | 61.181 | 1.27× |
| 07c spec::prepare scatter (100k rows, 6 series) | 73.942 | 83.412 | 0.89× |
| 07d ChartData::prepare time series (100k x 8) | 164.812 | 77.592 | 2.12× |
| 07e chart::pie_slices (50k points -> top 8) | 28.961 | 6.743 | 4.29× |
| 08a GeoData::detect (50k rows -> 20k cap) | 60.986 | 40.640 | 1.50× |
| 08b GeoData::from_columns sized (50k rows) | 69.426 | 48.683 | 1.43× |
| 09a db::attach_data_file_of (4 sheets x 5k rows) | 358.062 | 292.668 | 1.22× |
| 10a script::split (5k statements, ~350KB) | 2.179 | 2.423 | 0.90× |
| 10b completion::collect_candidates (1k tbls, miss) | 1.669 | 1.733 | 0.96× |
| 10c completion::collect_candidates (1k tbls, hit) | 1.816 | 1.901 | 0.96× |
| 10d workspace::duplicate_titles (5k items) | 71.571 | 1.374 | 52.09× |
| 10e spec::source::expand (20 sources, 500 predicates) | 0.389 | 0.439 | 0.89× |
| 11a spec::lsp::LineIndex::position_of (500 offsets) | — | 0.173 | — |
| 11b spec::lsp::diagnose (50q/50p w/ SQL check) | — | 20.108 | — |
| 11c spec::plot::one_year (1500 date points) | — | 0.087 | — |

A ratio above 1 means the measured median decreased. The in-memory wide-table profile remains slower than its recorded baseline. The CSV profile benefits from batching aggregates into fewer file scans. The secondary UI/LSP group was added after the baseline run.
