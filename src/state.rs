//! Shared application state entity (connection, catalog, history, status bar).

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::{Context, EventEmitter};

use crate::db::{DatabaseTarget, ServerInfo};
use crate::history::HistoryEntry;
use crate::i18n::trf;
use crate::schema::DatabaseInfo;

macro_rules! state_events {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Clone, Debug)]
            pub struct $name;
            impl EventEmitter<$name> for AppState {}
        )*
    };
}

state_events!(
    ConnectionChanged,
    CatalogChanged,
    HistoryChanged,
    QueryStatsChanged,
    AttachedFilesChanged,
    S3ConfigChanged,
    OpenStateChanged,
    RecentsChanged,
    SidebarToggled,
);

/// Status-bar summary of the most recent query run.
#[derive(Clone, Debug)]
pub struct QueryStats {
    pub elapsed_ms: u128,
    pub rows: usize,
    pub cols: usize,
}

/// Registered data file plus its cached row count for the sidebar.
#[derive(Clone, Debug)]
pub struct AttachedFileView {
    pub id: i64,
    pub path: String,
    pub view_name: String,
    pub row_count: Option<i64>,
}

#[derive(Default)]
pub struct AppState {
    pub target: Option<DatabaseTarget>,
    pub server: Option<ServerInfo>,
    pub catalog: Vec<DatabaseInfo>,
    /// Shared so views can hold the list across `&mut Context` borrows without cloning.
    pub history: Rc<Vec<HistoryEntry>>,
    pub last_query: Option<QueryStats>,
    pub last_sql: Option<String>,
    /// Current `USE` search path, cleared on reconnect so generated SQL qualifies fully.
    pub search_path: Option<crate::script::SearchPath>,
    pub attached_files: Vec<AttachedFileView>,
    /// Session-scoped S3 credentials (memory only).
    pub s3_config: Option<crate::s3::S3Config>,
    open_requests: usize,
    /// Set once startup's open request has landed so panels distinguish loading from empty.
    is_ready: bool,
    sidebar_collapsed: bool,
    /// Serializes background persistence so rapid toggles never persist out of order.
    sidebar_desired: Arc<AtomicBool>,
    sidebar_write_lock: Arc<Mutex<()>>,
}

const SIDEBAR_COLLAPSED: &str = "sidebar_collapsed";

