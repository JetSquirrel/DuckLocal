# Working on a dashboard with the person

How to write and check a spec: [dashboard.md](dashboard.md).

## Propose instead of editing

When the person should approve a dashboard change, or asked to review it, propose it instead of editing the file: `ducklocal propose dashboard.dash --from new.dash --note "what and why"`. The spec stays as it is, and the window offers the change with its diff and checks, for the person to apply or reject. Only they can apply it, so don't write the file yourself to get round a pending or rejected proposal. Read `check` in the output and fix what failed. `ducklocal propose dashboard.dash --status` reports `pending`, `applied` or `rejected`, and `stale: true` means the spec changed since, so propose again from what it says now. Before you start, note `current_hash` from `--status` and pass it as `--based-on` to catch edits made while you worked.

## Review comments and showing your work

People review a dashboard by commenting on its plots in the window (hover a plot → **Comment**). When asked to review or address dashboard feedback, run `ducklocal comments dashboard.dash`: it lists the open threads as JSON, each with the plot it is on (`plot_title`, `plot_query`, and `plot_lines`, the line range of its `plot` block in the spec). Make the change in the spec, run `ducklocal check`, then answer each thread with `ducklocal comments dashboard.dash --reply c1 --text "what changed" --resolve` (`--reply` alone keeps it open, for a question back). When a request cannot be done in a `.dash` file — data-dependent styling, a plot type or option that does not exist — do not fake it or resolve the thread: reply saying what cannot be done and what can instead, and leave the thread open for the person to choose. The window follows both the spec and the threads live, so the person sees the redrawn plot and the reply together. `--all` includes resolved threads; `--reopen ID` and `--add PLOT --text …` exist too. The threads are kept in `dashboard.dash.comments.json` beside the spec. When the person has the spec open, the window shows you at work on its own: your `check` and `comments` runs keep your name up in the corner, and the plots your edits change, add or remove stay marked until the person has seen them. Before you edit a dashboard the person has open, say where the edit will land: `ducklocal presence dashboard.dash --doing editing --plot revenue,share` (a plot you are about to add may be named before it exists; the window holds its place). `--doing idle` when you are done; 30 seconds without a command ends it too.

## Portable projects

To keep an analysis movable, or to check one that has just arrived, use `ducklocal project init` and `ducklocal project check` in its folder. `init` lists every `.dash` file it finds as a dashboard, except those in a folder named `proposals`, which it reports under `drafts`: keep the files you pass to `propose --from` there. Read `ok`, `portable`, `problems` (each with a `hint`) and `limitations`; passing does not mean the data is the same. `project check` never reaches the network or installs anything. Don't install what it says is missing without asking. Ask before `ducklocal project relink`, because it changes the person's dashboards.

## Command reference

### Propose a dashboard change

```bash
ducklocal propose dashboard.dash --status                     # note current_hash
ducklocal propose dashboard.dash --from new.dash --note "Split revenue by region" --based-on HASH
ducklocal propose dashboard.dash --status                     # pending, applied, rejected
```

Stages `--from` (the whole new spec, or `-` for stdin) beside the spec in `dashboard.dash.proposal.json`, replacing any earlier proposal, and leaves the spec untouched. The window offers it for review: a line diff, its own run of the checks, and Apply or Reject. Applying writes the spec once, keeps the old one in `dashboard.dash.bak`, and is refused if the spec changed since the proposal; failed checks need an explicit, conspicuous override, recorded as `applied_despite_failed_checks`. Rejecting leaves the spec byte for byte. There is no command to apply: that is the person's, in the window.

Output: `{id, status, stale, base_hash, current_hash, note, author, at, decided_at, backup, applied_despite_failed_checks}`, plus after proposing `check`: `{ok, failure, unresolved, empty, truncated}`. `status` is `pending`, `applied`, `rejected`, or `none` with only `current_hash`. A proposal is staged even when `check.ok` is false, and the person sees why. Exit 2 for arguments (including a proposal identical to the spec), 1 with kind `stale` when `--based-on` no longer matches, or `io`.

