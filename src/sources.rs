//! Resolve CLI, picker, and dropped paths into database targets and data files.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::db::{self, expand_tilde};
use crate::i18n::trf;

pub const MAX_FILES: usize = 256;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sources {
    pub database: Option<String>,
    pub files: Vec<String>,
    pub problems: Vec<String>,
    pub truncated: bool,
}

pub fn resolve(paths: &[String]) -> Sources {
    let mut sources = Sources::default();
    let mut seen = BTreeSet::new();
    for path in paths {
        resolve_one(path, &mut sources, &mut seen);
    }
    sources
}

pub fn resolve_dialog_path(raw: &str) -> Sources {
    let path = expand_tilde(raw);
    if !is_pattern(&path)
        && Path::new(&path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("duckdb"))
        && std::fs::metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Sources {
            database: Some(path),
            ..Sources::default()
        };
    }
    resolve(&[path])
}

fn resolve_one(raw: &str, sources: &mut Sources, seen: &mut BTreeSet<String>) {
    let path = expand_tilde(raw);
    let (files, empty_key) = if is_pattern(&path) {
        (glob(&path), "error.glob_no_match")
    } else {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                let mut found = Vec::new();
                collect_data_files(Path::new(&path), &mut found);
                (found, "error.no_data_files")
            }
            Ok(_) if db::is_data_file(&path) => return add_file(path, sources, seen),
            Ok(_) => {
                if let Some(first) = &sources.database {
                    if std::fs::canonicalize(first).ok() != std::fs::canonicalize(&path).ok() {
                        sources
                            .problems
                            .push(trf("error.multiple_databases", &[first, &path]));
                    }
                } else {
                    sources.database = Some(path);
                }
                return;
            }
            Err(_) => {
                sources.problems.push(trf("error.file_not_found", &[&path]));
                return;
            }
        }
    };
    if files.is_empty() {
        sources.problems.push(trf(empty_key, &[&path]));
    }
    for file in files {
        add_file(file, sources, seen);
    }
}

/// Natural reading order: digit runs by numeric value, letters case-insensitively, plain tiebreak.
fn natural_cmp(a: &Path, b: &Path) -> std::cmp::Ordering {
    fn take_digits<'a>(s: &mut &'a str) -> &'a str {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        let (head, rest) = s.split_at(n);
        *s = rest;
        head.trim_start_matches('0')
    }
    let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
    let (mut x, mut y) = (a.as_ref(), b.as_ref());
    while let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) {
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let (m, n) = (take_digits(&mut x), take_digits(&mut y));
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if order.is_ne() {
                return order;
            }
        } else {
            let order = c.to_lowercase().cmp(d.to_lowercase());
            if order.is_ne() {
                return order;
            }
            x = &x[c.len_utf8()..];
            y = &y[d.len_utf8()..];
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(&b))
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| !is_hidden(path))
        .collect();
    paths.sort_by(|a, b| natural_cmp(a, b));
    paths
}

/// Collect data files recursively, skipping hidden entries and symlinks (avoids cycles).
fn collect_data_files(dir: &Path, out: &mut Vec<String>) {
    for path in sorted_entries(dir) {
        let Ok(file_type) = std::fs::symlink_metadata(&path).map(|meta| meta.file_type()) else {
            continue;
        };
        if file_type.is_dir() {
            collect_data_files(&path, out);
        } else if file_type.is_file() && db::is_data_file(&path.to_string_lossy()) {
            out.push(path.to_string_lossy().to_string());
        }
    }
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

pub fn canonical_file_path(path: &str) -> std::io::Result<String> {
    std::fs::canonicalize(expand_tilde(path))
        .map(|path| strip_verbatim(&path.to_string_lossy()).to_string())
}

/// Drop Windows verbatim prefixes (`\\?\C:\…`, `\\?\UNC\host\…`) whose `?` looks like a glob.
fn strip_verbatim(path: &str) -> std::borrow::Cow<'_, str> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}").into();
    }
    match path.strip_prefix(r"\\?\") {
        Some(disk) if disk.as_bytes().get(1) == Some(&b':') => disk.into(),
        _ => path.into(),
    }
}

fn add_file(path: String, sources: &mut Sources, seen: &mut BTreeSet<String>) {
    let Ok(path) = canonical_file_path(&path) else {
        sources.problems.push(trf("error.file_not_found", &[&path]));
        return;
    };
    if !seen.insert(path.clone()) {
        return;
    }
    if sources.files.len() >= MAX_FILES {
        sources.truncated = true;
        return;
    }
    sources.files.push(path);
}

