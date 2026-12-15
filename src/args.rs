//! The command line's arguments and errors, shared by every command
//! whatever layer it lives in: `ducklocal query` in the workspace, the
//! `--restricted` flags in compute, `ducklocal metrics` in context.
//!
//! Only walking arguments and wording what went wrong; what a command does
//! with them stays with the command.

use std::ffi::OsString;
use std::path::PathBuf;

/// Flags a command may give more than once. `--pick` and `--set` take one
/// filter value each; `spec::chosen` refuses what may not repeat.
const REPEATABLE: &[&str] = &[
    "--allow-read",
    "--cell",
    "--metric",
    "--by",
    "--where",
    "--order-by",
    "--pick",
    "--set",
];

#[derive(Debug)]
pub(crate) struct CliError {
    pub(crate) kind: &'static str,
    pub(crate) message: String,
    pub(crate) code: i32,
    /// What to do about it, when that is known: the next command to run or
    /// the flag to add. An agent reading the error acts on this line rather
    /// than guessing from DuckDB's message; `workspace::cli::dispatch` fills
    /// it in from `workspace::cli::hint_for` when the error site did not.
    pub(crate) hint: Option<String>,
}

impl CliError {
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn argument(message: impl Into<String>) -> Self {
        Self {
            kind: "argument",
            message: message.into(),
            code: 2,
            hint: None,
        }
    }

    pub(crate) fn failure(kind: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            kind,
            message: error.to_string(),
            code: 1,
            hint: None,
        }
    }

    /// A file named on the command line could not be read. The OS's own
    /// wording ("No such file or directory (os error 2)") names neither the
    /// file nor where it was looked for.
    pub(crate) fn unreadable(path: &std::path::Path, error: std::io::Error) -> Self {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Self::failure("io", format!("{}: {error}", path.display()));
        }
        let failure = Self::failure("io", format!("No file at {}", path.display()));
        match std::env::current_dir() {
            Ok(folder) if path.is_relative() => failure.with_hint(format!(
                "A relative path is read from the current folder, {}",
                folder.display()
            )),
            _ => failure,
        }
    }

    pub(crate) fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// The known flag an unknown one was most likely meant to be: one or two
/// edits away, or the same name with a different number of dashes.
fn closest_flag<'a>(text: &str, spec: &'a [FlagSpec]) -> Option<&'a str> {
    let bare = text.trim_start_matches('-');
    spec.iter()
        .map(|flag| {
            (
                flag.name,
                crate::text::edit_distance(bare, flag.name.trim_start_matches('-')),
            )
        })
        .filter(|(_, distance)| *distance <= 2)
        .min_by_key(|(_, distance)| *distance)
        .map(|(name, _)| name)
}

/// One flag a command accepts: its name and whether it takes a value.
pub(crate) struct FlagSpec {
    pub name: &'static str,
    pub takes_value: bool,
}

