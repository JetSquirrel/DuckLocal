//! Data files and paths on this machine: which files hold data DuckDB can
//! read, in what format, and how a path is written for people (`~`).

/// `$HOME`, read once. `file_label` runs on every frame of both the title
/// bar and the status bar, so it should not go back to the environment each
/// time. Windows does not set `HOME` outside a Unix-style shell; its home is
/// `USERPROFILE`.
pub(crate) fn home() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok()
            .map(|home| home.trim_end_matches(std::path::is_separator).to_string())
            .filter(|home| !home.is_empty())
    })
    .as_deref()
}

/// Display `$HOME` as `~`.
pub(crate) fn compact_home(path: &str) -> String {
    match home() {
        Some(home) => compact_home_under(path, home),
        None => path.to_string(),
    }
}

/// `path` with a leading `home` shown as `~` — only at a path boundary, so a
/// home of `/Users/al` leaves `/Users/alice/x` alone.
pub(crate) fn compact_home_under(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            format!("~{rest}")
        }
        _ => path.to_string(),
    }
}

/// Replace a `~/` prefix (or `~\` on Windows) with `$HOME` expanded.
pub fn expand_tilde(path: &str) -> String {
    let mut chars = path.chars();
    if chars.next() == Some('~') && chars.next().is_some_and(std::path::is_separator) {
        if let Some(home) = home() {
            return format!("{home}{}", &path[1..]);
        }
    }
    path.to_string()
}

/// The extension that says what a data file holds. DuckDB reads gzipped text
/// as it reads plain text, and logs such as CloudTrail's arrive as `.json.gz`,
/// so `.gz` says nothing by itself. A gzipped Parquet file is not one DuckDB
/// can read.
pub(crate) fn data_extension(path: &str) -> Option<String> {
    let path = std::path::Path::new(path);
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    if ext != "gz" {
        return Some(ext);
    }
    let inner = std::path::Path::new(path.file_stem()?)
        .extension()?
        .to_string_lossy()
        .to_lowercase();
    (inner != "parquet").then_some(inner)
}

/// DuckDB table-function reader for a data file extension, if supported.
pub(crate) fn data_file_reader(path: &str) -> Option<&'static str> {
    let ext = data_extension(path)?;
    match ext.as_str() {
        "csv" | "tsv" | "txt" => Some("read_csv_auto"),
        "parquet" => Some("read_parquet"),
        "json" | "ndjson" | "jsonl" => Some("read_json_auto"),
        _ => None,
    }
}

/// Whether `path` is an Excel/ODS workbook, which calamine imports as tables.
pub fn is_excel_file(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase());
    matches!(ext.as_deref(), Some("xlsx" | "xls" | "xlsb" | "ods"))
}

/// Whether `path` is a data file that can be attached.
pub fn is_data_file(path: &str) -> bool {
    data_file_reader(path).is_some() || is_excel_file(path)
}

/// Coarse kind label for a data file extension, stored in the registry.
pub fn data_file_kind(path: &str) -> Option<&'static str> {
    if is_excel_file(path) {
        return Some("excel");
    }
    let ext = data_extension(path)?;
    match ext.as_str() {
        "csv" | "tsv" | "txt" => Some("csv"),
        "parquet" => Some("parquet"),
        "json" | "ndjson" | "jsonl" => Some("json"),
        _ => None,
    }
}

/// Whether two paths name the same file. Compared as the file system
/// resolves them, not as text: on Windows `E:\Proj.dash` and
/// `E:\proj.dash` are one file, and so are a relative and an absolute
/// spelling anywhere. A path that does not resolve (the file is gone) falls
/// back to its text.
pub fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_compacted_only_at_a_path_boundary() {
        assert_eq!(
            compact_home_under("/Users/al/x.csv", "/Users/al"),
            "~/x.csv"
        );
        assert_eq!(compact_home_under("/Users/al", "/Users/al"), "~");
        assert_eq!(
            compact_home_under("/Users/alice/x", "/Users/al"),
            "/Users/alice/x"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_home_is_compacted_at_a_backslash() {
        assert_eq!(
            compact_home_under(r"C:\Users\al\x.csv", r"C:\Users\al"),
            r"~\x.csv"
        );
        assert_eq!(
            compact_home_under(r"C:\Users\alice\x", r"C:\Users\al"),
            r"C:\Users\alice\x"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_tilde_expansion_takes_a_backslash() {
        let expanded = expand_tilde(r"~\data\x.duckdb");
        assert!(!expanded.starts_with('~'));
        assert!(expanded.ends_with(r"\data\x.duckdb"));
    }

    #[test]
    fn tilde_expansion() {
        let expanded = expand_tilde("~/data/x.duckdb");
        assert!(!expanded.starts_with("~"));
        assert!(expanded.ends_with("/data/x.duckdb"));
    }

    #[test]
    fn data_file_detection() {
        assert!(is_data_file("/tmp/a.csv"));
        assert!(is_data_file("/tmp/a.PARQUET".to_lowercase().as_str()));
        assert!(is_data_file("/tmp/a.ndjson"));
        assert!(is_data_file("/tmp/a.xlsx"));
        assert!(is_data_file("/tmp/a.XLS".to_lowercase().as_str()));
        assert!(is_data_file("/tmp/a.xlsb"));
        assert!(is_data_file("/tmp/a.ods"));
        assert!(!is_data_file("/tmp/a.duckdb"));
        assert!(!is_data_file("/tmp/a"));
        assert_eq!(data_file_kind("/tmp/a.xlsx"), Some("excel"));
        assert_eq!(data_file_kind("/tmp/a.csv"), Some("csv"));
    }
}
