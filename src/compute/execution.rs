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
    /// A provider that answers from memory, for tests: what stands in for a
    /// remote target until one ships (`compute::provider::mock`).
    #[cfg(test)]
    Mock,
}

/// How a query was run, as the run record, `open --state` and the CLI's JSON
/// report it: `{"target": "local", "engine": "duckdb", "version": "v2.0.1"}`.
/// A run a provider made adds what the provider said of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Execution {
    pub target: Target,
    pub engine: &'static str,
    pub version: &'static str,
    /// The provider's name for this run, to find it there again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// What the run used, in the provider's own figures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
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
                execution_id: None,
                usage: None,
            },
            #[cfg(test)]
            Target::Mock => Execution {
                target: Target::Mock,
                engine: "mock",
                version: "v0",
                execution_id: None,
                usage: None,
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
        // Nothing a provider would add: the record is what it was.
        assert_eq!(described.as_object().unwrap().len(), 3, "{described}");
    }
}