impl AppState {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        let sidebar_collapsed = crate::history::get_setting(SIDEBAR_COLLAPSED)
            .ok()
            .flatten()
            .is_some_and(|v| v == "true");
        Self {
            sidebar_collapsed,
            sidebar_desired: Arc::new(AtomicBool::new(sidebar_collapsed)),
            ..Self::default()
        }
    }

    fn emit_notify<E: 'static>(event: E, cx: &mut Context<Self>)
    where
        Self: EventEmitter<E>,
    {
        cx.emit(event);
        cx.notify();
    }

    pub fn is_sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }

    /// Toggle sidebar visibility and persist off the UI thread without reordering rapid toggles.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        self.sidebar_desired
            .store(self.sidebar_collapsed, Ordering::SeqCst);
        let (desired, write_lock) = (
            self.sidebar_desired.clone(),
            self.sidebar_write_lock.clone(),
        );
        cx.background_executor()
            .spawn(async move {
                let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                let value = desired.load(Ordering::SeqCst).to_string();
                if let Err(e) = crate::history::set_setting(SIDEBAR_COLLAPSED, &value) {
                    tracing::warn!("Failed to persist the sidebar state: {e}");
                }
            })
            .detach();
        Self::emit_notify(SidebarToggled, cx);
    }

    pub fn is_ready(&self) -> bool {
        self.is_ready
    }

    pub fn has_data(&self) -> bool {
        !self.attached_files.is_empty() || self.catalog_has_content()
    }

    /// True if any table/view exists or a secondary database is attached (the main DB is always listed).
    pub fn catalog_has_content(&self) -> bool {
        self.catalog.len() > 1 || self.catalog.iter().any(|db| !db.tables.is_empty())
    }

    pub fn is_opening(&self) -> bool {
        self.open_requests > 0
    }

    pub fn begin_open(&mut self, cx: &mut Context<Self>) {
        self.open_requests += 1;
        Self::emit_notify(OpenStateChanged, cx);
    }

    pub fn end_open(&mut self, cx: &mut Context<Self>) {
        self.open_requests = self.open_requests.saturating_sub(1);
        Self::emit_notify(OpenStateChanged, cx);
    }

    pub fn set_connection(
        &mut self,
        target: DatabaseTarget,
        server: ServerInfo,
        catalog: Vec<DatabaseInfo>,
        cx: &mut Context<Self>,
    ) {
        self.target = Some(target);
        self.server = Some(server);
        self.catalog = catalog;
        self.search_path = None;
        // Session-scoped S3 secrets live on the connection.
        self.s3_config = None;
        self.is_ready = true;
        // Emit CatalogChanged first so ConnectionChanged re-runs dashboards and clears stale marks.
        cx.emit(CatalogChanged);
        Self::emit_notify(ConnectionChanged, cx);
    }

    pub fn set_attached_files(&mut self, files: Vec<AttachedFileView>, cx: &mut Context<Self>) {
        self.attached_files = files;
        Self::emit_notify(AttachedFilesChanged, cx);
    }

    pub fn set_s3_configured(
        &mut self,
        config: Option<crate::s3::S3Config>,
        cx: &mut Context<Self>,
    ) {
        self.s3_config = config;
        Self::emit_notify(S3ConfigChanged, cx);
    }

    pub fn set_catalog(&mut self, catalog: Vec<DatabaseInfo>, cx: &mut Context<Self>) {
        self.catalog = catalog;
        Self::emit_notify(CatalogChanged, cx);
    }

    pub fn set_history(&mut self, history: Vec<HistoryEntry>, cx: &mut Context<Self>) {
        self.history = Rc::new(history);
        Self::emit_notify(HistoryChanged, cx);
    }

    pub fn set_search_path(
        &mut self,
        search_path: Option<crate::script::SearchPath>,
        cx: &mut Context<Self>,
    ) {
        if self.search_path != search_path {
            self.search_path = search_path;
            Self::emit_notify(QueryStatsChanged, cx);
        }
    }

    pub fn set_last_query(&mut self, stats: QueryStats, sql: String, cx: &mut Context<Self>) {
        self.last_query = Some(stats);
        self.last_sql = Some(sql);
        Self::emit_notify(QueryStatsChanged, cx);
    }
}

pub fn load_sidebar_data() -> (Vec<DatabaseInfo>, Vec<HistoryEntry>) {
    (
        crate::schema::load_catalog().unwrap_or_default(),
        crate::history::recent(200).unwrap_or_default(),
    )
}

pub fn reload_workspace() -> (Vec<DatabaseInfo>, Vec<HistoryEntry>, Vec<AttachedFileView>) {
    let (catalog, history) = load_sidebar_data();
    (catalog, history, load_attached_files())
}

/// Re-attach registered data files; missing files are skipped without dropping their registration.
pub fn reattach_registered_files() -> Vec<String> {
    reattach_files(&crate::history::attached_files().unwrap_or_default())
}

/// Attach a database beside the open one and persist its registration; returns its alias.
pub fn attach_database(path: &str, read_only: bool) -> anyhow::Result<String> {
    let expanded = crate::db::expand_tilde(path.trim());
    // Uncreated databases have no canonical path yet; resolve to absolute so registration is cwd-independent.
    let path = crate::sources::canonical_file_path(&expanded)
        .or_else(|_| std::path::absolute(&expanded).map(|p| p.to_string_lossy().into_owned()))?;
    let registered = crate::history::attached_databases().unwrap_or_default();
    let attachment = crate::db::with_connection(|conn| {
        let open = open_databases(conn)?;
        if let Some(alias) = database_at(&open, &path) {
            anyhow::bail!(trf("error.database_already_attached", &[&alias]));
        }
        // Keep a previously registered alias so existing SQL continues to work.
        let alias = match registered.iter().find(|d| d.path == path) {
            Some(known) if !database_named(&open, &known.alias) => known.alias.clone(),
            _ => {
                let reserved: Vec<String> = registered
                    .iter()
                    .filter(|d| d.path != path)
                    .map(|d| d.alias.clone())
                    .collect();
                crate::db::database_alias_of(conn, &path, &reserved)?
            }
        };
        let attachment = crate::db::DatabaseAttachment {
            path: path.clone(),
            alias,
            read_only,
        };
        crate::db::attach_database_of(conn, &attachment)?;
        Ok(attachment)
    })?;
    crate::history::register_attached_database(&crate::history::AttachedDatabase {
        path: attachment.path,
        alias: attachment.alias.clone(),
        read_only: attachment.read_only,
    })?;
    Ok(attachment.alias)
}

