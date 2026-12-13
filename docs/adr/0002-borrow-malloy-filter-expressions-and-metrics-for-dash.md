# ADR 0002: Borrow Malloy's filter expressions and named metrics for `.dash`

- Status: Proposed
- Date: 2026-12-10

## Context

### What `.dash` is, and what it refuses to be

A `.dash` file declares a dashboard: `source`, `view`, `query`, `plot` and `filter` blocks, and one `dashboard` block (`src/workspace/spec/model.rs`). Its grammar is a small subset of HCL. `syntax.rs` says why: "no functions, no conditionals, no interpolation. What is not here cannot be misused." The SQL inside it is DuckDB's, checked by DuckDB's parser.

So a feature borrowed from another language has to arrive as a declarative block or attribute that DuckLocal compiles into a predicate or into SQL. It cannot bring that language's expressive power into the file.

### What a notebook allows

A notebook is a `.sql` file in Jupytext's percent format (`src/workspace/notebook/mod.rs`). Three facts bound what it can take:

1. **It stays a script.** `duckdb < notebook.sql` runs it. A SQL cell holds only DuckDB SQL. A `$name` in one would be read by DuckDB as a prepared-statement parameter and fail.
2. **A plot cell is a one-plot `.dash` spec.** `notebook/plot.rs` wraps the cell's attributes in a plot block and hands it to `spec::model`. Any attribute a `.dash` plot gains, a plot cell gains too.
3. **A dash cell is an embedded `.dash` file.** It holds any blocks.

### What Malloy offers

