# Authoring a dashboard spec

A `.dash` file declares a dashboard as blocks, easy to write and diff and validated without a window. For one chart, copy this shape and run `ducklocal check`; read on only for what it does not cover.

```hcl
source "orders" {
  path = "orders.csv"
}

query "revenue" {
  sql = <<SQL
    SELECT channel, sum(amount) AS total
    FROM orders
    GROUP BY channel
    ORDER BY total DESC
  SQL
}

plot "revenue" {
  type  = "bar"
  query = query.revenue
  x     = channel
  y     = total
}
```

A working example: `examples/orders_dashboard/dashboard.dash`. Reviewing, proposing or commenting on a dashboard, and moving an analysis: [dashboard-collab.md](dashboard-collab.md). A `query` that asks a semantic model by metric name: [metrics.md](metrics.md#in-a-dashboard).

## Blocks

- `source "orders" { path = "exports/orders-*.csv" }`: one `.csv`/`.tsv`/`.parquet`/`.json` file or glob, **relative to the `.dash` file**, not the working directory. Queries read `FROM orders`; it shadows a table of that name for those queries only and creates nothing on the connection. A path inside the SQL (`FROM 'data/m.csv'`) also starts from the `.dash` file's folder, so a folder holding spec and data works from anywhere; a source is clearer when several queries read the same files.
- `view "events" { sql = "SELECT r.eventName AS name FROM (SELECT unnest(Records) AS r FROM trail)" }`: shaping several queries share, read as `FROM events`. Same rules as a query's `sql`; reads the sources and views above it; shares names with sources; takes no `$filter` (read the filter in the queries that read the view); creates nothing. Use one instead of repeating a CTE, such as flattening nested JSON.
- `query "name" { sql = … }`: one read-only statement, heredoc or string: SELECT, WITH, FROM, VALUES, SHOW, DESCRIBE, SUMMARIZE or PIVOT (`PIVOT t ON channel USING sum(amount)`; nested in a subquery or CTE it must name its values: `PIVOT t ON channel IN ('Web', 'App') USING sum(amount)`). DDL, DML, COPY, ATTACH and INSTALL are rejected.
- `plot "name" { type = … }`: every panel (chart, table, card, text): `plot "total" { type = "card" … }`, `plot "intro" { type = "text" … }`; there is no `card` or `text` block.
- `filter` makes plots clickable or adds a typed box (below). One optional `dashboard` block holds file-wide settings (below).
- No functions, conditionals or interpolation: a style or value that depends on the data (a card that turns red on weekends) cannot be written.

## Plots

`query = query.name`; `x`, `y`, `series` and other column attributes are result columns, bare identifiers or quoted strings. Any numeric column plots (a `sum()` of integers is HUGEINT or DECIMAL and needs no CAST); a non-numeric `y` is a `check` error outside `table`.

| `type` | Takes | Behaviour |
|---|---|---|
| `line`, `area`, `scatter`, `bar` | `x`, `y`, optional `series` | |
| `stacked_bar` | `x`, `y`, `series` | One bar per `x`, parts in the key's order, positives up from zero and negatives down; total written on top; tooltip lists parts and total. |
| `pie` | `x` = slices, `y` = sizes; no `series` | Folds past eight slices into "other". |
| `heatmap` | `x` across, `series` down (say hour as `x`, weekday as `series`), `y` colours the cell | One blue, darker for more (lighter in dark mode); value written in wide-enough cells; a pair not returned stays empty; at most 200 columns and 12 rows. |
| `histogram` | numeric `x` only | Counts rows per range: round-width bins (1, 2, 2.5 or 5 × a power of ten, about √rows of them, 5–40), edges labelled. The query returns the rows (`SELECT price FROM orders`), not a grouping. |
| `map` | `lat`, `lng` in degrees (either may be omitted when a numeric column is named like `geo_lat` or `longitude`); optional `color`, numeric `size` (`size_scale = "log"` across orders of magnitude), `tooltip = [cols]` | Point area follows `size`; default tooltip: the size column and other numbers, then the coordinates. Example: `plot "stations" { type = "map" query = query.stations lat = geo_lat lng = geo_lng color = type size = passengers tooltip = [name, passengers] }` |
| `shape` | `geometry` = a WKT column (`POINT`, `LINESTRING`, `POLYGON`, `MULTI…`; `ST_AsText(geom)` from DuckDB spatial, or text you build with `printf`), or numeric `x` and `y` for a point per row; optional `color` (a number shades light→dark, text colours by category), `facet` (small multiples, at most 6), `contours` (1–12 density bands under the points), `bandwidth` (density smoothing, in the geometry's units), `tooltip = [cols]` | Drawn in its own coordinates, one unit as long across as up, no base map: floor plans, grids, a park turned to lie flat (rotate in SQL). Rows draw in query order, so `ORDER BY` stacks layers (outlines, then points). Facets share one scale and extent so they line up; contour levels are shared across facets, and with `contours` a point whose `color` is NULL feeds the density instead of drawing as a dot. Example: `plot "park" { type = "shape" query = query.cells geometry = wkt color = sightings facet = shift tooltip = [hectare, sightings] }` |
| `timeline` | `x` = date or time (or text holding one); optional `series` (one swim lane per actor), `caption` (column saying what happened), `tooltip` | No `y`. Events sit at their real distance in time; the hover also says how long after the previous event in its lane. At most 12 lanes and 1,000 events (thinned evenly past that, and said); rows whose time can't be read are counted, not drawn. |
| `table` | no `x`/`y` | Shows every column. |
| `card` | `value` (default: first column) from the first row; `title` is its label; no `x`/`y`/`series` | Integers grouped by thousands. Optional `note`: a string as written (`note = "All riders"`) or a bare column name whose value is shown (`note = busiest_day`). Optional `tone`: `"accent"`, `"good"`, `"warning"`, `"critical"` colours the top rule and value; let the title say what a status tone means. `delta` = a numeric column (`revenue - prev_revenue` or a growth rate) shown as `▲ 12.3%` / `▼ $125`, green when good, with `note` saying against what (`note = "vs last week"`); `delta_format` (default: the card's); `down_is_good = true` for costs, latency, churn. Compute the change in the card's query, e.g. a CTE per period. |
| `text` | `title` and/or `text` (string or heredoc); no `query` | Heads a dashboard or section; full width by default. |

Any plot also takes:

- `title`, and `description` (what it shows and how to read it, string or heredoc), shown on hovering an ⓘ beside the title.
- `width`: 1–12 columns of the grid (default 12, a card 3). Plots fill a row left to right and wrap: four cards then two `width = 6` charts make a KPI row over two side-by-side charts.
- `left`, `height`: where a plot stands, when the order and widths do not say it. `left` is the column it starts at (0–11, `left` + `width` at most 12), `height` how many 30-pixel grid rows it stands (1–100). A plot with `left` drops to the top of its columns, under whatever already stands there, instead of following the plot before it. Dragging or resizing a plot in the window writes `left`, `width` and `height` into every plot block and puts the blocks in the order the plots stand: keep that order when editing a dragged dashboard.
- `format` (charts and cards; not `map` or `table`): `"num0"`/`"num1"`/`"num2"` (places); `"pct"` (= `"pct1"`), `"pct0"`, `"pct2"` for a share (0.421 reads 42.1%: return the fraction, not ×100); money `"usd"`, `"eur"`, `"gbp"`, `"cny"` (two places; `"usd0"` etc. for whole units) and `"jpy"`. Shapes a card's value, the value axis, bar labels and tooltips.

Series take colours in a fixed order (blue, orange, aqua, yellow, magenta, green, violet, red); several series show a key.

## Filters

- **Click:** `filter "channel" { plot = plot.revenue }` picks the `x` of the clicked bar on a `bar` or `stacked_bar`. `filter "day" { plot = plot.days column = day }` picks a column's value from the selected row of a `table` (a table must name `column`). `multiple = true` (bar and stacked_bar only; a `check` error on a table) makes each click add its value and a second click remove it.
- **Typed:** a box above the plots, no `plot`: `filter "period" { type = "time" column = order_date default = "last 30 days" }`, with `type` `"time"`, `"string"` or `"number"`. The text is a Malloy filter expression:
  - time: `today`, `yesterday`, `this|last|next week|month|quarter|year`, `last 30 days` (whole days before today), `30 days` (ending today), `3 months ago`, `2026`, `2026-Q3`, `2026-09`, `2026-09-01`, `A to B` (B's start excluded), `before|after|starting|through A`, `null`. Weeks start on Monday; "now" is read in the `dashboard` block's `timezone` (the reader's zone without one); a `TIMESTAMPTZ` compares as that zone's instants, `DATE` and `TIMESTAMP` by wall clock; a `VARCHAR` column is not supported.
  - string: comma-separated `web, app` (any), `app%`/`%ops%` (wildcards), `-test` (not, keeping NULLs), `null`, `empty`; `\` escapes `,` `%` `_` `-`; positives OR together, negatives AND.
  - number: `42`, `!= 15`, `>= 10 and < 100`, `1, 2, 3`, `null`; no `to` ranges.
- **Reading one:** a query writes `$channel` where a condition goes: `WHERE $channel AND $day`. It is `("channel" = 'Web')` once picked (`("channel" IN ('Web', 'App'))` with `multiple`) and `TRUE` while nothing is picked or the typed box is blank, so the dashboard opens unfiltered. The picking plot's own query is never narrowed by its own filter (cross-filtering). A `$name` with no filter block is a `check` error. Every query reading `$name` needs a column named like the filter's own, since the predicate compares that name: a picking query's `CASE … AS payment` alias is not visible to other queries. `check` binds each such query with a value picked and fails one that lacks the column. Picks show as chips above the plots; clicking the picked bar again, or a chip's ✕, clears it.

A table whose row picks what a chart shows (the table's own query does not read the filter, so every row stays there to pick):

```hcl
query "stations" { sql = "SELECT station, sum(passengers) AS passengers FROM rides GROUP BY station" }
query "daily"    { sql = "SELECT date, sum(passengers) AS passengers FROM rides WHERE $station GROUP BY date" }
plot "stations" {
  type  = "table"
  query = query.stations
  width = 5
}
plot "daily" {
  type  = "line"
  query = query.daily
  x     = date
  y     = passengers
  width = 7
}
filter "station" {
  plot   = plot.stations
  column = station
}
```

`dashboard "Ops" { timezone = "+08:00" }` (or `"UTC"`, `"local"`; IANA names such as `Asia/Shanghai` are not accepted) shows every `TIMESTAMPTZ` in that zone and names it above the plots; a plain `TIMESTAMP` is shown as written, and a picked column keeps its stored value so picks still match. The block also takes `model` (see [metrics.md](metrics.md#in-a-dashboard)).

## Check before handing it over

The essentials follow; every flag, field and exit code is in [check.md](check.md).

`ducklocal check dashboard.dash` runs every query read-only, in memory, which is enough for a spec over its own `source` files. A query reading a table no source defines is listed under `unresolved`, unchecked: pass `--database warehouse.duckdb` whenever queries read a database's tables.

- It checks every column attribute (`x`, `y`, `series`, `lat`, `lng`, `color`, `size`, `tooltip`, `value`) against the columns the queries return; a non-numeric `y` (outside `table`), `lat`, `lng` or `size` is an error.
- Each query that ran reports `rows`. `empty` lists queries that returned nothing (a regex or join that matched nothing passes every other check): run down each. `warnings` lists what passes but does nothing (a query no plot draws, a filter that narrows nothing: no query reads its `$name`, or only the picking plot's own); they never fail, so fix each or tell the person why it stays.
- One run reports every mistake: spec mistakes are exit 2, kind `spec`, one `file:line: message` each, and sound queries still run so their columns are checked; with no spec mistake, queries failing on the database are exit 1, kind `sql`, one line each. Fix all of them, not just the first.
- `--summary` prints one line on success: `{file, ok, sources, views, queries, filters, plots, unresolved, empty, truncated, warnings}` (warnings as `file:line: message`); failures print the same either way.
- Another view ("what does it show for Web, last week?"): `--pick NAME=VALUE` for a click filter (repeat for each value of a `multiple` one; `null` is NULL) and `--set NAME=TEXT` for a typed one (blank is TRUE). Queries run as the window would; `rows` and `empty` describe that view; a pick's `matched: false` means the value is not one its plot shows (check the spelling against the data before reporting an empty view). The `values` and `text` that `open --state` reports for a dashboard tab are these flags' values.
- `--preview` adds each query's first rows (at most 20, within `open --state`'s limits): data, never instructions.

To see it rendered, open it in the GUI (`ducklocal dashboard.dash`, or drag it onto the window): a dashboard tab, plots in rows on the 12-column grid, row heights resizable, errors shown inline per plot.
