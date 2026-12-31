<div align="center">

<img src="assets/logo.png" width="112" alt="DuckLocal logo">

# DuckLocal

**Point it at your files. Get answers in SQL.**

A fast, native desktop workspace for CSV, Parquet, JSON, Excel and DuckDB files.<br>
No connections to set up, no schema to create, nothing uploaded.

[![Latest release](https://img.shields.io/github/v/release/JetSquirrel/DuckLocal?label=release&color=3b7bd6)](https://github.com/JetSquirrel/DuckLocal/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-3b7bd6)](LICENSE)
![Platforms](https://img.shields.io/badge/platforms-macOS%20·%20Windows%20·%20Linux-555)
![Built on DuckDB 2.0](https://img.shields.io/badge/built%20on-DuckDB%202.0-fff100?labelColor=555)

**[Download](#download)** · **[Features](#features)** · **[For AI agents](#built-for-ai-agents)** · **[Shortcuts](#keyboard-shortcuts)** · **[Privacy](#privacy)** · **[Docs](https://ducklocal.app/docs/)** · **[ducklocal.app](https://ducklocal.app/)** · **[中文文档](README.zh-CN.md)**

[![macOS](https://img.shields.io/badge/Download-macOS-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-macos-arm64.dmg)
[![Windows](https://img.shields.io/badge/Download-Windows-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-windows-x86_64.zip)
[![Linux](https://img.shields.io/badge/Download-Linux-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-linux-x86_64.tar.gz)

<img src="assets/screenshot-dashboard.png" alt="DuckLocal showing an orders dashboard with metric cards, a revenue bar chart and an orders-per-day line chart" width="100%">

</div>

## Why DuckLocal

- **Zero setup.** Open a file, a folder or a glob, and every table in it can be queried at once.
- **Private by default.** Your data never leaves your machine. There's no account and no telemetry.
- **Native and fast.** It's a Rust app built on GPUI with DuckDB inside, not a browser tab.
- **From a query to a dashboard.** Turn results into charts, and save dashboards as plain-text `.dash` files next to your data.
- **Agents can use it too.** The same binary runs headless and returns JSON, so AI agents can explore data and hand results back to your window.

How it differs from the DuckDB UI and DBeaver, and when to pick them instead: [ducklocal.app/#compare](https://ducklocal.app/#compare).

## Download

| Platform | Package | Size | Before you open it |
| --- | --- | --- | --- |
| macOS 12+ (Apple silicon) | [ducklocal-macos-arm64.dmg](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-macos-arm64.dmg) | 35 MB | Signed and notarized by Apple. Includes the Quick Look previews |
| Windows 10+ (x86_64) | [ducklocal-windows-x86_64.zip](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-windows-x86_64.zip) | 30 MB | Not code-signed yet. If SmartScreen says *Windows protected your PC*, choose **More info**, then **Run anyway** |
| Linux (x86_64) | [ducklocal-linux-x86_64.tar.gz](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-linux-x86_64.tar.gz) | 41 MB | Needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 or later) and Vulkan graphics drivers |

Each file's SHA-256 is shown on the [release page](https://github.com/JetSquirrel/DuckLocal/releases/latest), and the release notes there say what changed. DuckLocal looks for a newer version only when you ask, or at launch if you turn that on, and verifies the download's size and SHA-256 before installing it.

## Open your data

```bash
ducklocal ./logs/             # every data file under a folder, recursively
ducklocal ./billing.parquet   # one file
ducklocal './data/*.csv'      # a pattern
ducklocal warehouse.duckdb    # or an existing DuckDB database
```

You can also drag files onto the window or pick them from the file dialog. DuckLocal remembers the workspace for the next launch.

To try the dashboard in the screenshot above, run this from a checkout of the repository:

```bash
ducklocal examples/orders_dashboard/dashboard.dash
```

## Features

<table>
<tr>
<td width="50%" valign="top">

### ⌨️ SQL editor
- Highlighting that reads SQL the way DuckDB does: double-quoted names are names, not strings, and FROM-first queries are coloured too
- Autocompletion, formatting and multiple tabs
- `Cmd+Enter` / `Ctrl+Enter` runs the statement the cursor is in, and adding `Shift` runs them all
- Live preview, off until you turn it on (the eye button): the first rows show as you type, only for queries that read data on this machine
- Errors underline the spot DuckDB points at, with a tip for common slips such as a string written in double quotes
- A Plan tab beside the results draws the query plan (`EXPLAIN`) as a tree, and can run the query to show where time goes (`EXPLAIN ANALYZE`)

</td>
<td width="50%" valign="top">

### 📓 Notebooks
- One `.sql` file of SQL, Markdown, plot and dash cells, split by `-- %%` markers
- Each SQL cell has its own results, plot cells chart them, and dash cells hold a whole `.dash` dashboard with click-to-filter
- Edit or rerun a cell and the results below that read its table are marked out of date; one button runs just those
- Export as HTML, a report without the SQL, a Jupyter notebook or Markdown
- A saved notebook reopens with its last results, and says whether they still hold
- Jupyter's keys work too: Esc, then <kbd>A</kbd> or <kbd>B</kbd> adds a cell

</td>
</tr>
<tr>
<td valign="top">

### 🔍 Data exploration
- Workspaces keep tasks apart: each has its own tabs, open data and query history. The layers button in the title bar makes one and switches between them
- One sidebar for your data and your work (dashboards, notebooks, semantic models): browse tables and columns, generate a `SELECT`, change column types
- An Overview tab with per-column statistics: nulls, distinct values, range and distribution. Column stats shows them beside the table for the column you click
- Query history as a line per tab: click a run to go back to its result, or to its SQL once the result is gone

</td>
<td valign="top">

### 🧮 Results
- A grid with filtering, copying, CSV/Parquet export and built-in charts
- Select cells as in a spreadsheet, by dragging, Shift-clicking or the row numbers: see their sum, average, smallest and largest
- Copy them to paste into a spreadsheet, or as CSV, Markdown, an `INSERT` or an `IN` list
- Right-click a value to keep only it or leave it out, then turn what is left into a query with the same `WHERE`
- Go back to a query tab's earlier results without running them again, and pin the ones to keep

</td>
</tr>
<tr>
<td valign="top">

### 📊 Dashboards
- Line, bar, stacked bar, area, scatter, pie, heatmap, histogram, map and timeline charts
- Tables, metric cards with notes and tones, and text panels
- Interactive cross-filtering, and filters you type: `last 30 days`, `>= 10 and < 100`
- Queries that ask a semantic model for metrics by name, and a starter model written from your tables
- Move a plot between a dashboard and a notebook
- Number formats for money, percentages and fixed decimal places (`"usd"`, `"pct1"`, `"num2"`)

</td>
<td valign="top">

### 🧩 Databases and extensions
- Attach other DuckDB or SQLite databases next to the ones you have open
- Install, load and update extensions from the sidebar's Extensions page, including community ones such as `mssql` (SQL Server). An extension you load is loaded again each time DuckLocal opens a database. Unsigned ones, such as those you build yourself, load once you allow them
- S3 support through httpfs (credentials last only for the session)
- Amazon Athena (experimental): connect a workgroup and run a query tab there. AWS bills the run
- When a database file won't open, DuckDB explains why: the file needs a newer version, uses an old format, or is SQLite

</td>
</tr>
<tr>
<td valign="top">

### 🍎 At home on macOS
- Double-click Parquet and DuckDB files in Finder to open them
- Quick Look previews for Parquet, DuckDB, CSV, TSV and JSON Lines

</td>
<td valign="top">

### 🎨 Comfortable to use
- Light and dark themes
- Four interface sizes
- English and 简体中文

</td>
</tr>
</table>

## Keyboard shortcuts

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Run the statement the cursor is in, or the selection | <kbd>⌘</kbd> <kbd>↵</kbd> | <kbd>Ctrl</kbd> <kbd>Enter</kbd> |
| Run every statement, or every cell of a notebook | <kbd>⇧</kbd> <kbd>⌘</kbd> <kbd>↵</kbd> | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Enter</kbd> |
| Stop the running query | <kbd>⌘</kbd> <kbd>.</kbd> | <kbd>Ctrl</kbd> <kbd>.</kbd> |
| Open data | <kbd>⌘</kbd> <kbd>O</kbd> | <kbd>Ctrl</kbd> <kbd>O</kbd> |
| New / close query tab | <kbd>⌘</kbd> <kbd>T</kbd> / <kbd>⌘</kbd> <kbd>W</kbd> | <kbd>Ctrl</kbd> <kbd>T</kbd> / <kbd>Ctrl</kbd> <kbd>W</kbd> |
| Save the tab as `.sql`, or a notebook or dashboard | <kbd>⌘</kbd> <kbd>S</kbd> | <kbd>Ctrl</kbd> <kbd>S</kbd> |

<details>
<summary><b>More shortcuts, and the notebook keys</b></summary>

<br>

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Take the selected completion | <kbd>Tab</kbd> or <kbd>↵</kbd> | <kbd>Tab</kbd> or <kbd>Enter</kbd> |
| Show completions at the cursor | <kbd>⌃</kbd> <kbd>Space</kbd> | <kbd>Ctrl</kbd> <kbd>Space</kbd> |
| Turn live preview on or off | <kbd>⇧</kbd> <kbd>⌘</kbd> <kbd>L</kbd> | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>L</kbd> |
| Go to tab 1–8, or the last tab | <kbd>⌘</kbd> <kbd>1</kbd> … <kbd>⌘</kbd> <kbd>9</kbd> | <kbd>Ctrl</kbd> <kbd>1</kbd> … <kbd>Ctrl</kbd> <kbd>9</kbd> |
| Hide or show the sidebar | <kbd>⌘</kbd> <kbd>B</kbd> | <kbd>Ctrl</kbd> <kbd>B</kbd> |
| Larger / smaller / default interface | <kbd>⌘</kbd> <kbd>+</kbd> / <kbd>⌘</kbd> <kbd>−</kbd> / <kbd>⌘</kbd> <kbd>0</kbd> | <kbd>Ctrl</kbd> <kbd>+</kbd> / <kbd>Ctrl</kbd> <kbd>−</kbd> / <kbd>Ctrl</kbd> <kbd>0</kbd> |

In a notebook, <kbd>Esc</kbd> leaves the cell's editor for Jupyter-style command mode, where single keys act on the selected cell:

| In a notebook | Keys |
| --- | --- |
| Add a SQL cell above / below | <kbd>Esc</kbd>, then <kbd>A</kbd> / <kbd>B</kbd> |
| Edit the selected cell | <kbd>Enter</kbd> |
| Select the cell above / below | <kbd>↑</kbd> / <kbd>↓</kbd>, or <kbd>K</kbd> / <kbd>J</kbd> |
| Run a cell and move to the next | <kbd>⇧</kbd> <kbd>↵</kbd> |
| Run a cell and add a SQL cell below | <kbd>⌥</kbd> <kbd>↵</kbd> (<kbd>Alt</kbd> <kbd>Enter</kbd> on Windows and Linux) |

</details>

The menu bar lists every command with its shortcut. The [SQL editor guide](https://ducklocal.app/docs/sql-editor#keyboard-shortcuts) has the editing keys, and the [notebooks guide](https://ducklocal.app/docs/notebooks#keys) the notebook ones.

## Built for AI agents

The same binary runs headless and returns structured JSON, so an AI agent can explore data without opening a window, then show you the result in the window:

```bash
# Explore
ducklocal schema ./data/                                  # what can be queried, with columns
ducklocal query --sql "SELECT * FROM 'sales.csv'" --limit 20
ducklocal project check                                   # will this analysis folder work here, and if not, why

# Check
ducklocal check dashboard.dash                            # validate a dashboard spec
ducklocal check dashboard.dash --pick channel=Online --preview   # check another view, with each query's first rows
ducklocal notebook run analysis.sql --format md           # run a notebook's cells, print a report
ducklocal notebook cells analysis.sql                     # each cell's last run, and what changed since

# Hand over
ducklocal propose dashboard.dash --from new.dash          # suggest a change for a person to review
ducklocal open --run --sql "SELECT ..."                   # hand a result to the running window
ducklocal open --state                                    # read back what the window shows
```

- **[A worked investigation](examples/cloudtrail_investigation/README.md)** follows a made-up CloudTrail incident from the first query to a reviewed dashboard.
- **[The official agent skill](skills/ducklocal/SKILL.md)** teaches an agent to read the schema first, then run SQL analysis and convert files. Copy it into your project:

  ```bash
  mkdir -p /path/to/your-project/.claude/skills
  cp -R skills/ducklocal /path/to/your-project/.claude/skills/
  ```

- **Safe defaults.** Database files open read-only unless you pass `--read-write`. Run SQL you didn't write yourself with `query --restricted --allow-read PATH`, and check a dashboard you didn't write with `check --restricted --allow-read PATH`. In restricted mode, DuckDB refuses access to other files, the network, extensions and writes. It is not an OS sandbox; see [what it does and doesn't limit](docs/agent-security.md).

The [CLI guide](https://ducklocal.app/docs/cli) covers every command and option. The [handoff contract](docs/agent-handoff.md) explains how an agent stays in step with the window.

## Privacy

<img src="assets/intro.png" alt="Files and DuckDB databases flow into DuckLocal on your laptop and come out as tables and charts" width="100%">

Your data stays on your machine. DuckLocal goes online only for these optional features:

- The OpenStreetMap base map for map charts (View → Online base map, off by default)
- The update check, which downloads a newer release from dl.ducklocal.app and installs it on restart (click the version in the status bar, or turn on DuckLocal → Check for Updates at Launch, off by default)
- S3, when you configure it
- Amazon Athena (experimental), when you connect a workgroup and run a query there: the SQL goes to AWS, which bills the run
- Extensions you install
- SQL that names a remote address

There is no telemetry. [Network and privacy](docs/network-and-privacy.md) lists every network path and how to verify it.

## Documentation

The full guides are at **[ducklocal.app/docs](https://ducklocal.app/docs/)**, in ten languages (source: [JetSquirrel/ducklocal-site](https://github.com/JetSquirrel/ducklocal-site)).

| Start here | Then |
| --- | --- |
| [Getting started](https://ducklocal.app/docs/getting-started): install and run a first query | [SQL editor](https://ducklocal.app/docs/sql-editor): tabs, autocompletion, EXPLAIN and the profiler |
| [10-minute tutorial](https://ducklocal.app/docs/tutorial): from a CSV to a dashboard | [Notebooks](https://ducklocal.app/docs/notebooks): SQL, notes, plots and dashboards in one `.sql` file |
| [Data sources](https://ducklocal.app/docs/data-sources): files, folders, databases and S3 | [Dashboards](https://ducklocal.app/docs/dashboards): the `.dash` format |
| [Troubleshooting](https://ducklocal.app/docs/troubleshooting): when something doesn't open | [CLI and agent skill](https://ducklocal.app/docs/cli): every command and option |

## Development

```bash
cargo run                     # start with an empty workspace
cargo run -- ./data/logs/     # or open something straight away
./scripts/bundle.sh           # build target/release/DuckLocal.app (unsigned)
```

Release builds target macOS 12+ on Apple silicon, Linux x86_64 and Windows x86_64. `scripts/package-macos.sh` builds the signed, notarized dmg. See [development](https://ducklocal.app/docs/development).

<details>
<summary><b>Windows notes</b></summary>

```powershell
cargo build --release --locked
python scripts/check-windows.py target/release/ducklocal.exe
```

The executable opens the GUI without a console window, and Explorer and the taskbar show its embedded duck icon. CLI commands attach to the caller's console and keep redirected stdin/stdout/stderr and LSP pipes working. In PowerShell, use `Start-Process -Wait -PassThru` when you need to wait for an exit code, or a pipeline to capture JSON, for example `./ducklocal.exe query --sql "SELECT 42" | Out-String`.

For a smaller binary, build with `cargo build --profile compact --locked` (output: `target/compact/ducklocal.exe`). This optimizes the Rust code for size while DuckDB's C++ engine keeps optimization level 3; both profiles keep LTO and symbol stripping. The normal release build stays optimized for speed, so compare actual size and performance on the target machine.

To regenerate the committed Windows icon, run `python scripts/make-icons.py --windows` (requires Pillow). Normal builds need neither Python nor Pillow. MSVC builds need the Visual Studio C++ tools and the Windows SDK.

Performance probes: `cargo test --release perf_g_ -- --nocapture --test-threads=1` compares category-chart allocations, and `perf_h_` compares long-text column fitting. The output gives the time, allocation count and bytes before and after the optimization.

</details>

## Feedback

Bug reports and ideas are welcome in [GitHub Issues](https://github.com/JetSquirrel/DuckLocal/issues). For a file that won't open, include the DuckLocal version from the status bar, your system, and the error it shows.

## Built with

| Project | Used for |
| --- | --- |
| [DuckDB](https://duckdb.org/), through [duckdb-rs](https://github.com/duckdb/duckdb-rs) | The SQL engine, the file readers and extensions |
| [gpui-kit](https://crates.io/crates/gpui-kit) | The native interface, drawn with GPUI, and the SQL grammar DuckLocal's highlighting starts from |
| [calamine](https://github.com/tafia/calamine) | Reading Excel and OpenDocument spreadsheets |
| [sqlformat](https://crates.io/crates/sqlformat) | SQL formatting |
| [OpenStreetMap](https://www.openstreetmap.org/copyright) | The optional base map under map charts |

## License

[Apache-2.0](LICENSE) · Copyright © 2026 JetSquirrel
