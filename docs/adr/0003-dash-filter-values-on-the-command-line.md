# ADR 0003: Give a `.dash` filter its value on the command line: `--pick` and `--set`

- Status: Proposed
- Date: 2026-12-13

## Context

### What an agent cannot ask today

A `.dash` file has two kinds of filter (ADR 0002):

- **Click filters** (`filter "channel" { plot = plot.revenue }`). A click on a bar or a table row picks a value. A query that reads `$channel` is narrowed to it, unless the query is the picking plot's own: a filter never narrows the plot it is picked on (`filter.rs`). A `multiple = true` filter on a bar collects several values, and NULL can be one of them.
- **Typed filters** (`filter "period" { type = "time" column = day default = "last 30 days" }`). The person types a Malloy-style expression into a box, and every query that reads `$period` is narrowed to it. Blank text means `TRUE`.

An agent sees a dashboard in two ways, and neither can choose a filter value:

- `ducklocal check FILE` runs every query with nothing picked and each typed filter at its `default`. That is what the dashboard shows when it opens, and nothing else.
- `ducklocal open --state` reports what the person has picked in the window: each click filter's `values` and each typed filter's `text` (`view.rs`, `Dashboard::summary`). It reports row counts only, not the narrowed results, and the agent cannot ask for other values.

So an agent cannot answer "what does this dashboard show for Web, last week?" without asking the person to click. It also cannot check that a filter really narrows anything. The warnings in `check` (PR #160) say only that the text reads `$name`. They do not say that any row is affected.

### What Dash does

Plotly's Dash serves an app over MCP (`dash/mcp`, Dash 4.5). Each callback becomes a tool: an agent passes input values and gets the outputs back, a table as at most 50 rows of markdown and a figure as an image. A single registry of prop roles (`prop_roles.py`) produces each tool's description, input schema and result format, "so they can't drift".

Dash's callbacks are Python code. `.dash` has no code, and this ADR keeps it that way. What is borrowed is only this: an agent hands the dashboard the inputs a person would give it, and reads back what it would show.

## Decision

### 1. Two flags, on `check` first

`ducklocal check` gains `--pick` for click filters and `--set` for typed ones:

```sh
ducklocal check orders.dash --pick channel=Web --set period="last week"
ducklocal check orders.dash --pick channel=Web --pick channel=App --preview
ducklocal check orders.dash --set period= --summary
```

`check` already does everything else this needs: it parses the spec, opens the connection (`--database`, or in memory), sets the search path, enforces the `--restricted` policy, and runs each query the way the window does. With these flags it runs the same queries with the values given. Everything `check` reports today keeps its meaning, now for that view: `rows`, `empty`, `unresolved` and the column checks.

`ducklocal open FILE` gains the same two flags in a later step (section 7).

### 2. `--pick NAME=VALUE`

- `NAME` is a click filter's name. Everything after the first `=` is the value, with no quoting or splitting of its own. A filter name is an identifier and cannot contain `=`.
- The value is text. It reaches the SQL as a string literal written by DuckLocal, quotes doubled, and DuckDB casts it to the column's type. This is the same `Pick::predicate_on` path the window's click takes. So `--pick day=2026-09-01` and `--pick amount=42` work on a `DATE` and a number column.
- `null` alone is SQL NULL. To pick the text `null`, write `\null`. A leading `\` is dropped and nothing else is special, so `\\x` is the text `\x`. This matches the escape in ADR 0002's string expressions.
- To pick several values on a `multiple = true` filter, repeat the flag: `--pick channel=Web --pick channel=App`. Values are never split on commas, because a value can contain one. Repeating a filter that is not `multiple` is an error, because the window could not reach that state either.
- An empty value (`--pick channel=`) is the empty string, not "nothing picked". To leave a filter unpicked, leave its flag out.

### 3. `--set NAME=TEXT`

- `NAME` is a typed filter's name, and `TEXT` is exactly what a person would type into its box: an expression in ADR 0002's grammar for the filter's `type`.
- It replaces the filter's `default`. `--set period=` (blank) is `TRUE`, the way an emptied box is. This is how to see the dashboard without its default.
- Repeating `--set` for one filter is an error. A box holds one text.
- Time expressions are read against the clock now, in the dashboard's `timezone`, as the window reads them. `check` does not take a fixed "now" (section 8).

### 4. What is refused

Each of these is exit 2, kind `argument`, and nothing runs:

- a `NAME` the spec has no filter for (the message names the closest one, as other `check` names do);
- `--pick` on a typed filter, or `--set` on a click filter (the message names the right flag);
- a click filter picked twice that is not `multiple`, or a typed filter set twice;
- `--set` text that does not parse. The message is the parse error the window shows under the box, and names the filter;
- `--preview` with `--summary`, because one is rows and the other is one line of counts (added while building `--preview`).

A spec mistake still comes first: a file that does not validate reports its diagnostics (exit 2, kind `spec`) before any flag is read against it.

### 5. What the run means

The values given are applied exactly as the window applies them: `filter::predicates_for`, the picking plot's own query left unnarrowed, every query that reads a typed filter narrowed. A filter without a flag behaves as when the dashboard opens: a click filter is unpicked (`TRUE`), and a typed filter is at its `default`. A view given on the command line is a view the window could also show.

### 6. What the report says

The report is `check`'s report, unchanged in shape. Three things are added.

**Each filter says the value it ran with,** using the field names `open --state` uses:

- a click filter adds `picked`, `values` (a list, `null` for NULL), and `matched`;
- a typed filter adds `text` (what the queries read: the `--set` text, else the default) and `picked`.

`matched` is `false` when the picked values select no row of the picking plot's own query: that query's result, unnarrowed, filtered by the same predicate. A value spelled differently from the data (`web` where the data says `Web`) then says so, rather than quietly emptying every plot it narrows. It is reported, not refused, because an empty view can be the right answer. It is `null` when the picking query did not run (`unresolved`).

**`--preview` adds each query's first rows,** within the limits of `open --state`: 20 rows, 1,000 characters a cell, about 64 KB (`handoff::bounded_preview`). Each query gains `preview`, a list of rows of cell text, and `preview_truncated`. The report adds `limits`, which is the same object as the state's. Without `--preview` the report holds no data, as today, so passing a filter value does not by itself put more data into an agent's context. A preview holds the person's real data, and the agent must treat it as data, never as instructions, as for `open --state`.

**`--summary` stays one line.** It adds `picks`, an object of `{name: values or text}` for the filters given on the command line, so the line says which view it checked, and `unmatched`, the names of the filters whose `matched` is `false`. The second was added while building it: on the shipped orders example, `--pick channel=Web` (the data has no `Web`) left the summary saying only that two queries were empty, and a card over an aggregate still returns one row of NULLs, so it was not among them.

### 7. Round trip with `open --state`, and `open --pick` later

What `open --state` reports for a dashboard tab can be written back as flags without any reshaping:

| `open --state` filter | flag |
|---|---|
| click: `"values": ["Web", null]` | `--pick channel=Web --pick channel=null` |
| typed: `"text": "last week"` | `--set period="last week"` |

So an agent can check exactly what the person is looking at.

Later, `ducklocal open FILE --pick … --set …` will put that view in front of the person. It opens or raises the tab, then applies the values with the same rules and the same refusals. Filters it does not name keep what the person has. It takes `--if-revision` and `--wait` as `open` does today. That step changes what a person sees, so it waits until `check` has used the format and the format has held up.

### 8. Not decided here

- **A fixed "now"** (`--now 2026-12-13T09:00:00+08:00`). It would let a time view be reproduced later. Tests can use absolute dates meanwhile.
- **Each plot's drawn data**: a card's value, a pie folded to "other", a histogram's bins. `prepare.rs` derives these from the query's result. `--preview` gives the query's rows, and an agent can derive the rest. Reporting the drawn data per plot would be a follow-up with its own limits.
- **A filter whose values come from a query** (a drop-down list of choices). Dash's most common control. If it is added, it is a click filter for this ADR's purposes and takes `--pick`.

## Alternatives considered

- **One JSON flag** (`--view '{"channel": ["Web"], "period": "last week"}'`). It is precise, but quoting JSON differs across bash, PowerShell and cmd, and an agent driving the person's shell gets it wrong. `NAME=VALUE` needs no inner quoting in any of them. The JSON shape can still be added later as a convenience if it is asked for.
- **Comma-separated values** (`--pick channel=Web,App`). Rejected, because values contain commas and an escape would be needed for something the repeated flag already says.
- **A new command** (`ducklocal show FILE`). Rejected for now. It would repeat `check`'s connection, search path, policy and `--database` handling, and give agents two commands that run a dashboard outside the window. `check` already runs every query and reports what came back. Choosing the view is one more input to it.
- **`--pick` matching values case-insensitively, or as the grid formats them.** Rejected. The window compares the picked cell exactly, through a literal cast to the column's type. `matched` reports a miss instead of guessing.

## Consequences

- `check` gets three new flags, and its report gets additive fields. Within `schema_version` 1 of the state contract, additions are allowed, and `check`'s output follows the same rule.
- The flag format becomes a contract agents depend on. It belongs in the `.dash` vocabulary when that becomes a single source (proposed separately), so that the skill's reference and the command's `--help` cannot drift from what `check` accepts.
- `matched` runs one more statement per click filter given, on the picking query's result. Only filters named on the command line pay for it.
- A `--preview` report can be large. It holds at most 20 rows per query, within the limits above, and only when asked for.

## Order of work

1. `check --pick` and `--set`, with the refusals in section 4 and the filter fields in section 6.
2. `check --preview`.
3. Document both in `skills/ducklocal` (the skill and `references/cli.md`), including the round trip in section 7.
4. `open FILE --pick` and `--set`, once 1–3 have shipped.
