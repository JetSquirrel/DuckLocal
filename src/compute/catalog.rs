//! What the connection holds, as DuckDB's own catalog says: the databases,
//! their tables and views, and their columns. Blocking; call via
//! `smol::unblock`. What it means (how far a database reaches, what a
//! statement reads) is `context::catalog`'s.

use std::collections::HashMap;

use anyhow::Result;
use duckdb::Connection;

type TableKey = (String, String, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Table,
    View,
}

#[derive(Clone, Debug)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
}

#[derive(Clone, Debug)]
pub struct TableInfo {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub kind: NodeKind,
    pub estimated_rows: Option<i64>,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Clone, Debug)]
pub struct DatabaseInfo {
    pub name: String,
    pub path: Option<String>,
    pub kind: String,
    pub read_only: bool,
    pub tables: Vec<TableInfo>,
}

/// A database the window's connection has attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Database {
    pub name: String,
    /// `duckdb`, or the extension type an attach named.
    pub kind: String,
    pub path: Option<String>,
    pub read_only: bool,
}

/// The attached databases, without touching any of them.
pub(crate) fn databases_of(conn: &Connection) -> Result<Vec<Database>> {
    let mut statement = conn.prepare(
        "SELECT database_name, type, path, readonly FROM duckdb_databases()
         WHERE NOT internal ORDER BY database_oid",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Database {
            name: row.get(0)?,
            kind: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            path: row.get(2)?,
            read_only: row.get::<_, Option<bool>>(3)?.unwrap_or(false),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// [`databases_of`] on the window's connection, unless a query holds it:
/// `None` then, for a caller on the window's thread that must not wait.
pub(crate) fn databases_now() -> Option<Vec<Database>> {
    crate::compute::db::try_with_connection(databases_of).and_then(Result::ok)
}

pub fn load_catalog() -> Result<Vec<DatabaseInfo>> {
    crate::compute::db::with_connection(load_catalog_of)
}

pub fn load_catalog_of(conn: &Connection) -> Result<Vec<DatabaseInfo>> {
    let mut db_stmt = conn.prepare(
        "SELECT database_name, path, type, readonly
         FROM duckdb_databases()
         WHERE NOT internal
         ORDER BY database_oid",
    )?;
    let mut databases: Vec<DatabaseInfo> = db_stmt
        .query_map([], |r| {
            Ok(DatabaseInfo {
                name: r.get(0)?,
                path: r.get(1)?,
                kind: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                read_only: r.get::<_, Option<bool>>(3)?.unwrap_or(false),
                tables: Vec::new(),
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    // Clear quack's catalog cache so newly created remote tables become visible.
    if databases.iter().any(|d| d.kind == "quack") {
        conn.execute_batch("FROM quack_clear_cache()")?;
    }

    // Load all columns in one pass instead of scanning `duckdb_columns()` per table.
    let mut columns_by_table = columns_by_table(conn)?;
    let mut stmt = conn.prepare(
        "SELECT database_name, schema_name, table_name, estimated_size, false AS is_view
         FROM duckdb_tables()
         WHERE database_name != 'system'
           AND schema_name NOT IN ('information_schema', 'pg_catalog', 'system')
         UNION ALL
         SELECT database_name, schema_name, view_name, NULL, true
         FROM duckdb_views()
         WHERE database_name != 'system'
           AND schema_name NOT IN ('information_schema', 'pg_catalog', 'system')
         ORDER BY is_view, database_name, schema_name, table_name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, bool>(4)?,
        ))
    })?;
    for row in rows {
        let (database, schema, name, estimated_rows, is_view) = row?;
        let columns = columns_by_table
            .remove(&(database.clone(), schema.clone(), name.clone()))
            .unwrap_or_default();
        let ix = match databases.iter().position(|d| d.name == database) {
            Some(ix) => ix,
            None => {
                databases.push(DatabaseInfo {
                    name: database.clone(),
                    path: None,
                    kind: String::new(),
                    read_only: false,
                    tables: Vec::new(),
                });
                databases.len() - 1
            }
        };
        databases[ix].tables.push(TableInfo {
            database,
            schema,
            name,
            kind: if is_view {
                NodeKind::View
            } else {
                NodeKind::Table
            },
            estimated_rows,
            columns,
        });
    }
    Ok(databases)
}

fn columns_by_table(conn: &Connection) -> Result<HashMap<TableKey, Vec<ColumnInfo>>> {
    let mut stmt = conn.prepare(
        "SELECT database_name, schema_name, table_name, column_name, data_type
         FROM duckdb_columns()
         WHERE database_name != 'system'
           AND schema_name NOT IN ('information_schema', 'pg_catalog', 'system')
         ORDER BY database_name, schema_name, table_name, column_index",
    )?;
    let mut by_table: HashMap<TableKey, Vec<ColumnInfo>> = HashMap::new();
    for row in stmt.query_map([], |r| {
        Ok((
            (r.get(0)?, r.get(1)?, r.get(2)?),
            ColumnInfo {
                name: r.get(3)?,
                data_type: r.get(4)?,
            },
        ))
    })? {
        let (key, column) = row?;
        by_table.entry(key).or_default().push(column);
    }
    Ok(by_table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_tables_views_and_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orders(id INTEGER, amount DOUBLE);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE amount > 100;",
        )
        .unwrap();
        let catalog = load_catalog_of(&conn).unwrap();
        let all: Vec<&TableInfo> = catalog.iter().flat_map(|d| d.tables.iter()).collect();
        let orders = all.iter().find(|t| t.name == "orders").unwrap();
        assert_eq!(orders.kind, NodeKind::Table);
        assert_eq!(orders.columns.len(), 2);
        assert_eq!(orders.columns[1].data_type, "DOUBLE");
        let view = all.iter().find(|t| t.name == "big_orders").unwrap();
        assert_eq!(view.kind, NodeKind::View);
    }
}
