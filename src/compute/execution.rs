//! Where a query runs. Today every query DuckLocal runs goes to the embedded
//! DuckDB on this machine; remote targets join as variants of [`Target`]
//! (`docs/adr/0001-separate-workspace-resources-from-execution-targets.md`).
//!
//! A target is chosen in two places and nowhere else: a command's
//! [`crate::compute::engine::Engine::open_on`], and the window's connection
//! ([`crate::compute::db::target`]). Each matches on [`Target`], so a new
//! variant does not compile until both say how to reach it. What a result
//! reports ([`Execution`]) comes from the target that ran it, through
//! [`Target::execution`]; nothing outside compute says it (`tests/layers.rs`).
//!
//! Where the data is stored is the catalog's to say
//! (`context::catalog::connections::reach`). The two are reported side by
//! side, because remote data computed here and local data computed remotely
//! are different things to a person deciding what leaves the machine.

use serde::Serialize;
use serde_json::Value;

/// Where a query is computed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Target {
    /// The embedded DuckDB in this process. An attached remote database may
    /// still run part of a query itself; that is the extension's choice and
    /// shows as a remote source, not as a remote target.
    #[default]
    Local,
}

/// How a query was run, as the run record, `open --state` and the CLI's JSON
/// report it: `{"target": "local", "engine": "duckdb", "version": "v2.0.1"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Execution {
    pub target: Target,
    pub engine: &'static str,
    pub version: &'static str,
}

impl Target {
    /// How a query run on this target is reported.
    pub(crate) fn execution(self) -> Execution {
        match self {
            // The embedded DuckDB, at the version linked into this build.
            Target::Local => Execution {
                target: Target::Local,
                engine: "duckdb",
                version: crate::storage::duckdb_file::library_version(),
            },
        }
    }
}

impl Execution {
    /// The embedded DuckDB's: [`Target::Local`]'s.
    pub(crate) fn local() -> Self {
        Target::Local.execution()
    }

    pub(crate) fn describe(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_run_says_so_with_its_engine_version() {
        let described = Execution::local().describe();
        assert_eq!(described["target"], "local");
        assert_eq!(described["engine"], "duckdb");
        assert!(
            described["version"].as_str().unwrap().starts_with('v'),
            "{described}"
        );
    }
}
