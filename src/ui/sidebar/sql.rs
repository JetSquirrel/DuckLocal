//! Generated SQL (`SELECT`, `ALTER COLUMN`) and Markdown table descriptions.

use std::fmt::Write;

use super::model::{ColumnRef, TableRef};
use crate::schema::{NodeKind, TableInfo};
use crate::script::SearchPath;
use crate::ui::completion::{identifier_insert, relative_table_name};

fn qualified_table_name(table: &TableRef, path: Option<&SearchPath>) -> String {
    relative_table_name(path, &table.database, &table.schema, &table.name)
}

pub(super) fn select_star_sql(table: &TableRef, path: Option<&SearchPath>) -> String {
    format!(
        "SELECT *\nFROM {}\nLIMIT 100;",
        qualified_table_name(table, path)
    )
}

pub(super) fn overview_sql(table: &TableRef, path: Option<&SearchPath>) -> String {
    format!("FROM {};", qualified_table_name(table, path))
}

pub(super) fn select_column_sql(column: &ColumnRef, path: Option<&SearchPath>) -> String {
    select_columns_sql(&column.table, &[column.name.as_str()], path)
}

pub(super) fn select_columns_sql(
    table: &TableRef,
    names: &[&str],
    path: Option<&SearchPath>,
) -> String {
    if names.is_empty() {
        return select_star_sql(table, path);
    }
    let columns: Vec<String> = names.iter().map(|n| identifier_insert(n)).collect();
    format!(
        "SELECT {}\nFROM {}\nLIMIT 100;",
        columns.join(", "),
        qualified_table_name(table, path)
    )
}

pub(super) fn alter_column_type_sql(column: &ColumnRef, new_type: &str) -> String {
    format!(
        "ALTER TABLE {} ALTER COLUMN {} SET DATA TYPE {new_type}",
        qualified_table_name(&column.table, None),
        identifier_insert(&column.name)
    )
}

pub(super) fn select_s3_file_sql(uri: &str) -> String {
    format!("SELECT *\nFROM '{}'\nLIMIT 100;", uri.replace('\'', "''"))
}

pub(super) fn table_info_text(table: &TableInfo) -> String {
    let name = relative_table_name(None, &table.database, &table.schema, &table.name);
    let kind = match table.kind {
        NodeKind::Table => "table",
        NodeKind::View => "view",
    };
    let rows = table
        .estimated_rows
        .map(|n| format!(", ~{n} rows"))
        .unwrap_or_default();
    let mut text = format!(
        "{name} ({kind}{rows}, {} columns)\n\n| column | type |\n|---|---|\n",
        table.columns.len()
    );
    for col in &table.columns {
        let _ = writeln!(
            text,
            "| {} | {} |",
            col.name.replace('|', "\\|"),
            col.data_type
        );
    }
    text
}

#[cfg(test)]
mod tests {
    // Deliberately not `use super::*`: a `gpui_kit::*` glob anywhere in the
    // import chain drags gpui's `test` attribute macro into scope and shadows
    // the built-in `#[test]`.
    use super::{
        alter_column_type_sql, select_column_sql, select_columns_sql, select_s3_file_sql,
        select_star_sql, table_info_text,
    };
    use crate::schema::{ColumnInfo, NodeKind, TableInfo};
    use crate::script::SearchPath;
    use crate::ui::sidebar::model::{ColumnRef, TableRef};

    fn table_ref(name: &str, is_view: bool) -> TableRef {
        TableRef {
            database: "memory".to_string(),
            schema: "main".to_string(),
            name: name.to_string(),
            is_view,
        }
    }

    #[test]
    fn s3_file_sql_escapes_quotes() {
        assert_eq!(
            select_s3_file_sql("s3://logs/2024/a.parquet"),
            "SELECT *\nFROM 's3://logs/2024/a.parquet'\nLIMIT 100;"
        );
        assert_eq!(
            select_s3_file_sql("s3://logs/it's.csv"),
            "SELECT *\nFROM 's3://logs/it''s.csv'\nLIMIT 100;"
        );
    }

