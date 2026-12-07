//! Projection of catalog, local files, recents, and S3 into `TreeItem`s and metadata.

use std::collections::HashMap;

use gpui_kit::component::tree::TreeItem;
use gpui_kit::SharedString;

use super::model::{ColumnRef, DatabaseRef, FileRef, SchemaNodeKind, SchemaNodeMeta, TableRef};
use super::s3::{s3_children_items, S3Browse};
use crate::i18n::tr;
use crate::recents::RecentDocument;
use crate::schema::{ColumnInfo, DatabaseInfo, NodeKind, TableInfo};
use crate::state::{format_rows, AttachedFileView};

fn group_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    kind: SchemaNodeKind,
    children: Vec<TreeItem>,
    meta: &mut HashMap<SharedString, SchemaNodeMeta>,
) -> TreeItem {
    let id = id.into();
    meta.insert(
        id.clone(),
        SchemaNodeMeta::new(kind, Some(children.len().to_string().into())),
    );
    TreeItem::new(id, label).expanded(true).children(children)
}

pub(super) fn build_tree_items(
    catalog: &[DatabaseInfo],
    attached_files: &[AttachedFileView],
    recents: &[RecentDocument],
    s3_browse: Option<&S3Browse>,
) -> (Vec<TreeItem>, HashMap<SharedString, SchemaNodeMeta>) {
    let mut meta = HashMap::new();
    let mut items = Vec::new();

    if !attached_files.is_empty() {
        let duplicated = crate::ui::workspace::duplicate_titles(
            attached_files.iter().map(|f| f.view_name.as_str()),
        );
        let file_items = attached_files
            .iter()
            .map(|f| {
                file_tree_item(
                    f,
                    duplicated.contains(&f.view_name.as_str()),
                    catalog,
                    &mut meta,
                )
            })
            .collect();
        items.push(group_item(
            "group:local-files",
            tr("sidebar.group.local_files"),
            SchemaNodeKind::LocalFilesGroup,
            file_items,
            &mut meta,
        ));
    }

    if let Some(group) = recents_group(
        "group:dashboards",
        tr("sidebar.group.dashboards"),
        recents,
        &mut meta,
    ) {
        items.push(group);
    }

    if let Some(browse) = s3_browse {
        let s3_id: SharedString = "s3:root".into();
        meta.insert(
            s3_id.clone(),
            SchemaNodeMeta::new(
                SchemaNodeKind::S3Status,
                Some(tr("sidebar.s3.configured").into()),
            ),
        );
        let children = s3_children_items(&s3_id, &browse.children, &mut meta);
        items.push(
            TreeItem::new(s3_id, "S3")
                .expanded(browse.expanded)
                .children(children),
        );
    }

    for (ix, db) in catalog.iter().enumerate() {
        let is_main = ix == 0;
        if is_main && db.tables.is_empty() {
            continue;
        }
        let db_id: SharedString = format!("db:{}", db.name).into();
        meta.insert(
            db_id.clone(),
            SchemaNodeMeta {
                database: Some(DatabaseRef {
                    name: db.name.clone(),
                    is_main,
                }),
                hint: database_hint(db),
                tooltip: db
                    .path
                    .as_deref()
                    .map(|p| crate::db::compact_home(p).into()),
                ..SchemaNodeMeta::new(
                    SchemaNodeKind::Database,
                    Some(db.tables.len().to_string().into()),
                )
            },
        );

        let mut schemas: Vec<(String, Vec<&TableInfo>)> = Vec::new();
        for table in &db.tables {
            match schemas.iter_mut().find(|(name, _)| *name == table.schema) {
                Some((_, tables)) => tables.push(table),
                None => schemas.push((table.schema.clone(), vec![table])),
            }
        }
        let schema_items: Vec<_> = schemas
            .into_iter()
            .map(|(schema, tables)| {
                let table_items = tables
                    .iter()
                    .map(|t| table_tree_item(t, &mut meta))
                    .collect();
                group_item(
                    format!("schema:{}.{schema}", db.name),
                    schema,
                    SchemaNodeKind::Schema,
                    table_items,
                    &mut meta,
                )
            })
            .collect();
        items.push(
            TreeItem::new(db_id, db.name.clone())
                .expanded(true)
                .children(schema_items),
        );
    }

    (items, meta)
}

fn recents_group(
    id: &str,
    label: &str,
    recents: &[RecentDocument],
    meta: &mut HashMap<SharedString, SchemaNodeMeta>,
) -> Option<TreeItem> {
    let mut documents: Vec<&RecentDocument> = recents.iter().collect();
    sort_documents(&mut documents);
    if documents.is_empty() {
        return None;
    }
    let duplicated =
        crate::ui::workspace::duplicate_titles(documents.iter().map(|d| d.title.as_str()));
    let rows = documents
        .iter()
        .map(|doc| {
            let row_id: SharedString = format!("{id}:{}", doc.path).into();
            let hint = duplicated
                .contains(&doc.title.as_str())
                .then(|| crate::ui::workspace::parent_name(std::path::Path::new(&doc.path)))
                .flatten()
                .map(SharedString::from);
            meta.insert(
                row_id.clone(),
                SchemaNodeMeta {
                    doc: Some((*doc).clone()),
                    hint,
                    tooltip: Some(crate::db::compact_home(&doc.path).into()),
                    ..SchemaNodeMeta::new(SchemaNodeKind::RecentDocument, None)
                },
            );
            TreeItem::new(row_id, doc.title.clone())
        })
        .collect();
    Some(group_item(
        id,
        label,
        SchemaNodeKind::DashboardsGroup,
        rows,
        meta,
    ))
}

