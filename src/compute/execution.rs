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

use std::borrow::Cow;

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
    /// Amazon Athena's DuckDB engine (`compute::athena`). Experimental.
    #[cfg(feature = "athena")]
    Athena,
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
    pub version: Cow<'static, str>,
    /// What a provider adds, beside the three above. Boxed: every result
    /// carries an `Execution`, and a local one has none of this.
    #[serde(flatten)]
    pub provided: Option<Box<Provided>>,
}

/// What a provider says of a run it made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Provided {
    /// Where it ran, when that is somewhere with a name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workgroup: Option<String>,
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
                version: Cow::Borrowed(crate::storage::duckdb_file::library_version()),
                provided: None,
            },
            // Which workgroup, and the engine it runs, are the provider's
            // to say: `execution_at`.
            #[cfg(feature = "athena")]
            Target::Athena => Execution {
                target: Target::Athena,
                engine: "athena",
                version: Cow::Borrowed(""),
                provided: None,
            },
            #[cfg(test)]
            Target::Mock => Execution {
                target: Target::Mock,
                engine: "mock",
                version: Cow::Borrowed("v0"),
                provided: None,
            },
        }
    }
}

#[cfg(feature = "athena")]
impl Target {
    /// How a query run on `workgroup`, whose engine is `version`, is reported.
    pub(crate) fn execution_at(
        self,
        workgroup: &crate::compute::athena::Workgroup,
        version: &str,
    ) -> Execution {
        Execution {
            version: Cow::Owned(version.to_string()),
            provided: Some(Box::new(Provided {
                region: Some(workgroup.region.clone()),
                workgroup: Some(workgroup.name.clone()),
                ..Provided::default()
            })),
            ..self.execution()
        }
    }
}

/// A target as a run names it: `local`, or `athena://REGION/WORKGROUP`.
/// What [`crate::compute::engine::Engine::open_on`] opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Place {
    #[default]
    Local,
    #[cfg(feature = "athena")]
    Athena(crate::compute::athena::Workgroup),
    #[cfg(test)]
    Mock,
}

impl Place {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        if text == "local" {
            return Ok(Place::Local);
        }
        #[cfg(test)]
        if text == "mock://" {
            return Ok(Place::Mock);
        }
        if let Some(_rest) = text.strip_prefix("athena://") {
            #[cfg(feature = "athena")]
            return crate::compute::athena::Workgroup::parse(_rest).map(Place::Athena);
            #[cfg(not(feature = "athena"))]
            return Err(
                "This build of DuckLocal has no Athena target; it is experimental and built \
                 with `--features athena`"
                    .to_string(),
            );
        }
        Err(format!(
            "Unknown target {text:?}: use local or athena://REGION/WORKGROUP"
        ))
    }

    /// Whether a query run here leaves this machine.
    pub(crate) fn is_local(&self) -> bool {
        matches!(self, Place::Local)
    }

    /// The target a run here is reported as.
    pub(crate) fn target(&self) -> Target {
        match self {
            Place::Local => Target::Local,
            #[cfg(feature = "athena")]
            Place::Athena(_) => Target::Athena,
            #[cfg(test)]
            Place::Mock => Target::Mock,
        }
    }

    /// The name [`Self::parse`] reads back: `local`, `athena://REGION/WORKGROUP`.
    pub(crate) fn address(&self) -> String {
        match self {
            Place::Local => "local".to_string(),
            #[cfg(feature = "athena")]
            Place::Athena(workgroup) => {
                format!("athena://{}/{}", workgroup.region, workgroup.name)
            }
            #[cfg(test)]
            Place::Mock => "mock://".to_string(),
        }
    }

    /// Whether this build can run anything anywhere but here: the window
    /// offers a choice of target only then.
    pub(crate) const fn remote_offered() -> bool {
        cfg!(any(test, feature = "athena"))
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

    #[test]
    fn a_place_is_local_or_names_where() {
        assert_eq!(Place::parse("local"), Ok(Place::Local));
        assert!(Place::parse("local").unwrap().is_local());
        assert!(Place::parse("redshift://x")
            .unwrap_err()
            .starts_with("Unknown target"));
        #[cfg(feature = "athena")]
        {
            let place = Place::parse("athena://us-east-1/lake").unwrap();
            assert!(!place.is_local());
            assert_eq!(place.address(), "athena://us-east-1/lake");
        }
        for text in ["local", "mock://"] {
            assert_eq!(Place::parse(text).unwrap().address(), text);
        }
        #[cfg(not(feature = "athena"))]
        assert!(Place::parse("athena://us-east-1/lake")
            .unwrap_err()
            .contains("--features athena"));
    }
}