pub(crate) fn is_pattern(path: &str) -> bool {
    path.contains('*') || path.contains('?')
}

fn glob(pattern: &str) -> Vec<String> {
    let path = Path::new(pattern);
    let root: PathBuf = path
        .components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect();
    let mut dirs = vec![if root.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        root
    }];

    for component in path.components() {
        let part = match component {
            Component::Prefix(_) | Component::CurDir | Component::RootDir => continue,
            Component::ParentDir => "..".to_string(),
            Component::Normal(name) => name.to_string_lossy().to_string(),
        };
        let mut next = Vec::new();
        if is_pattern(&part) {
            for dir in &dirs {
                next.extend(sorted_entries(dir).into_iter().filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| match_pattern(&part, n))
                }));
            }
        } else {
            next.extend(dirs.iter().map(|dir| dir.join(&part)));
        }
        dirs = next;
    }

    dirs.into_iter()
        .filter(|path| path.is_file() && db::is_data_file(&path.to_string_lossy()))
        .map(|path| path.to_string_lossy().to_string())
        .collect()
}

fn match_pattern(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n, mut star, mut resume) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = n;
            p += 1;
        } else if let Some(star_ix) = star {
            p = star_ix + 1;
            resume += 1;
            n = resume;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ducklocal_sources_{name}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "a\n1\n").unwrap();
    }

    #[test]
    fn pattern_matching() {
        assert!(match_pattern("*.csv", "costs.csv"));
        assert!(match_pattern("costs.*", "costs.csv"));
        assert!(match_pattern("c?st?.csv", "costs.csv"));
        assert!(match_pattern("*", "anything"));
        assert!(match_pattern("logs-*", "logs-2026-09"));
        assert!(!match_pattern("*.csv", "costs.parquet"));
        assert!(!match_pattern("costs.csv", "costs.csv.gz"));
        assert!(!match_pattern("?.csv", "a1.csv"));
    }

    #[test]
    fn directory_expands_recursively_and_hidden_entries_are_skipped() {
        let dir = scratch("dir");
        touch(&dir.join("b.csv"));
        touch(&dir.join("a.parquet"));
        touch(&dir.join("d.xlsx"));
        touch(&dir.join("nested/deep/c.json"));
        touch(&dir.join(".hidden.csv"));
        touch(&dir.join("notes.md"));

        let sources = resolve(&[dir.to_string_lossy().to_string()]);
        let names: Vec<String> = sources
            .files
            .iter()
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();

        // Depth-first, and sorted at each level: the walk order is what the
        // relations are created in, so it has to be stable across runs.
        assert_eq!(names, ["a.parquet", "b.csv", "d.xlsx", "c.json"]);
        assert!(sources.problems.is_empty());
        assert_eq!(sources.database, None);
    }

    #[test]
    fn folders_list_in_reading_order() {
        let order = |names: &[&str]| {
            let mut paths: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
            paths.sort_by(|a, b| natural_cmp(a, b));
            paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            order(&[
                "day10.csv",
                "day2.csv",
                "Day1.csv",
                "day02.csv",
                "b.csv",
                "A.csv"
            ]),
            [
                "A.csv",
                "b.csv",
                "Day1.csv",
                "day02.csv",
                "day2.csv",
                "day10.csv"
            ]
        );
    }

    #[test]
    fn directory_without_data_files_is_reported() {
        let dir = scratch("no_data");
        touch(&dir.join("README.md"));

        let sources = resolve(&[dir.to_string_lossy().to_string()]);

        assert!(sources.files.is_empty());
        assert_eq!(sources.problems.len(), 1);
    }

    #[test]
    fn glob_expands_matches_in_the_last_component() {
        let dir = scratch("glob");
        touch(&dir.join("data/logs-a.csv"));
        touch(&dir.join("data/logs-b.csv"));
        touch(&dir.join("data/other.parquet"));
        let pattern = format!("{}/*/*.csv", dir.to_string_lossy());

        let sources = resolve(&[pattern]);

        assert_eq!(sources.files.len(), 2);
        assert!(sources.files.iter().all(|path| path.ends_with(".csv")));
        assert!(sources.problems.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn glob_expands_under_a_drive_letter() {
        let dir = scratch("glob_drive");
        touch(&dir.join("data/logs-a.csv"));
        touch(&dir.join("data/logs-b.csv"));
        let root = canonical_file_path(&dir.to_string_lossy()).unwrap();
        assert!(root.as_bytes().get(1) == Some(&b':'), "{root}");

        let sources = resolve(&[format!(r"{root}\data\*.csv")]);

        assert_eq!(sources.files.len(), 2);
        assert!(sources.problems.is_empty());
    }

    #[test]
    fn verbatim_prefixes_are_dropped() {
        assert_eq!(strip_verbatim(r"\\?\C:\data\x.csv"), r"C:\data\x.csv");
        assert_eq!(
            strip_verbatim(r"\\?\UNC\host\share\x.csv"),
            r"\\host\share\x.csv"
        );
        assert_eq!(strip_verbatim("/home/al/x.csv"), "/home/al/x.csv");
        // A verbatim path that is not a drive path keeps its prefix.
        assert_eq!(
            strip_verbatim(r"\\?\Volume{1234}\x.csv"),
            r"\\?\Volume{1234}\x.csv"
        );
    }

    #[test]
    fn unmatched_glob_is_reported() {
        let dir = scratch("no_match");
        let pattern = format!("{}/*.csv", dir.to_string_lossy());

        let sources = resolve(&[pattern]);

        assert!(sources.files.is_empty());
        assert_eq!(sources.problems.len(), 1);
    }

    #[test]
    fn database_and_data_files_split_by_kind() {
        let dir = scratch("mixed");
        let csv = dir.join("events.csv");
        let duckdb = dir.join("warehouse.duckdb");
        touch(&csv);
        touch(&duckdb);

        let sources = resolve(&[
            csv.to_string_lossy().to_string(),
            duckdb.to_string_lossy().to_string(),
        ]);

        assert_eq!(
            sources.files,
            [canonical_file_path(csv.to_str().unwrap()).unwrap()]
        );
        assert_eq!(sources.database, Some(duckdb.to_string_lossy().to_string()));
    }

    #[test]
    fn repeated_paths_are_attached_once() {
        let dir = scratch("repeats");
        let csv = dir.join("events.csv");
        touch(&csv);

        let path = csv.to_string_lossy().to_string();
        let sources = resolve(&[
            path.clone(),
            dir.join("./events.csv").to_string_lossy().into_owned(),
            dir.to_string_lossy().to_string(),
        ]);

        assert_eq!(sources.files, [canonical_file_path(&path).unwrap()]);
    }

    #[test]
    fn missing_path_is_reported() {
        let sources = resolve(&["/nonexistent/ducklocal/missing.csv".to_string()]);

        assert!(sources.files.is_empty());
        assert_eq!(sources.problems.len(), 1);
    }

    #[test]
    fn only_explicit_database_dialog_paths_allow_creation() {
        let dir = scratch("create_dialog");
        for name in ["new.duckdb", "new.DUCKDB"] {
            let path = dir.join(name).to_string_lossy().into_owned();
            assert_eq!(resolve_dialog_path(&path).database, Some(path.clone()));
            let ordinary = resolve(&[path]);
            assert!(ordinary.database.is_none());
            assert_eq!(ordinary.problems.len(), 1);
        }
        for name in [
            "missing.csv",
            "missing",
            "missing.txt",
            "*.duckdb",
            "?.duckdb",
        ] {
            let path = dir.join(name).to_string_lossy().into_owned();
            let sources = resolve_dialog_path(&path);
            assert!(sources.database.is_none(), "{name}");
            assert_eq!(sources.problems.len(), 1, "{name}");
        }
    }

    #[test]
    fn relative_and_absolute_paths_resolve_to_one_file() {
        let relative = format!("target/source-path-{}.csv", std::process::id());
        touch(Path::new(&relative));
        let absolute = canonical_file_path(&relative).unwrap();
        let sources = resolve(&[relative.clone(), absolute.clone(), format!("./{relative}")]);
        assert_eq!(sources.files, [absolute]);
        assert!(sources.problems.is_empty());
        std::fs::remove_file(relative).unwrap();
    }

    #[test]
    fn files_past_the_cap_are_dropped_and_reported() {
        let dir = scratch("cap");
        let mut sources = Sources::default();
        let mut seen = BTreeSet::new();
        for ix in 0..MAX_FILES + 3 {
            let path = dir.join(format!("file-{ix}.csv"));
            touch(&path);
            add_file(path.to_string_lossy().into_owned(), &mut sources, &mut seen);
        }

        assert_eq!(sources.files.len(), MAX_FILES);
        assert!(sources.truncated);
    }
}
