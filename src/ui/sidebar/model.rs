//! Per-node sidebar metadata beside each `TreeItem`.

use gpui_kit::SharedString;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SchemaNodeKind {
    #[default]
    Database,
    Schema,
    Table,
    View,
    Column,
    LocalFilesGroup,
    File,
    DashboardsGroup,
    RecentDocument,
    S3Status,
    S3Bucket,
    S3Prefix,
    S3File,
    S3Message,
}

#[derive(Clone)]
pub(super) struct FileRef {
    pub(super) id: i64,
    pub(super) view_name: String,
}

#[derive(Clone)]
pub(super) struct DatabaseRef {
    pub(super) name: String,
    pub(super) is_main: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TableRef {
    pub(super) database: String,
    pub(super) schema: String,
    pub(super) name: String,
    pub(super) is_view: bool,
}

#[derive(Clone)]
pub(super) struct ColumnRef {
    pub(super) table: TableRef,
    pub(super) name: String,
    pub(super) data_type: String,
}

#[derive(Clone, Default)]
pub(super) struct SchemaNodeMeta {
    pub(super) kind: SchemaNodeKind,
    pub(super) detail: Option<SharedString>,
    pub(super) file: Option<FileRef>,
    pub(super) database: Option<DatabaseRef>,
    pub(super) table: Option<TableRef>,
    pub(super) column: Option<ColumnRef>,
    pub(super) s3_uri: Option<String>,
    pub(super) doc: Option<crate::recents::RecentDocument>,
    pub(super) hint: Option<SharedString>,
    pub(super) tooltip: Option<SharedString>,
}

impl SchemaNodeMeta {
    pub(super) fn new(kind: SchemaNodeKind, detail: Option<SharedString>) -> Self {
        Self {
            kind,
            detail,
            ..Self::default()
        }
    }
}

impl SchemaNodeKind {
    pub(super) fn is_section(self) -> bool {
        matches!(
            self,
            SchemaNodeKind::LocalFilesGroup
                | SchemaNodeKind::DashboardsGroup
                | SchemaNodeKind::S3Status
        )
    }
}