/// A walked argument: a recognized flag with its value, or a positional the
/// command interprets itself.
pub(crate) enum Arg {
    Flag(&'static str, Option<OsString>),
    Positional(OsString),
}

/// Walk `args` against `spec` with the checks every command shares —
/// unknown, duplicate, and missing-value errors worded for `command`.
///
/// A value is missing when the next argument is absent, empty, exactly one of
/// the known flags or `--help`, or — unless the flag is in `dash_value_ok`
/// (`--sql`, whose text may legitimately start with dashes) — starts with
/// `--`. Anything not starting with `--` is a positional for the command to
/// handle itself.
pub(crate) fn parse_args(
    command: &str,
    args: &[OsString],
    spec: &[FlagSpec],
    dash_value_ok: &[&str],
) -> Result<Vec<Arg>, CliError> {
    let mut parsed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg
            .to_str()
            .ok_or_else(|| CliError::argument("Option names must be UTF-8"))?;
        if !text.starts_with("--") {
            parsed.push(Arg::Positional(arg.clone()));
            continue;
        }
        let Some(flag) = spec.iter().find(|flag| flag.name == text) else {
            let error = CliError::argument(format!("Unknown {command} option: {text}"));
            return Err(match closest_flag(text, spec) {
                Some(name) => error.with_hint(format!("Did you mean {name}?")),
                None => error.with_hint(format!("See ducklocal {command} --help")),
            });
        };
        if !seen.insert(flag.name) && !REPEATABLE.contains(&flag.name) {
            return Err(CliError::argument(format!(
                "Duplicate option: {}",
                flag.name
            )));
        }
        if !flag.takes_value {
            parsed.push(Arg::Flag(flag.name, None));
            continue;
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .filter(|value| {
                let text = value.to_str();
                text != Some("--help") && !spec.iter().any(|flag| Some(flag.name) == text)
            })
            .filter(|value| {
                dash_value_ok.contains(&flag.name) || !value.to_string_lossy().starts_with("--")
            })
            .ok_or_else(|| CliError::argument(format!("Missing value for {}", flag.name)))?;
        parsed.push(Arg::Flag(flag.name, Some(value.clone())));
    }
    Ok(parsed)
}

/// The path half of `--database`: `:memory:` is the default, not a value.
pub(crate) fn database_path(value: &OsString) -> Result<PathBuf, CliError> {
    if value == ":memory:" {
        return Err(CliError::argument(
            "Omit --database for an in-memory database",
        ));
    }
    Ok(PathBuf::from(value))
}

/// How a result is written to stdout.
///
/// `Json` is the contract a caller parses; `Markdown` is the same result
/// rendered to be read — by a person, or by an agent writing it into a
/// document. `Html` is a page to open, send or publish. The values are the
/// same values; only the framing differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Json,
    Markdown,
    Html,
}

impl Format {
    pub(crate) fn parse(value: &OsString) -> Result<Self, CliError> {
        match value.to_string_lossy().to_ascii_lowercase().as_str() {
            "json" => Ok(Format::Json),
            "md" | "markdown" => Ok(Format::Markdown),
            "html" => Ok(Format::Html),
            _ => Err(CliError::argument(format!(
                "--format must be json, md or html; got {:?}",
                value.to_string_lossy()
            ))),
        }
    }
}

/// `--limit N`: a whole number of rows, 1 or more.
pub(crate) fn row_limit(value: &OsString) -> Result<usize, CliError> {
    let text = value.to_str().unwrap_or("");
    text.parse()
        .ok()
        .filter(|n| *n > 0)
        .filter(|_| text.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            CliError::argument(format!(
                "--limit must be a whole number of rows, 1 or more; got {text:?}"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &[FlagSpec] = &[
        FlagSpec {
            name: "--sql",
            takes_value: true,
        },
        FlagSpec {
            name: "--limit",
            takes_value: true,
        },
        FlagSpec {
            name: "--database",
            takes_value: true,
        },
        FlagSpec {
            name: "--cell",
            takes_value: true,
        },
    ];

    #[test]
    fn a_misspelled_flag_is_matched_to_the_one_meant() {
        assert_eq!(closest_flag("--limt", SPEC), Some("--limit"));
        assert_eq!(closest_flag("-sql", SPEC), Some("--sql"));
        assert_eq!(closest_flag("--databse", SPEC), Some("--database"));
        assert_eq!(closest_flag("--lmiit", SPEC), Some("--limit"));
        assert_eq!(closest_flag("--everything", SPEC), None);
    }

    #[test]
    fn repeatable_cell_flag_may_be_given_multiple_times() {
        let args: Vec<OsString> = ["--cell", "1", "--cell", "2"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let parsed = parse_args("notebook run", &args, SPEC, &[]).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(matches!(&parsed[0], Arg::Flag("--cell", Some(v)) if v == "1"));
        assert!(matches!(&parsed[1], Arg::Flag("--cell", Some(v)) if v == "2"));

        let dup: Vec<OsString> = ["--limit", "1", "--limit", "2"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert!(parse_args("notebook run", &dup, SPEC, &[]).is_err());
    }
}