pub fn detach_database(alias: &str) -> anyhow::Result<()> {
    crate::db::with_connection(|conn| crate::db::detach_database_of(conn, alias))?;
    crate::history::remove_attached_database(alias)?;
    Ok(())
}

/// Re-attach registered databases; skips missing files (to avoid creating empty DBs) and already-open ones.
pub fn reattach_registered_databases() -> Vec<String> {
    let mut problems = Vec::new();
    for database in crate::history::attached_databases().unwrap_or_default() {
        let attached = crate::db::with_connection(|conn| {
            let path = registered_path(&database.path)?;
            let open = open_databases(conn)?;
            if !std::path::Path::new(&path).exists() || database_at(&open, &path).is_some() {
                return Ok(());
            }
            if database_named(&open, &database.alias) {
                anyhow::bail!(trf(
                    "error.database_alias_taken",
                    &[&database.path, &database.alias]
                ));
            }
            crate::db::attach_database_of(
                conn,
                &crate::db::DatabaseAttachment {
                    path,
                    alias: database.alias.clone(),
                    read_only: database.read_only,
                },
            )
        });
        if let Err(e) = attached {
            problems.push(e.to_string());
        }
    }
    problems
}

fn open_databases(conn: &duckdb::Connection) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let mut stmt = conn.prepare("SELECT database_name, path FROM duckdb_databases()")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .filter_map(Result::ok)
        .collect())
}

fn database_at(open: &[(String, Option<String>)], path: &str) -> Option<String> {
    let canonical = crate::sources::canonical_file_path(path).unwrap_or_else(|_| path.into());
    open.iter()
        .find(|(_, p)| {
            p.as_deref().is_some_and(|p| {
                crate::sources::canonical_file_path(p).unwrap_or_else(|_| p.into()) == canonical
            })
        })
        .map(|(name, _)| name.clone())
}

fn database_named(open: &[(String, Option<String>)], alias: &str) -> bool {
    let lower = alias.to_lowercase();
    open.iter().any(|(name, _)| name.to_lowercase() == lower)
}

/// Reject legacy relative paths rather than silently binding them to the current cwd.
fn registered_path(path: &str) -> anyhow::Result<String> {
    let expanded = crate::db::expand_tilde(path);
    anyhow::ensure!(
        std::path::Path::new(&expanded).is_absolute(),
        trf("error.relative_attachment", &[path])
    );
    Ok(expanded)
}

fn attach_registered_file(path: &str, file: &crate::history::AttachedFile) -> anyhow::Result<()> {
    match &file.sheet {
        Some(sheet) => crate::db::attach_excel_sheet_as(path, Some(sheet), &file.view_name),
        None => crate::db::attach_data_file_as(path, &file.view_name),
    }
}

fn reattach_files(files: &[crate::history::AttachedFile]) -> Vec<String> {
    let mut problems = Vec::new();
    for file in files {
        match registered_path(&file.path) {
            Ok(path) => {
                // Missing files stay quiet; real errors (e.g. view name collision) are reported.
                if let Err(e) = attach_registered_file(&path, file) {
                    if std::path::Path::new(&path).exists() {
                        problems.push(e.to_string());
                    }
                }
            }
            Err(e) => problems.push(e.to_string()),
        }
    }
    problems
}

#[derive(Debug, Default)]
pub struct RequestReport {
    pub problems: Vec<String>,
    pub created: Vec<String>,
    pub failed: Vec<String>,
    pub truncated: bool,
}

