# ADR 0001: Separate workspace resources from execution targets

- Status: Proposed
- Date: 2026-12-10

## Context

### Where DuckLocal stands

Every query DuckLocal runs goes to one embedded DuckDB connection (`src/compute/db.rs`). What a query reads is set up around that connection:

- **Local files** are attached as views and stay where they are (`src/storage/sources.rs`).
- **S3 objects** are read by DuckDB's `httpfs` on this machine. The sidebar lists buckets with its own SigV4 client (`src/storage/s3.rs`), and S3 credentials last only for the session.
- **Attached databases** (`ATTACH` of a DuckDB or SQLite file, Postgres, MySQL, MotherDuck, Quack) appear as catalogs of that same connection. When an attached server does part of the work, the extension decides that, and DuckLocal cannot see it.

DuckLocal already reports where data is, but not where a query runs:

- `connections::reach` reads a statement's SQL and calls it `local`, `remote` or `unknown`.
- `ducklocal open --state` reports each attached database as `local` or `remote`.
- A notebook's run record (`src/workspace/notebook/run.rs`) keeps each source with its fingerprint, or `"remote": true` when it cannot be checked from here.

None of these says where the query was computed. Today that is always this machine, except when an attached server does part of the work.

The analysis itself is already a set of files:

- notebooks (`.sql`)
- dashboards (`.dash`)
- the Ossie semantic model (`model.ossie.yaml`, `src/context/semantic`), compiled to DuckDB SQL
- a project manifest (`ducklocal-project.json`, `src/workspace/project.rs`), which refers to data by relative path

A notebook's results can also be cached on this machine as Parquet (`src/workspace/notebook/cache.rs`).

### What changed