fn column_tree_items(
    columns: &[ColumnInfo],
    table_ref: Option<&TableRef>,
    id_prefix: &str,
    meta: &mut HashMap<SharedString, SchemaNodeMeta>,
) -> Vec<TreeItem> {
    columns
        .iter()
        .map(|col| {
            let id: SharedString = format!("{id_prefix}{}", col.name).into();
            meta.insert(
                id.clone(),
                SchemaNodeMeta {
                    column: table_ref.map(|table| ColumnRef {
                        table: table.clone(),
                        name: col.name.clone(),
                        data_type: col.data_type.clone(),
                    }),
                    ..SchemaNodeMeta::new(
                        SchemaNodeKind::Column,
                        Some(col.data_type.clone().into()),
                    )
                },
            );
            TreeItem::new(id, col.name.clone())
        })
        .collect()
}

fn file_tree_item(
    file: &AttachedFileView,
    duplicate: bool,
    catalog: &[DatabaseInfo],
    meta: &mut HashMap<SharedString, SchemaNodeMeta>,
) -> TreeItem {
    let file_id: SharedString = format!("file:{}", file.id).into();
    let table = catalog
        .iter()
        .flat_map(|db| db.tables.iter())
        .find(|t| t.name == file.view_name);
    let table_ref = table.map(|t| TableRef {
        database: t.database.clone(),
        schema: t.schema.clone(),
        name: t.name.clone(),
        is_view: true,
    });
    meta.insert(
        file_id.clone(),
        SchemaNodeMeta {
            file: Some(FileRef {
                id: file.id,
                view_name: file.view_name.clone(),
            }),
            table: table_ref.clone(),
            hint: file_hint(&file.path, &file.view_name, duplicate),
            tooltip: Some(crate::db::compact_home(&file.path).into()),
            ..SchemaNodeMeta::new(
                SchemaNodeKind::File,
                file.row_count.map(|n| format_rows(n).into()),
            )
        },
    );
    let columns = table
        .map(|t| {
            column_tree_items(
                &t.columns,
                table_ref.as_ref(),
                &format!("file-col:{}:", file.id),
                meta,
            )
        })
        .unwrap_or_default();
    TreeItem::new(file_id, file.view_name.clone()).children(columns)
}

fn table_tree_item(
    table: &TableInfo,
    meta: &mut HashMap<SharedString, SchemaNodeMeta>,
) -> TreeItem {
    let table_id: SharedString =
        format!("table:{}.{}.{}", table.database, table.schema, table.name).into();
    let is_view = table.kind == NodeKind::View;
    let table_ref = TableRef {
        database: table.database.clone(),
        schema: table.schema.clone(),
        name: table.name.clone(),
        is_view,
    };
    let kind = if is_view {
        SchemaNodeKind::View
    } else {
        SchemaNodeKind::Table
    };
    let detail = (!is_view)
        .then(|| table.estimated_rows.map(|n| format_rows(n).into()))
        .flatten();
    meta.insert(
        table_id.clone(),
        SchemaNodeMeta {
            table: Some(table_ref.clone()),
            ..SchemaNodeMeta::new(kind, detail)
        },
    );
    let prefix = format!("col:{}.{}.{}.", table.database, table.schema, table.name);
    let columns = column_tree_items(&table.columns, Some(&table_ref), &prefix, meta);
    TreeItem::new(table_id, table.name.clone()).children(columns)
}

