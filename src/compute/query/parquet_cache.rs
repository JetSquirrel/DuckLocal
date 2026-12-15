//! Parquet caching for notebook cell results.

use duckdb::Connection;

use super::QueryResult;

/// Persistent single-threaded in-memory connection for notebook result Parquet
/// read/write so saving or loading cached cells does not spawn a new DuckDB
/// instance on every call.
static PARQUET_CONN: std::sync::LazyLock<std::sync::Mutex<Option<Connection>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

fn with_parquet_conn<T>(f: impl FnOnce(&Connection) -> duckdb::Result<T>) -> duckdb::Result<T> {
    let mut guard = PARQUET_CONN.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let config = crate::storage::duckdb_file::config()?.with("threads", "1")?;
        *guard = Some(Connection::open_in_memory_with_flags(config)?);
    }
    f(guard.as_ref().expect("initialized above"))
}

/// Save `result`'s rows as a Parquet file at `path`, one VARCHAR column each
/// (`c0`, `c1`, …), a SQL NULL as null: a notebook's cached result.
pub(crate) fn save_text_parquet(
    path: &std::path::Path,
    result: &QueryResult,
) -> duckdb::Result<()> {
    with_parquet_conn(|conn| {
        let width = result.columns.len().max(1);
        let columns: Vec<String> = (0..width).map(|ix| format!("c{ix} VARCHAR")).collect();
        conn.execute_batch(&format!(
            "CREATE OR REPLACE TABLE r ({})",
            columns.join(", ")
        ))?;
        let write = (|| -> duckdb::Result<()> {
            {
                let mut appender = conn.appender("r")?;
                for (row_ix, row) in result.rows.iter().enumerate() {
                    let cells = (0..width).map(|ix| {
                        row.get(ix)
                            .filter(|_| !result.is_sql_null(row_ix, ix))
                            .map(String::as_str)
                    });
                    appender.append_row(duckdb::appender_params_from_iter(cells))?;
                }
                appender.flush()?;
            }
            conn.execute_batch(&format!(
                "COPY r TO {} (FORMAT parquet, COMPRESSION zstd)",
                crate::sql::literal(&path.to_string_lossy())
            ))
        })();
        let _ = conn.execute_batch("DROP TABLE IF EXISTS r");
        write
    })
}

/// Rows of text, and the `(row, column)` of each cell holding the text
/// `NULL` rather than a null.
pub(crate) type TextRows = (Vec<Vec<String>>, std::collections::HashSet<(usize, usize)>);

/// The rows of a Parquet file [`save_text_parquet`] wrote, `width` columns
/// each: a null as `NULL`, with the cells that held the text `NULL` named
/// apart. `None` when it cannot be read.
pub(crate) fn load_text_parquet(path: &std::path::Path, width: usize) -> Option<TextRows> {
    with_parquet_conn(|conn| {
        let mut statement = conn.prepare(&format!(
            "SELECT * FROM read_parquet({})",
            crate::sql::literal(&path.to_string_lossy())
        ))?;
        let mut rows = Vec::new();
        let mut text_nulls = std::collections::HashSet::new();
        let mut read = statement.query([])?;
        while let Some(row) = read.next()? {
            let mut cells = Vec::with_capacity(width);
            for ix in 0..width {
                let cell: Option<String> = row.get(ix)?;
                match cell {
                    Some(text) => {
                        if text == "NULL" {
                            text_nulls.insert((rows.len(), ix));
                        }
                        cells.push(text);
                    }
                    None => cells.push("NULL".to_string()),
                }
            }
            rows.push(cells);
        }
        Ok((rows, text_nulls))
    })
    .ok()
}