/// Attach data files, registering new ones and reusing registered names for known files/workbooks.
pub fn attach_data_files(paths: &[String]) -> RequestReport {
    let registered = crate::history::attached_files().unwrap_or_default();
    let mut report = RequestReport::default();
    let mut seen = std::collections::BTreeSet::new();
    let push_err = |report: &mut RequestReport, e: &dyn std::fmt::Display| {
        report
            .failed
            .push(trf("notify.attach.failed", &[&e.to_string()]));
    };

    for path in paths {
        let path = match crate::sources::canonical_file_path(path) {
            Ok(path) => path,
            Err(e) => {
                push_err(&mut report, &e);
                continue;
            }
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let known: Vec<_> = registered
            .iter()
            .filter(|file| {
                registered_path(&file.path)
                    .ok()
                    .and_then(|p| crate::sources::canonical_file_path(&p).ok())
                    .as_ref()
                    == Some(&path)
            })
            .collect();

        if known.is_empty() {
            match crate::db::attach_data_file(&path) {
                Ok(pairs) => {
                    if let Some(kind) = crate::db::data_file_kind(&path) {
                        crate::history::register_attached_sheets(&path, kind, &pairs).ok();
                    }
                    report
                        .created
                        .extend(pairs.into_iter().map(|(_, name)| name));
                }
                Err(e) => push_err(&mut report, &e),
            }
            continue;
        }

        for file in known {
            match attach_registered_file(&path, file) {
                Ok(()) => report.created.push(file.view_name.clone()),
                Err(e) => push_err(&mut report, &e),
            }
        }
    }

    report
}

pub struct AttachOutcome {
    pub report: RequestReport,
    pub catalog: Vec<DatabaseInfo>,
    pub history: Vec<HistoryEntry>,
    pub attached: Vec<AttachedFileView>,
}

pub struct ConnectOutcome {
    pub target: DatabaseTarget,
    pub server: ServerInfo,
    pub database_error: Option<String>,
    pub search_path: Option<crate::script::SearchPath>,
    pub attach: AttachOutcome,
}

pub enum OpenOutcome {
    Connected(ConnectOutcome),
    Attached(AttachOutcome),
}

/// Open `paths`; when `connect_default` is true (startup), falls back to in-memory if no DB is given or open fails.
pub fn open_request(paths: &[String], connect_default: bool) -> anyhow::Result<OpenOutcome> {
    open_sources(crate::sources::resolve(paths), connect_default)
}

pub fn open_dialog_path(path: &str) -> anyhow::Result<OpenOutcome> {
    open_sources(crate::sources::resolve_dialog_path(path), false)
}

fn open_sources(
    sources: crate::sources::Sources,
    connect_default: bool,
) -> anyhow::Result<OpenOutcome> {
    if sources.database.is_none() && !connect_default {
        return Ok(OpenOutcome::Attached(attach_outcome(&sources)));
    }

    let (mut target, opened) = match &sources.database {
        Some(path) => (
            DatabaseTarget::File(path.clone()),
            crate::db::open_file(path),
        ),
        None => (DatabaseTarget::Memory, crate::db::open_memory()),
    };
    let database_error = match opened {
        Ok(()) => None,
        Err(e) if connect_default => {
            crate::db::open_memory()?;
            target = DatabaseTarget::Memory;
            Some(e.to_string())
        }
        Err(e) => return Err(e),
    };

    let mut problems = reattach_registered_databases();
    problems.extend(reattach_registered_files());
    let server = crate::db::server_info()?;
    let mut attach = attach_outcome(&sources);
    attach.report.problems.extend(problems);
    let search_path =
        crate::db::with_connection(|conn| Ok(crate::script::search_path_of(conn))).unwrap_or(None);
    Ok(OpenOutcome::Connected(ConnectOutcome {
        target,
        server,
        database_error,
        search_path,
        attach,
    }))
}

fn attach_outcome(sources: &crate::sources::Sources) -> AttachOutcome {
    let report = attach_data_files(&sources.files);
    let (catalog, history, attached) = reload_workspace();
    AttachOutcome {
        report: RequestReport {
            problems: sources.problems.clone(),
            truncated: sources.truncated,
            ..report
        },
        catalog,
        history,
        attached,
    }
}

/// Registered files with row counts cached by `(size, mtime)` to avoid re-scanning unchanged files.
pub fn load_attached_files() -> Vec<AttachedFileView> {
    crate::history::attached_files()
        .unwrap_or_default()
        .into_iter()
        .map(|file| {
            let row_count = registered_path(&file.path)
                .and_then(|path| {
                    let stamp = file_stamp(&path);
                    if let Some(count) = stamp
                        .as_deref()
                        .and_then(|s| cached_count(&file.view_name, &path, s))
                    {
                        return Ok(count);
                    }
                    let count = crate::db::with_connection(|conn| {
                        let quoted = file.view_name.replace('"', "\"\"");
                        conn.query_row(&format!("SELECT count(*) FROM \"{quoted}\""), [], |r| {
                            r.get::<_, i64>(0)
                        })
                        .map_err(Into::into)
                    })?;
                    if let Some(stamp) = stamp {
                        let _ = crate::history::set_setting(
                            &count_key(&file.view_name, &path),
                            &format!("{stamp}|{count}"),
                        );
                    }
                    Ok(count)
                })
                .ok();
            AttachedFileView {
                id: file.id,
                path: file.path,
                view_name: file.view_name,
                row_count,
            }
        })
        .collect()
}

/// Keyed per view because sheets of one workbook share a path.
fn count_key(view: &str, path: &str) -> String {
    format!("row_count:{view}:{path}")
}

/// File `(size, mtime)` stamp; `None` for non-regular paths (globs/folders), which are always recounted.
fn file_stamp(path: &str) -> Option<String> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{modified}", meta.len()))
}