fn contains_ignore_case(haystack: &str, needle_lower: &str, needle_ascii: bool) -> bool {
    if needle_ascii && haystack.is_ascii() {
        let n = needle_lower.as_bytes();
        haystack
            .as_bytes()
            .windows(n.len())
            .any(|w| w.eq_ignore_ascii_case(n))
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

/// Filter `items` to rows matching `query` (case-insensitive) and their ancestors.
pub(super) fn filter_tree(items: impl AsRef<[TreeItem]>, query: &str) -> Vec<TreeItem> {
    let items = items.as_ref();
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return items.to_vec();
    }
    let ascii = query.is_ascii();
    fn keep(item: &TreeItem, query: &str, ascii: bool) -> Option<TreeItem> {
        if contains_ignore_case(&item.label, query, ascii) {
            return Some(item.clone());
        }
        let children: Vec<TreeItem> = item
            .children
            .iter()
            .filter_map(|child| keep(child, query, ascii))
            .collect();
        (!children.is_empty()).then(|| {
            TreeItem::new(item.id.clone(), item.label.clone())
                .expanded(true)
                .children(children)
        })
    }
    items
        .iter()
        .filter_map(|item| keep(item, &query, ascii))
        .collect()
}

fn sort_documents(documents: &mut [&RecentDocument]) {
    documents.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn database_hint(db: &DatabaseInfo) -> Option<SharedString> {
    let mut parts = Vec::new();
    if !db.kind.is_empty() && !db.kind.eq_ignore_ascii_case("duckdb") {
        parts.push(db.kind.to_lowercase());
    }
    if db.read_only {
        parts.push(tr("sidebar.database.read_only").to_string());
    }
    (!parts.is_empty()).then(|| parts.join(crate::i18n::sep()).into())
}

fn file_hint(path: &str, view_name: &str, duplicate: bool) -> Option<SharedString> {
    let path = std::path::Path::new(path);
    let mut parts = Vec::new();
    let stem = path.file_stem().map(|s| s.to_string_lossy());
    if stem.as_deref() != Some(view_name) {
        if let Some(name) = path.file_name() {
            parts.push(name.to_string_lossy().to_string());
        }
    }
    if duplicate {
        parts.extend(crate::ui::workspace::parent_name(path));
    }
    (!parts.is_empty()).then(|| parts.join(crate::i18n::sep()).into())
}

#[cfg(test)]
mod file_hint_tests {
    use super::{file_hint, filter_tree, sort_documents};
    use crate::recents::{RecentDocument, RecentKind};
    use gpui_kit::component::tree::TreeItem;

    #[test]
    fn recent_documents_keep_their_places_whichever_was_opened_last() {
        let doc = |title: &str, path: &str| RecentDocument {
            kind: RecentKind::Dashboard,
            path: path.to_string(),
            title: title.to_string(),
        };
        let usage = doc("dashboard", "/ex/usage_dashboard/dashboard.dash");
        let orders = doc("dashboard", "/ex/orders_dashboard/dashboard.dash");
        let sales = doc("Sales", "/ex/sales.dash");
        // Most recent first, as stored, in either order: the sidebar agrees.
        for stored in [vec![&usage, &orders, &sales], vec![&sales, &orders, &usage]] {
            let mut shown = stored;
            sort_documents(&mut shown);
            let paths: Vec<&str> = shown.iter().map(|doc| doc.path.as_str()).collect();
            assert_eq!(
                paths,
                [
                    "/ex/orders_dashboard/dashboard.dash",
                    "/ex/usage_dashboard/dashboard.dash",
                    "/ex/sales.dash"
                ]
            );
        }
    }

    #[test]
    fn a_file_named_like_its_view_needs_no_hint() {
        assert_eq!(file_hint("/data/sales.csv", "sales", false), None);
    }

    #[test]
    fn a_renamed_view_shows_its_file_and_a_duplicate_its_folder() {
        assert_eq!(
            file_hint("/data/sales.csv", "sales_2", false).as_deref(),
            Some("sales.csv")
        );
        assert_eq!(
            file_hint("/logs/samples/sales.csv", "sales", true).as_deref(),
            Some("samples")
        );
        assert_eq!(
            file_hint("/x/book.xlsx", "book_Extra", true).as_deref(),
            Some(format!("book.xlsx{}x", crate::i18n::sep()).as_str())
        );
    }

    /// Each kept row as `depth:label`, open or not, in tree order.
    fn outline(items: &[TreeItem]) -> Vec<String> {
        fn walk(item: &TreeItem, depth: usize, out: &mut Vec<String>) {
            let open = if item.is_expanded() { "+" } else { "" };
            out.push(format!("{depth}:{}{open}", item.label));
            for child in &item.children {
                walk(child, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        for item in items {
            walk(item, 0, &mut out);
        }
        out
    }

    fn catalog() -> Vec<TreeItem> {
        let table = |name: &str, columns: &[&str]| {
            TreeItem::new(format!("t:{name}"), name.to_string()).children(
                columns
                    .iter()
                    .map(|c| TreeItem::new(format!("c:{name}.{c}"), c.to_string())),
            )
        };
        vec![TreeItem::new("db", "memory").expanded(true).children([
            table("orders", &["order_id", "Amount"]),
            table("users", &["user_id", "email"]),
        ])]
    }

    #[test]
    fn a_column_match_opens_its_table_and_hides_the_rest() {
        assert_eq!(
            outline(&filter_tree(catalog(), "amount")),
            ["0:memory+", "1:orders+", "2:Amount"]
        );
    }

    #[test]
    fn a_table_match_keeps_all_its_columns_closed() {
        assert_eq!(
            outline(&filter_tree(catalog(), "USERS")),
            ["0:memory+", "1:users", "2:user_id", "2:email"]
        );
    }

    #[test]
    fn no_query_keeps_everything_and_no_match_keeps_nothing() {
        assert_eq!(outline(&filter_tree(catalog(), "  ")), outline(&catalog()));
        assert!(filter_tree(catalog(), "zzz").is_empty());
    }
}