Malloy (https://github.com/malloydata/malloy) is a semantic modelling and query language that compiles to SQL. Two of its ideas fit `.dash`:

- **Filter expressions.** The `f'...'` filter language is a small, closed grammar for string, number and time conditions: `last 30 days`, `2026-Q3`, `happy%`, `-mistake`, `> 10 and != 15`. It is what a person types into a filter box, not a programming language.
- **A measure defined once and asked for by name.** DuckLocal already has this half: the Ossie model and its compiler (`src/context/semantic`, `ducklocal metrics`), which refuse a request they cannot answer exactly. A `.dash` query cannot use them yet; it can only hold SQL.

Malloy's query language (`run: x -> { group_by: ... }`, `nest`, refinement) is not borrowed. `.dash` is SQL-first on purpose: DuckDB's parser is the authority and agents write SQL best. Neither are Malloy's render tags (`# bar_chart` on a view): `.dash` keeps queries and plots apart, so one query can feed several plots.

Pine Script and Navi (inputs, reference lines, multi-timeframe grain) were considered and deferred. They are not part of this decision.

## Decision

### 1. Where a new feature lands in a notebook

A feature that is a plot attribute lands in plot cells. A feature that is a block lands in dash cells. No feature lands in SQL cells.

### 2. Dash cells read what the notebook's SQL cells made

`ducklocal notebook run` checks dash cells after the SQL cells, on the notebook's connection (`spec::check_source_on` with `On::Shared`). The window already did this: it re-runs its dashboards after Run all, on its shared connection. Before this, the command line checked a dash cell on a connection of its own, so a dashboard over a table a SQL cell made could not be verified from the command line, and so not by an agent.

### 3. Filters a person types: `type` and `default`

A `filter` block takes either `plot` (a click picks the value, as today) or `type` (the person types it into a box above the plots):

```hcl
filter "period" {
  type    = "time"          // "time", "string" or "number"
  column  = order_date
  default = "last 30 days"
}

query "daily" {
  sql = "SELECT date, sum(orders) AS orders FROM orders WHERE $period GROUP BY 1"
}
```

- A query reads it as `$period`, a predicate, exactly as it reads a click filter. While nothing is typed and there is no `default`, it is `TRUE`.
- `column` is required. `multiple` belongs to click filters only.
- `default` is parsed when the file is checked, so a mistyped default is a diagnostic with a line, not a broken dashboard.
- `ducklocal check` runs each query with every default in force, which is what opening the dashboard shows.
- A typed filter narrows every query that reads it. There is no picking plot to leave out.
- The text is parsed by DuckLocal into a predicate. Values reach the SQL only as literals DuckLocal writes, with quotes doubled. The column is a quoted identifier. Nothing typed can end a literal early, so a read-only query stays read-only.

#### The expression grammar: a subset of Malloy's, in Malloy's spelling

**String.** Clauses separated by `,`. Positive clauses are OR'd and negated ones AND'd, as in Malloy: `joy%, -%sadness%` means "starts with joy and does not contain sadness".

- `value`: equal to it.
- `%` and `_`: wildcards (`LIKE`).
- `-` before a clause: not.
- `null`, `-null`: is or is not NULL. `empty`, `-empty`: is or is not NULL or `''`.
- `\` escapes the next character: `\,`, `\%`, `\-`, `\null`.

**Number.** Clauses separated by `,`, OR'd. A clause is one or more comparisons joined by `and`:

- `42`, `= 42`, `!= 42`, `> 10`, `>= 10`, `< 10`, `<= 10`
- `>= 1 and < 5`
- `null`, `-null`

Malloy's bracketed ranges are left out. Its newer page says `(1 to 5)` includes both ends and `[1 to 5]` excludes both, which reads the opposite way to mathematical notation, and its older page says `10 to 20` is half-open. Comparisons joined by `and` say the same without the doubt.

**Time.** One expression is a span of time, `[start, end)`:

| Expression | Span |
|---|---|
| `today`, `yesterday`, `tomorrow` | that day |
| `this UNIT`, `last UNIT`, `next UNIT` | the unit containing now, the one before, the one after |
| `last N UNITS` | the N whole units before the current one, not including it |
| `next N UNITS` | the N whole units after the current one, not including it |
| `N UNITS` | the N units ending with the current one, including it |
| `N UNITS ago` | the one unit N before the current one |
| `2026`, `2026-Q3`, `2026-09`, `2026-09-01` | that year, quarter, month or day |
| `A to B` | from the start of A up to, but not including, the start of B |
| `before A`, `starting A` | before the start of A; at or after the start of A |
| `after A`, `through A` | at or after the end of A; before the end of A |
| `null`, `-null` | NULL, not NULL |

UNIT is `day`, `week`, `month`, `quarter` or `year`, singular or plural.

Two deliberate differences from Malloy:

- **A week starts on Monday,** as DuckDB's `date_trunc('week', …)` and ISO 8601 have it. Malloy's weeks start on Sunday.
- **"Now" is read in the dashboard's `timezone`.** With none set, it is read in the zone of the computer showing the dashboard: "today" is the reader's today.

A span becomes `col >= 'START' AND col < 'END'`. Each bound is an untyped string literal with the zone's offset, such as `'2026-09-01 00:00:00+08:00'`, and DuckDB casts it to the column's type. That gives the right meaning for each type, which has been checked on the bundled DuckDB:

- `TIMESTAMPTZ` is an instant: the offset is honoured.
- `TIMESTAMP` and `DATE` name no zone: they compare as wall-clock values, the offset dropped.

This matches `zone.rs`, where only `TIMESTAMPTZ` moves with the zone. The bounds are constants, so a Parquet scan can still skip row groups by them. A time filter on a `VARCHAR` column compares text and is not supported.

### 4. Queries by metric name

A `query` block takes either `sql` or a metric request, compiled by the Ossie compiler:

```hcl
dashboard "Orders" {
  model = "model.ossie.yaml"     // relative to the .dash file; this is the default
}

query "revenue_by_channel" {
  metrics  = [revenue]
  by       = ["orders.channel"]
  where    = "$period"
  order_by = ["revenue:desc"]
  limit    = 10
}
```

- The attributes mirror `ducklocal metrics compile`'s flags: `metrics`, `by` (with `:GRAIN`), `where`, `order_by`, `limit`.
- Without a `model`, the model is the `model.ossie.yaml` in the file's folder or one above it, stopping at a project's root, as the sidebar finds one.
- Compiling needs no data, so `ducklocal check` reports a request the model refuses (`metric_fanout`, `metric_unknown_name`, ...) as a diagnostic on the query, with the refusal's kind.
- `$name` in `where` is replaced by its predicate before compiling, so the compiler reads it as any condition. The model names every field by its dataset, so a filter a metric query reads names its column the same way: `column = orders.channel`. A click still picks the bare `channel` from its plot's row.
- The compiled SQL then runs as any query's SQL does, filters included.
- The SQL that runs opens with a comment naming the request and the model, with its sha256 (the comment the sidebar's Metrics tab already writes).
- In a notebook, a metric query lives in a dash cell. A plot's SQL is brought into the notebook as a SQL cell by the plot's own action, as for any plot, and keeps that comment. The cell stays plain SQL that `duckdb` runs.
- Not done: the run record does not yet compare that sha256 with the model's, to say the cell has changed when the model has.

## Consequences

- The `filter` block gains two attributes and the `query` block gains a second form. Every existing file keeps its meaning.
- The filter grammar is a new piece of DuckLocal to maintain. It is small, closed and tested on its own (`spec/expression.rs`).
- A time expression's meaning depends on the clock, so a reload after midnight runs different SQL for "today". The predicate is made when a query runs, not when the text was typed, so that is what happens.
- Some Malloy filters will not parse here: `for` durations, weekday names, `now`, bracketed ranges, and `;`, `|` and parentheses in strings. The parse error names the expression and what it accepts.

## Order of work

1. Dash cells on the notebook's connection (section 2). Done.
2. Typed filters and the expression grammar (section 3). Done.
3. Metric queries, and bringing them into SQL cells (section 4). Done, except the run record's check of the model's sha256.