### Review comments on a dashboard

```bash
ducklocal comments dashboard.dash [--all]
ducklocal comments dashboard.dash --reply c1 --text "Sorted descending" [--resolve]
ducklocal comments dashboard.dash --resolve c1
ducklocal comments dashboard.dash --reopen c1
ducklocal comments dashboard.dash --add revenue --text "…"
```

Threads people post on plots from the window, stored as `FILE.comments.json` beside the spec. With no action, prints `{file, comments_file, open, threads}`; each thread has `id`, `plot`, `plot_title`, `plot_query`, `plot_lines` (`[first, last]` line of the `plot` block in FILE, or null when the spec does not parse), `plot_missing`, `resolved`, and `comments` (`author` `user`/`agent`, `text`, `at`). An action prints `{thread}` as changed. Replies are signed `agent`; a reply to a resolved thread reopens it unless `--resolve` is also given. Unknown thread is exit 2 with a hint to list them. No window is needed; a running one shows the change within a second.

### Show the person what you are doing to a dashboard

```bash
ducklocal presence dashboard.dash --doing editing --plot revenue,share
ducklocal presence dashboard.dash --doing idle
```

When the spec is open in the running window, every command that names it — `check`, `comments`, `presence` — keeps your name up in the dashboard's corner (a click on it shows a log of what you did); 30 seconds without one, or `--doing idle`, ends the session. Edits need no announcing: when the spec changes on disk, the plots it changed, added or removed are marked as yours until the person has had each in view for a moment (a removed plot's note until dismissed). `--doing editing --plot NAMES` says where the next edit will land: those plots get a ring until it does, and a name the spec does not have yet gets a placeholder below the last row. `--doing reading` only keeps the session going. `--plot` takes comma-separated plot names; with `reading` or `idle`, an unknown plot is exit 2 with the list of plots. The name shown is `--agent`, else `DUCKLOCAL_AGENT`, else the agent the environment names (Claude, Codex, Cursor, Gemini), else "Agent". Prints `{delivered}`: false when no window is running, which is not an error. `check` marks each plot while its query runs and `comments` marks the plots it reads or answers, without being asked.

### Portable projects

```bash
ducklocal project init [DIR] [--name NAME]     # write ducklocal-project.json, listing the dashboards found
ducklocal project check [PATH]                 # what a move would break
ducklocal project relink --source orders --to data/2026/orders.csv
ducklocal project relink --data archive --to /mnt/archive/old.csv
```

An optional `ducklocal-project.json` in a folder: `{"version": 1, "name", "dashboards": ["reports/a.dash"], "data": [{"name", "path", "sample"}], "requires": {"duckdb": "v2.0.0", "extensions": ["httpfs"]}}`, with relative paths and forward slashes. Data is referenced, never copied. Opening the manifest in the window opens its dashboards, only those inside its folder.

`check` runs the `check` pipeline over each dashboard and prints `{project, manifest, ok, portable, ducklocal, duckdb, dashboards, data, extensions, problems, limitations}`, exiting 0 whatever it found. `ok: false` means something is missing or failed; `portable: false` means a path won't survive a move (absolute, outside the folder, or backslashes). Each problem has `{kind, what, hint}`, with kind `missing_source`, `missing_data`, `missing_dashboard`, `missing_extension`, `failed_check`, `not_portable` or `no_dashboards`. Statuses are `ok`, `missing`, `absolute`, `outside` and `remote` for data, `ok`, `failed`, `remote`, `missing` and `outside` for dashboards (`checked` says whether its queries ran), and `loaded`, `installed` and `missing` for extensions. It never reaches the network: a dashboard reading remote data is left unrun and listed in `limitations`, which also says what passing does not cover, such as a source with the same name and different data.

`relink` points a source at a new path in every dashboard naming it, keeping each old one as `NAME.dash.bak`, or changes a manifest data entry. It works everything out before writing, and refuses a path that isn't there. Exit 2 for arguments, 1 with kind `project` (the manifest doesn't read), `exists` (`init` won't replace one) or `not_found`.