On 2026-12-01 AWS released Amazon Athena powered by DuckDB as a preview ([announcement](https://aws.amazon.com/about-aws/whats-new/2026/12/amazon-athena-now-powered-by-duckdb/)).

- It runs DuckDB SQL on Athena and spreads large queries across workers ("DuckDB Scales", planned to be open-sourced in 2027).
- It is available in five regions: us-east-1, us-east-2, us-west-2, eu-west-1 and ap-northeast-1.
- It is billed by compute (DPU) rather than by bytes scanned.
- Each query is a single statement. Views, federated queries, UDFs, Hudi, Delta, ORC and Lake Formation-managed locations are not supported in the preview.
- AWS advises keeping production workloads on Athena engine v3 until general availability.

AWS also published:

- an open-source DuckDB extension that can `ATTACH` an Athena workgroup, so queries on its tables run on Athena and stream back as Arrow ([AWS docs](https://docs.aws.amazon.com/athena/latest/ug/connect-with-duckdb-extension.html));
- a result streaming API and an ADBC driver.

So the same S3 data can now be computed either on this machine or remotely, while the analysis stays the same. Where data is stored no longer implies where it is computed.

Details this ADR has not checked against AWS documentation are listed at the end. They come from a research report and must be confirmed before anything depends on them.

## Decision

1. **The workspace stays local, and it is the source of truth.** Notebooks, dashboards, the semantic model, the project, run records and results belong to this machine. Remote systems provide storage and compute, never the analysis.
2. **A query's data and its execution are separate things.** DuckLocal models three things on their own:
   - **where data is stored:** a local path, an object address, or a table in a managed catalog;
   - **how it is named:** a catalog binding such as Glue or Iceberg REST, or none;
   - **where the query runs:** the execution target.

   Athena is an execution target, never a kind of storage. Glue is a catalog, never storage either.
3. **Embedded DuckDB stays the default execution target.** Any other target is chosen explicitly for a run. DuckLocal never sends a query elsewhere on its own: no automatic placement and no "run where it is cheapest".
4. **The execution target is shown wherever a result is.** That means:
   - the results panel;
   - the notebook run record, which gets an `execution` field;
   - `open --state`;
   - the CLI's JSON output.

   A remote run also records its provider, region, workgroup and execution id, and the resources it used when the provider reports them.
5. **Remote providers return Arrow.** A remote result becomes the same result the window already shows. A remote result can be saved as a local DuckDB table or a Parquet file, with the run record's provenance attached: query hash, provider, execution id, time, rows. After that, work goes on locally and offline.
6. **Credentials are referenced, never stored.** DuckLocal may keep a profile name, a region and a workgroup. Keys come from the platform's credential chain (AWS profiles, SSO, environment, `credential_process`) each time they are needed. This continues the session-only rule DuckLocal already applies to S3 keys.
7. **Capabilities are discovered, not assumed.** Each provider says what it supports: dialect, multiple statements, cancellation, streaming, usage figures. A query a target cannot run is refused with a clear error. DuckLocal never rewrites SQL from one dialect to another.
8. **No query planner across engines.** DuckLocal does not split one query between engines, push work down itself, or estimate cost across engines. A DuckDB extension that does this internally (Athena, Redshift, MotherDuck `ATTACH`) stays usable. It is reported as a remote database, as `connections.rs` does today, and it is not the product's execution model.
9. **Remote execution counts as reaching the network.** It is listed in `docs/network-and-privacy.md`. `--restricted` refuses it unless it is allowed explicitly. The first remote run of a project asks before sending SQL anywhere.

## Module layout

The source is arranged in the four layers this ADR describes. Each layer uses only the layers below it and the shared modules at `src/*.rs` (i18n, SQL lexing, command-line arguments, text helpers, assets).

| Layer | Folder | Holds |
|---|---|---|
| Workspace | `src/workspace` | the window (`ui`), notebooks, dashboards (`spec`), the CLI, projects, the agent channel (`remote`, `handoff`), the models the window finds beside its dashboards (`semantic`) |
| Context | `src/context` | `semantic` (the Ossie model and its compiler) and `catalog`: how far what the connection reaches is, what a statement reads (`lineage`). Intent has no code yet; it lives in notebooks' Markdown and in the project manifest |
| Compute | `src/compute` | every DuckDB connection: the window's (`db`), a command's (`engine`), the parser's (`parse`); statements (`query`, `script`), the connection's own catalog (`catalog`), attached databases (`databases`), `--restricted` limits, extensions, profiles and overviews, where a query ran (`execution`), and what runs one elsewhere (`provider`) |
| Storage | `src/storage` | data files and their formats (`files`, `sources`), S3 objects, database file headers and the config a connection opens with (`duckdb_file`), the app's own store of history and open tabs (`history`), one for each named workspace (`workspaces`), and its app-wide settings (`settings`) |

`tests/layers.rs` enforces three rules, each with a list that can only shrink:

- **No layer uses one above it.** No crossing is left.
- **Only compute holds a DuckDB connection.** The window asks compute by name, and a command runs on a `compute::engine::Engine`, which never hands its connection out. One file outside compute names `duckdb::`: `storage/duckdb_file.rs`, for the config a connection opens with and the library's version; it opens no connection.
- **Only compute says where a query ran.** A result's `execution` comes from the target that ran it, never from the code showing it.

A target is reached in two places: `Engine::open_on` for a command, and `compute::db::target` for the window. Both match on `Target`, so a new variant does not compile until each says how to reach it, and what it reports comes from `Target::execution`.

Execution providers (phase B) belong in `src/compute`, and dataset bindings (phase D) belong in `src/context/catalog`.

## Phases

Each phase ships on its own and is useful without the ones after it.

- **A: Name the execution location.** Done.
  - `compute::execution` is the one place that says where a query ran: `{"target": "local", "engine": "duckdb", "version": …}`.
  - Whatever runs the query sets it (`ScriptOutcome`, `CliResult`, the CLI notebook run from its engine), and the results panel, the run record and `open --state` take it from there. A notebook cell's cached result has none, because the cache keeps rows only.
  - The record appears in run-record entries, in results in `open --state`, and in `ducklocal query`'s JSON.
  - Where `reach` is `remote`, the results panel says "Data: S3 · Compute: this machine". Its tooltip notes that an attached remote database may run part of the query itself.
  - No new dependencies. This only makes the existing model explicit.
- **B: Provider interface and an experimental Athena provider.** The interface is done. The Athena provider is written, its tests answer from a script, and it has run by hand against a real DuckDB workgroup on AWS (confirmed 2026-12-15).
  - A provider is a new `Target` variant. `Engine::open_on` and `compute::db::target` are where it is reached.
  - `compute::provider::ExecutionProvider` is the interface: how its runs are reported, capabilities, run, cancel. A run returns Arrow, with the provider's execution id and usage figures, which the result's `execution` carries.
  - An `Engine` holds either the embedded connection or a provider. On a provider it runs statements and nothing else: the catalog, profiles, `DESCRIBE` and file globs are refused by name, a script longer than the provider takes is refused before it is sent, and so is any `--restricted` run.
  - A provider's result is read through an in-memory DuckDB (duckdb-rs's `vtab-arrow`), so one encoder serves local and remote results. The whole result is held in memory; a row cap sent to the provider waits for one that streams.
  - A mock provider in tests (`Target::Mock`, compiled into tests only) covers the interface without an AWS account.
  - Athena (`compute::athena`) is behind the `athena` cargo feature. It is on by default, so release builds have it since 0.8.0, marked experimental while Athena DuckDB is in preview; `--no-default-features` leaves it out. A run is `StartQueryExecution`, `GetQueryExecution` until the query ends, and `GetQueryResultStream`, whose body is the Arrow IPC stream. Opening the target asks `GetWorkGroup` and refuses a workgroup whose effective engine version is not `DuckDB`, since the SQL is sent as written. Only Athena-managed results can be streamed; a workgroup with a result bucket of its own is refused once the query says so, after it ran.
  - A run chooses its target by name: `ducklocal query --target athena://REGION/WORKGROUP`, the form AWS's DuckDB extension attaches a workgroup by. `compute::execution::Place` is that name parsed, and `Engine::open_on` takes it. The explicit flag is the consent decision 9 asks for on the command line; there is no project setting yet.
  - The AWS client is the SigV4 signer `storage/s3.rs` already had, with `storage::aws` finding credentials for each request: the environment, the profile's static keys, then its `credential_process`. No AWS SDK. SSO sign-in and role assumption are left to a `credential_process`.
  - The window shows no choice of target until one is connected: in a build that has the `athena` feature, the Open menu's "Connect an Athena workgroup…" takes its address, and only then does a button beside a query tab's Run offer this machine or the workgroups connected, with a way to disconnect the one picked. The window's own connection stays on this machine (`compute::db::target`); a run on another target opens an `Engine` on it (`compute::script::run_on`), sends the script as one request and shows its result, with the engine, region, workgroup and execution id beside it. The first run on each target asks before any SQL leaves (decision 9); only the addresses and that consent are remembered. Explain and Profile ask the window's connection, so they are off while a remote target is picked, and Stop, which interrupts that connection, is not offered during a remote run. Notebooks and dashboards still run here.
  - Still to do: `--target` on `notebook run` and `check`, and a target for notebook cells and dashboards in the window; stopping the remote query when the command or the window's run is interrupted; and the capabilities nothing reads yet (dialect, streaming).
- **C: Save remote results locally.**
  - Save as a temporary table, a project-cache table or a Parquet file, reusing the Parquet writer in `notebook/cache.rs`.
  - Provenance goes in the run record.
- **D: Logical datasets with per-environment bindings.** The project manifest and the Ossie model name a dataset, for example `cloudtrail_events`. A binding per environment says where it is: a local glob, an `s3://` path or a Glue table. Notebooks and dashboards use the name.
- **E: A second provider unlike the first.**
  - Redshift tests a different dialect and different semantics.
  - MotherDuck tests a DuckDB-native remote model.
  - The point is to find out whether the interface was shaped by Athena alone.

The first acceptance test uses the CloudTrail example: one project, model, notebook and dashboard, switched between three setups without changing the analysis.

| Data stored as | Catalog | Run on |
|---|---|---|
| Local Parquet | none | embedded DuckDB |
| S3 Parquet | none | embedded DuckDB |
| S3 | Glue | Athena |

## Not doing

- A distributed SQL engine, a federated optimizer, or a planner that splits a query across engines.
- Our own IAM, STS or SSO, or storing AWS keys.
- Copying Glue metadata into a local catalog, or standing in for Lake Formation.
- One connection tab per cloud service.
- Promising that SQL behaves the same on every target.
- Sending a query to the cloud by default, or uploading local data so a remote engine can join it.
- Treating the number of connectors as a goal.

## Consequences

- The run record and the state report gain an `execution` field. Records written before it read as `local`, which is what they were.
- A remote result can depend on credentials, a region and a preview service that change. Its provenance therefore names the provider and execution id, so a later reader knows it cannot be checked offline. The run record already says this of remote sources: "unchecked".
- The Athena provider brings an AWS client. Choosing between the AWS SDK for Rust and extending the SigV4 client in `s3.rs` is part of phase B. The choice affects build time and binary size.

## Open questions

- Should a notebook remember a preferred execution target, in the project bindings rather than in the `.sql` file, or should the target always be chosen per run?
- How does a dashboard that has to run remotely fail when it is opened offline: with a cached result and a notice, or with an error?
- Arrow decoding: settled for the interface. `duckdb-rs` re-exports Arrow and its `vtab-arrow` feature reads a batch as a table, so no separate `arrow` dependency. Which Arrow types Athena returns that the table function cannot read (dictionaries, for one) is to be checked with the Athena provider.

## Checked against AWS documentation on 2026-12-14

Read from the Athena API reference and user guide. The provider has since run against a real DuckDB workgroup (confirmed 2026-12-15), so the calls a successful run makes are known to work. What such a run does not show, such as how invalid SQL is reported, still rests on the documentation:

- `GetQueryExecution` returns `Statistics.DpuCount` and `Statistics.DpuConsumedInMillis`, and `BytesScannedCutoffPerQuery` is accepted but not enforced on a DuckDB workgroup.
- `GetQueryResultStream` is `GET /query-executions/{id}/result-stream`, returns an Arrow IPC stream (`application/vnd.apache.arrow.stream`), takes byte ranges, and serves Athena-managed results only. The older `GetQueryResultsStream` is not supported on DuckDB workgroups.
- A DuckDB workgroup's `EngineVersion.SelectedEngineVersion` and `EffectiveEngineVersion` are `DuckDB`, and it needs no result location.
- `StartQueryExecution` succeeds even when the SQL is invalid; the query's status says whether it ran.

Not found in the pages read, taken from the Athena API as it has long been, and since accepted by the service in that run: the JSON operations' `X-Amz-Target: AmazonAthena.<Operation>` header and `application/x-amz-json-1.1` content type. Whether the Arrow stream is compressed is not stated. The one that run returned could be read; a compressed one would fail to read here, with an error that says so.

## Not yet checked against AWS documentation

These details come from a research report and secondary coverage. They must be confirmed before any code relies on them:

- the per-query DPU limits and the largest DPU size in each region;
- the ADBC driver's maturity;
- the DuckDB version the Redshift DuckDB extension requires;
- Lake Formation fine-grained access through the Glue Iceberg REST endpoint;
- AWS's announced but unreleased DuckDB work in EMR and Redshift.
