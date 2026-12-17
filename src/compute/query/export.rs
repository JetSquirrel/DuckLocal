//! Query export to CSV and Parquet via DuckDB `COPY`.

use anyhow::Result;
use duckdb::Connection;

use super::single_statement;

/// Export a query as CSV or Parquet via DuckDB `COPY`.
pub fn export(sql: &str, path: &str, format: ExportFormat) -> Result<()> {
    crate::compute::db::with_connection(|conn| export_of(conn, sql, path, format))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Parquet,
}

impl ExportFormat {
    fn duckdb_format(self) -> &'static str {
        match self {
            ExportFormat::Csv => "CSV",
            ExportFormat::Parquet => "PARQUET",
        }
    }

    /// `HEADER` is a CSV-only `COPY` option. The parquet writer does not
    /// declare it, and DuckDB rejects an undeclared option outright, so
    /// sending it unconditionally makes every parquet export fail.
    fn copy_options(self) -> &'static str {
        match self {
            ExportFormat::Csv => ", HEADER true",
            ExportFormat::Parquet => "",
        }
    }
}

pub fn export_of(conn: &Connection, sql: &str, path: &str, format: ExportFormat) -> Result<()> {
    let options = format!("FORMAT {}{}", format.duckdb_format(), format.copy_options());
    copy_of(conn, sql, path, &options)
}

/// Export a query as Parquet encrypted with the key `conn` knows as
/// `key_name`.
pub(crate) fn encrypted_export_of(
    conn: &Connection,
    sql: &str,
    path: &str,
    key_name: &str,
) -> Result<()> {
    let options = format!(
        "FORMAT PARQUET, ENCRYPTION_CONFIG {{footer_key: {}}}",
        crate::sql::literal(key_name)
    );
    copy_of(conn, sql, path, &options)
}

fn copy_of(conn: &Connection, sql: &str, path: &str, options: &str) -> Result<()> {
    let body = single_statement(sql)?;
    // Expanded before it is quoted: a home folder can hold a quote too.
    let target = crate::sql::literal(&crate::storage::files::expand_tilde(path));
    // On its own line: a trailing `-- comment` stays a comment instead of
    // swallowing the closing `)`.
    conn.execute_batch(&format!("COPY ({body}\n) TO {target} ({options})"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap()
    }

    #[test]
    fn export_csv_writes_file() {
        let conn = mem();
        let dir = std::env::temp_dir().join("ducklocal_test_export.csv");
        export_of(
            &conn,
            "SELECT 1 AS a, 'x' AS b -- trailing comment",
            dir.to_str().unwrap(),
            ExportFormat::Csv,
        )
        .unwrap();
        let content = std::fs::read_to_string(&dir).unwrap();
        assert!(content.contains("a,b"));
        assert!(export_of(
            &conn,
            "SELECT 1; SELECT 2",
            dir.to_str().unwrap(),
            ExportFormat::Csv,
        )
        .is_err());
        std::fs::remove_file(&dir).ok();
    }

    #[test]
    fn export_writes_to_a_path_with_a_quote() {
        let conn = mem();
        let dir = std::env::temp_dir().join(format!("ducklocal_o'brien_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("it's.csv");
        export_of(
            &conn,
            "SELECT 1 AS a",
            path.to_str().unwrap(),
            ExportFormat::Csv,
        )
        .unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains('a'));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn export_parquet_writes_readable_file() {
        let conn = mem();
        let path = std::env::temp_dir().join("ducklocal_test_export.parquet");
        let path = path.to_str().unwrap();
        export_of(
            &conn,
            "SELECT 1 AS a, 'x' AS b",
            path,
            ExportFormat::Parquet,
        )
        .unwrap();
        // Reading it back proves the writer accepted the options and produced
        // parquet, rather than the file merely being non-empty.
        let rows: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM read_parquet('{path}')"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);
        std::fs::remove_file(path).ok();
    }
}