    #[test]
    fn generated_selects_qualify_and_quote() {
        assert_eq!(
            select_star_sql(&table_ref("orders", false), None),
            "SELECT *\nFROM memory.main.orders\nLIMIT 100;"
        );
        // Names that are not plain identifiers get double-quoted.
        assert_eq!(
            select_star_sql(&table_ref("order items", false), None),
            "SELECT *\nFROM memory.main.\"order items\"\nLIMIT 100;"
        );

        let column = ColumnRef {
            table: table_ref("orders", false),
            name: "total amount".to_string(),
            data_type: "DOUBLE".to_string(),
        };
        assert_eq!(
            select_column_sql(&column, None),
            "SELECT \"total amount\"\nFROM memory.main.orders\nLIMIT 100;"
        );
    }

    #[test]
    fn picked_columns_select_in_the_order_given() {
        let orders = table_ref("orders", false);
        assert_eq!(
            select_columns_sql(&orders, &["id", "total amount"], None),
            "SELECT id, \"total amount\"\nFROM memory.main.orders\nLIMIT 100;"
        );
        assert_eq!(
            select_columns_sql(&orders, &[], None),
            select_star_sql(&orders, None)
        );
    }

    #[test]
    fn after_use_previews_drop_what_the_search_path_supplies() {
        let path = |database: &str, schema: &str| SearchPath {
            database: database.into(),
            schema: schema.into(),
        };
        let orders = table_ref("orders", false);
        assert_eq!(
            select_star_sql(&orders, Some(&path("memory", "main"))),
            "SELECT *\nFROM orders\nLIMIT 100;"
        );
        assert_eq!(
            select_star_sql(&orders, Some(&path("memory", "staging"))),
            "SELECT *\nFROM main.orders\nLIMIT 100;"
        );
        assert_eq!(
            select_star_sql(&orders, Some(&path("nl_railway", "main"))),
            "SELECT *\nFROM memory.main.orders\nLIMIT 100;"
        );
    }

    #[test]
    fn alter_type_sql_quotes_identifiers_and_keeps_raw_type() {
        let column = ColumnRef {
            table: table_ref("orders", false),
            name: "amount".to_string(),
            data_type: "INTEGER".to_string(),
        };
        assert_eq!(
            alter_column_type_sql(&column, "DECIMAL(10,2)"),
            "ALTER TABLE memory.main.orders ALTER COLUMN amount SET DATA TYPE DECIMAL(10,2)"
        );
    }

    #[test]
    fn quotes_escape_embedded_double_quotes() {
        assert_eq!(
            select_star_sql(&table_ref("we\"ird", false), None),
            "SELECT *\nFROM memory.main.\"we\"\"ird\"\nLIMIT 100;"
        );
    }

    #[test]
    fn alter_type_sql_is_accepted_by_duckdb() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orders(id INTEGER, amount INTEGER); INSERT INTO orders VALUES (1, 42);",
        )
        .unwrap();
        let column = ColumnRef {
            table: table_ref("orders", false),
            name: "amount".to_string(),
            data_type: "INTEGER".to_string(),
        };
        conn.execute_batch(&alter_column_type_sql(&column, "DECIMAL(10,2)"))
            .unwrap();
        let value: String = conn
            .query_row("SELECT amount::VARCHAR FROM orders", [], |r| r.get(0))
            .unwrap();
        assert_eq!(value, "42.00");
    }

    #[test]
    fn table_info_lists_every_column_as_markdown() {
        let column = |name: &str, data_type: &str| ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
        };
        let table = TableInfo {
            database: "memory".to_string(),
            schema: "main".to_string(),
            name: "orders".to_string(),
            kind: NodeKind::Table,
            estimated_rows: Some(42),
            columns: vec![column("date", "DATE"), column("a|b", "VARCHAR")],
        };
        assert_eq!(
            table_info_text(&table),
            "memory.main.orders (table, ~42 rows, 2 columns)\n\n\
             | column | type |\n|---|---|\n\
             | date | DATE |\n\
             | a\\|b | VARCHAR |\n"
        );
    }
}