fn cached_count(view: &str, path: &str, stamp: &str) -> Option<i64> {
    let stored = crate::history::get_setting(&count_key(view, path)).ok()??;
    let (stored_stamp, count) = stored.rsplit_once('|')?;
    (stored_stamp == stamp).then(|| count.parse().ok())?
}

pub fn format_duration(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

pub fn format_rows(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, body: &str) -> String {
        let dir = std::env::temp_dir().join("ducklocal_open_request_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path.to_string_lossy().to_string()
    }

    fn catalog_names(catalog: &[DatabaseInfo]) -> Vec<String> {
        catalog
            .iter()
            .flat_map(|database| database.tables.iter().map(|table| table.name.clone()))
            .collect()
    }

    #[test]
    fn an_attached_database_comes_back_with_every_connection_until_detached() {
        let _guard = crate::db::connection_guard();
        crate::history::with_test_history(|| {
            let dir = std::env::temp_dir().join("ducklocal_state_attach_db");
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            let logs = dir.join("logs.duckdb").to_string_lossy().to_string();
            let base = dir.join("base.duckdb").to_string_lossy().to_string();

            crate::db::open_memory().unwrap();
            // A path that does not exist yet becomes a new database.
            let alias = attach_database(&logs, false).unwrap();
            assert_eq!(alias, "logs");
            crate::db::with_connection(|conn| {
                conn.execute_batch("CREATE TABLE logs.events AS SELECT 1 AS id")?;
                Ok(())
            })
            .unwrap();
            // Twice is refused, not attached under a second name.
            assert!(attach_database(&logs, false).is_err());

            // Another main database: the attachment follows it, read-only
            // or not as it was registered.
            crate::db::open_file(&base).unwrap();
            assert!(reattach_registered_databases().is_empty());
            let catalog = crate::schema::load_catalog().unwrap();
            let names: Vec<&str> = catalog.iter().map(|d| d.name.as_str()).collect();
            assert_eq!(names, ["base", "logs"]);
            assert_eq!(catalog[1].tables[0].name, "events");
            assert!(!catalog[1].read_only);

            // Opening the attached file as the main database does not try to
            // attach it a second time.
            crate::db::with_connection(|conn| {
                conn.query_row("SELECT count(*) FROM logs.events", [], |row| {
                    row.get::<_, i64>(0)
                })?;
                Ok(())
            })
            .unwrap();
            crate::db::open_file(&logs).unwrap();
            assert!(reattach_registered_databases().is_empty());

            crate::db::open_memory().unwrap();
            assert!(reattach_registered_databases().is_empty());
            detach_database("logs").unwrap();
            assert!(crate::history::attached_databases().unwrap().is_empty());
            crate::db::open_memory().unwrap();
            assert!(reattach_registered_databases().is_empty());
            assert_eq!(crate::schema::load_catalog().unwrap().len(), 1);
            std::fs::remove_dir_all(&dir).ok();
        });
    }

    #[test]
    fn a_workbook_registers_every_sheet_and_restores_them() {
        let _guard = crate::db::connection_guard();
        crate::history::with_test_history(|| {
            let path = std::env::temp_dir().join("ducklocal_state_workbook.xlsx");
            std::fs::remove_file(&path).ok();
            let mut book = rust_xlsxwriter::Workbook::new();
            let orders = book.add_worksheet().set_name("Orders").unwrap();
            orders.write_string(0, 0, "n").unwrap();
            orders.write_number(1, 0, 7).unwrap();
            let extra = book.add_worksheet().set_name("Meta").unwrap();
            extra.write_string(0, 0, "key").unwrap();
            extra.write_string(1, 0, "v").unwrap();
            book.save(&path).unwrap();
            let path = path.to_string_lossy().to_string();

            crate::db::open_memory().unwrap();
            let report = attach_data_files(std::slice::from_ref(&path));
            assert_eq!(
                report.created,
                ["ducklocal_state_workbook", "ducklocal_state_workbook_Meta"]
            );
            assert!(report.failed.is_empty());

            let registered = crate::history::attached_files().unwrap();
            assert_eq!(registered.len(), 2);
            assert_eq!(registered[0].sheet.as_deref(), Some("Orders"));
            assert_eq!(registered[1].sheet.as_deref(), Some("Meta"));

            // A repeated open re-attaches under the registered names and does
            // not write the registry again.
            let repeated = attach_data_files(std::slice::from_ref(&path));
            assert_eq!(repeated.created, report.created);
            assert_eq!(crate::history::attached_files().unwrap().len(), 2);

            // A fresh connection restores both sheets from the registry.
            crate::db::open_memory().unwrap();
            assert!(reattach_registered_files().is_empty());
            let n: i64 = crate::db::with_connection(|conn| {
                conn.query_row(
                    "SELECT (SELECT n FROM ducklocal_state_workbook) +
                            (SELECT length(key) FROM ducklocal_state_workbook_Meta)",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
            assert_eq!(n, 8);
            crate::db::close().unwrap();
            std::fs::remove_file(&path).ok();
        });
    }

    #[test]
    fn row_counts_are_reused_until_the_file_changes() {
        let _guard = crate::db::connection_guard();
        crate::history::with_test_history(|| {
            let path =
                std::env::temp_dir().join(format!("ducklocal_count_{}.csv", std::process::id()));
            std::fs::write(&path, "n\n1\n2\n3\n").unwrap();
            let path = path.to_string_lossy().to_string();
            crate::db::open_memory().unwrap();
            attach_data_files(std::slice::from_ref(&path));
            let count = || load_attached_files()[0].row_count;
            assert_eq!(count(), Some(3));

            // Unchanged file: the stored count is used, not a new scan. A
            // doctored entry with the same stamp proves which one answered.
            let registered = &crate::history::attached_files().unwrap()[0];
            let stamp = file_stamp(&registered.path).unwrap();
            let key = count_key(&registered.view_name, &registered.path);
            crate::history::set_setting(&key, &format!("{stamp}|42")).unwrap();
            assert_eq!(count(), Some(42));

            // A changed file is counted again.
            std::fs::write(&path, "n\n1\n2\n3\n4\n").unwrap();
            assert_eq!(count(), Some(4));

            crate::db::close().unwrap();
            std::fs::remove_file(&path).ok();
        });
    }

    #[test]
    fn relative_attachments_are_registered_absolutely_and_restored() {
        let _guard = crate::db::connection_guard();
        if let Ok(path) = std::env::var("DUCKLOCAL_TEST_RESTORE_PATH") {
            crate::history::with_test_history(|| {
                crate::history::register_attached_file(&path, "restored", "csv").unwrap();
                let OpenOutcome::Connected(connected) = open_request(&[], true).unwrap() else {
                    panic!("startup must connect");
                };
                assert!(connected.attach.report.problems.is_empty());
                let n: i64 = crate::db::with_connection(|conn| {
                    conn.query_row("SELECT n FROM restored", [], |r| r.get(0))
                        .map_err(Into::into)
                })
                .unwrap();
                assert_eq!(n, 42);
                crate::db::close().unwrap();
            });
            return;
        }
        crate::history::with_test_history(|| {
            let relative = format!("target/attachment-{}.csv", std::process::id());
            std::fs::create_dir_all("target").unwrap();
            std::fs::write(&relative, "n\n42\n").unwrap();
            let absolute = crate::sources::canonical_file_path(&relative).unwrap();
            crate::db::open_memory().unwrap();

            let report = attach_data_files(&[relative.clone(), absolute.clone()]);
            assert_eq!(report.created.len(), 1);
            assert!(report.failed.is_empty());
            let registered = crate::history::attached_files().unwrap();
            assert_eq!(registered.len(), 1);
            assert_eq!(registered[0].path, absolute);
            let repeated = attach_data_files(&[format!("./{relative}")]);
            assert_eq!(repeated.created, report.created);
            assert_eq!(
                crate::history::attached_files().unwrap()[0].id,
                registered[0].id
            );
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "state::tests::relative_attachments_are_registered_absolutely_and_restored",
                ])
                .current_dir("target")
                .env("DUCKLOCAL_TEST_RESTORE_PATH", &registered[0].path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );

            crate::db::open_memory().unwrap();
            assert!(reattach_registered_files().is_empty());
            let quoted = registered[0].view_name.replace('"', "\"\"");
            let n: i64 = crate::db::with_connection(|conn| {
                conn.query_row(&format!("SELECT n FROM \"{quoted}\""), [], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
            assert_eq!(n, 42);
            crate::db::close().unwrap();
            std::fs::remove_file(relative).unwrap();
        });
    }

    #[test]
    fn legacy_relative_attachments_are_unresolved_even_if_the_path_exists() {
        let _guard = crate::db::connection_guard();
        crate::history::with_test_history(|| {
            let relative = format!("target/legacy-{}.csv", std::process::id());
            std::fs::create_dir_all("target").unwrap();
            std::fs::write(&relative, "n\n99\n").unwrap();
            crate::history::register_attached_file(&relative, "legacy", "csv").unwrap();

            let OpenOutcome::Connected(connected) = open_request(&[], true).unwrap() else {
                panic!("startup must connect");
            };
            assert_eq!(connected.attach.report.problems.len(), 1);
            assert!(connected.attach.report.problems[0].contains(&relative));
            assert!(!catalog_names(&connected.attach.catalog).contains(&"legacy".into()));
            assert_eq!(connected.attach.attached.len(), 1);
            assert_eq!(connected.attach.attached[0].row_count, None);
            crate::db::close().unwrap();
            std::fs::remove_file(relative).unwrap();
        });
    }

    #[test]
    fn explicit_dialog_path_creates_database_and_parent_directories() {
        let _guard = crate::db::connection_guard();
        let root =
            std::path::Path::new("target").join(format!("dialog-create-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let database = root.join("nested/created.duckdb");
        let path = database.to_str().unwrap();
        crate::db::open_memory().unwrap();
        let OpenOutcome::Attached(attach) = open_request(&[path.into()], false).unwrap() else {
            panic!("ordinary missing paths must not create databases");
        };
        assert_eq!(attach.report.problems.len(), 1);
        assert!(!database.exists());

        let OpenOutcome::Connected(connected) = open_dialog_path(path).unwrap() else {
            panic!("the explicit dialog path must create a database");
        };
        assert_eq!(connected.target, DatabaseTarget::File(path.into()));
        assert!(connected.database_error.is_none());
        crate::db::with_connection(|conn| {
            conn.execute_batch("CREATE TABLE created AS SELECT 7 AS n")
                .map_err(Into::into)
        })
        .unwrap();
        crate::db::close().unwrap();
        let conn = duckdb::Connection::open(&database).unwrap();
        assert_eq!(
            conn.query_row("SELECT n FROM created", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            7
        );
        drop(conn);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_data_file_joins_the_connection_without_replacing_it() {
        let _guard = crate::db::connection_guard();
        crate::db::open_memory().unwrap();
        crate::db::with_connection(|conn| {
            conn.execute_batch("CREATE TABLE keep(n INTEGER)")
                .map_err(Into::into)
        })
        .unwrap();
        let csv = scratch("open_request_events.csv", "city,amount\n北京,10\n上海,20\n");

        let outcome = open_request(&[csv], false).unwrap();

        let OpenOutcome::Attached(attach) = outcome else {
            panic!("a data file must not replace the connection");
        };
        assert_eq!(attach.report.created, ["open_request_events"]);
        assert!(attach.report.failed.is_empty());
        assert!(attach.report.problems.is_empty());

        let names = catalog_names(&attach.catalog);
        assert!(names.contains(&"keep".to_string()), "{names:?}");
        assert!(
            names.contains(&"open_request_events".to_string()),
            "{names:?}"
        );

        let total: i64 = crate::db::with_connection(|conn| {
            conn.query_row("SELECT sum(amount) FROM open_request_events", [], |r| {
                r.get(0)
            })
            .map_err(Into::into)
        })
        .unwrap();
        assert_eq!(total, 30);
        crate::db::close().unwrap();
    }

    /// Create a real, seeded database file and return its path.
    fn scratch_database() -> String {
        let path =
            std::path::Path::new(&scratch("open_request_warehouse.duckdb", "")).to_path_buf();
        std::fs::remove_file(&path).ok();
        duckdb::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE seeded(n INTEGER)")
            .unwrap();
        path.to_string_lossy().to_string()
    }

    #[test]
    fn a_database_path_replaces_the_connection() {
        let _guard = crate::db::connection_guard();
        crate::db::open_memory().unwrap();
        let database = scratch_database();
        let requested = [database.clone()];

        let outcome = open_request(&requested, false).unwrap();

        let OpenOutcome::Connected(connected) = outcome else {
            panic!("a database path must replace the connection");
        };
        assert_eq!(connected.target, DatabaseTarget::File(database));
        assert!(connected.database_error.is_none());
        let names = catalog_names(&connected.attach.catalog);
        assert!(names.contains(&"seeded".to_string()), "{names:?}");
        crate::db::close().unwrap();
    }

    #[test]
    fn an_unopenable_database_preserves_the_interactive_connection() {
        let _guard = crate::db::connection_guard();
        crate::db::open_memory().unwrap();
        crate::db::with_connection(|conn| {
            conn.execute_batch("CREATE TABLE keep AS SELECT 42 AS n")
                .map_err(Into::into)
        })
        .unwrap();
        let broken = scratch("open_request_broken_interactive.duckdb", "not a database");

        assert!(open_request(&[broken], false).is_err());

        let n: i64 = crate::db::with_connection(|conn| {
            conn.query_row("SELECT n FROM keep", [], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();
        assert_eq!(n, 42);
        crate::db::close().unwrap();
    }

    #[test]
    fn an_unopenable_database_falls_back_to_memory_at_startup() {
        let _guard = crate::db::connection_guard();
        crate::db::close().unwrap();
        let broken = scratch("open_request_broken.duckdb", "this is not a duckdb file");

        let outcome = open_request(&[broken], true).unwrap();

        let OpenOutcome::Connected(connected) = outcome else {
            panic!("a database path must replace the connection");
        };
        assert!(connected.database_error.is_some());
        assert_eq!(connected.target, DatabaseTarget::Memory);
        assert!(crate::db::is_connected());
        crate::db::close().unwrap();
    }
}
