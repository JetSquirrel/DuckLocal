//! Shared application state entity: connection status, catalog, history,
//! and status-bar data. Views subscribe to this entity for cross-panel refresh.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::{Context, EventEmitter};

use crate::db::{DatabaseTarget, ServerInfo};
use crate::history::HistoryEntry;
use crate::i18n::trf;
use crate::schema::DatabaseInfo;

/// The window moved to another database (or first connected).
#[derive(Clone, Debug)]
pub struct ConnectionChanged;

/// The catalog was re-read: a query or sidebar action may have created,
/// dropped or altered something. Also emitted alongside `ConnectionChanged`.
#[derive(Clone, Debug)]
pub struct CatalogChanged;

#[derive(Clone, Debug)]
pub struct HistoryChanged;

#[derive(Clone, Debug)]
pub struct QueryStatsChanged;

#[derive(Clone, Debug)]
pub struct AttachedFilesChanged;

#[derive(Clone, Debug)]
pub struct S3ConfigChanged;

#[derive(Clone, Debug)]
pub struct OpenStateChanged;

/// The sidebar was hidden or shown. The window re-lays itself out, and the
/// title bar offers the way back.
#[derive(Clone, Debug)]
pub struct SidebarToggled;

/// The recent-documents list gained an entry (a dashboard tab opened). The sidebar rebuilds its document groups on this.
#[derive(Clone, Debug)]
pub struct RecentsChanged;

/// Status-bar summary of the most recent query run.
#[derive(Clone, Debug)]
pub struct QueryStats {
    pub elapsed_ms: u128,
    pub rows: usize,
    pub cols: usize,
}

/// A registered data file plus its cached row count for the sidebar.
#[derive(Clone, Debug)]
pub struct AttachedFileView {
    pub id: i64,
    pub path: String,
    pub view_name: String,
    /// `None` when the count has not been loaded or the query failed.
    pub row_count: Option<i64>,
}

pub struct AppState {
    pub target: Option<DatabaseTarget>,
    pub server: Option<ServerInfo>,
    pub catalog: Vec<DatabaseInfo>,
    /// Shared so a view can hold the list across a `&mut Context` borrow
    /// without copying every entry on each frame.
    pub history: Rc<Vec<HistoryEntry>>,
    pub last_query: Option<QueryStats>,
    /// Last executed query text, for export actions in the results panel.
    pub last_sql: Option<String>,
    /// Where unqualified names resolve, as the last Run left it (a `USE` in
    /// it moves it). `None` until a Run reports it, and after a reconnect,
    /// which starts a fresh session: generated SQL qualifies fully then.
    pub search_path: Option<crate::script::SearchPath>,
    pub attached_files: Vec<AttachedFileView>,
    /// Session-scoped S3 credentials, if configured. Memory only.
    pub s3_config: Option<crate::s3::S3Config>,
    /// Open/attach requests in flight; > 0 while a data source is being opened.
    open_requests: usize,
    /// Set once startup's open request has landed. Until then the panels have
    /// no opinion: their emptiness is "not loaded yet", not "nothing here".
    is_ready: bool,
    /// Whether the sidebar is hidden. Remembered between launches.
    sidebar_collapsed: bool,
    /// Latest desired collapsed state shared with background persistence tasks,
    /// serialized by `sidebar_write_lock` so rapid toggles never persist out of order.
    sidebar_desired: Arc<AtomicBool>,
    sidebar_write_lock: Arc<Mutex<()>>,
}

/// The `settings` key the sidebar's collapsed state lives under.
const SIDEBAR_COLLAPSED: &str = "sidebar_collapsed";

impl EventEmitter<ConnectionChanged> for AppState {}
impl EventEmitter<CatalogChanged> for AppState {}
impl EventEmitter<HistoryChanged> for AppState {}
impl EventEmitter<QueryStatsChanged> for AppState {}
impl EventEmitter<AttachedFilesChanged> for AppState {}
impl EventEmitter<S3ConfigChanged> for AppState {}
impl EventEmitter<OpenStateChanged> for AppState {}
impl EventEmitter<RecentsChanged> for AppState {}
impl EventEmitter<SidebarToggled> for AppState {}

impl AppState {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        // Read once, at construction: the history store is opened before
        // the window, and a store that cannot be read means "shown".
        let sidebar_collapsed = crate::history::get_setting(SIDEBAR_COLLAPSED)
            .ok()
            .flatten()
            .is_some_and(|value| value == "true");
        Self {
            target: None,
            server: None,
            catalog: Vec::new(),
            history: Rc::new(Vec::new()),
            last_query: None,
            last_sql: None,
            search_path: None,
            attached_files: Vec::new(),
            s3_config: None,
            open_requests: 0,
            is_ready: false,
            sidebar_collapsed,
            sidebar_desired: Arc::new(AtomicBool::new(sidebar_collapsed)),
            sidebar_write_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn is_sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }

    /// Hide the sidebar if it is shown, show it if it is hidden, and remember
    /// which off the UI thread without reordering rapid toggles.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        self.sidebar_desired
            .store(self.sidebar_collapsed, Ordering::SeqCst);
        let desired = self.sidebar_desired.clone();
        let write_lock = self.sidebar_write_lock.clone();
        cx.background_executor()
            .spawn(async move {
                let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                let value = if desired.load(Ordering::SeqCst) {
                    "true"
                } else {
                    "false"
                };
                if let Err(e) = crate::history::set_setting(SIDEBAR_COLLAPSED, value) {
                    tracing::warn!("Failed to persist the sidebar state: {e}");
                }
            })
            .detach();
        cx.emit(SidebarToggled);
        cx.notify();
    }

    /// Whether startup's open request has landed. A view that renders "there
    /// is nothing here" has to wait for it, or it shows that state while the
    /// data is still being attached.
    pub fn is_ready(&self) -> bool {
        self.is_ready
    }

    /// Whether anything is open to query: at least one attached file, or a
    /// table or view in the current connection. Drives the workspace's
    /// first-run screen.
    pub fn has_data(&self) -> bool {
        !self.attached_files.is_empty() || self.catalog_has_content()
    }

    /// Whether the catalog shows anything: a table or view anywhere, or a
    /// database attached beside the open one. The open database is always
    /// listed, so an empty catalog is never literally empty.
    pub fn catalog_has_content(&self) -> bool {
        self.catalog.len() > 1 || self.catalog.iter().any(|db| !db.tables.is_empty())
    }

    /// Whether an open/attach request is in flight.
    pub fn is_opening(&self) -> bool {
        self.open_requests > 0
    }

    /// Mark the start of an open/attach request; paired with `end_open`.
    pub fn begin_open(&mut self, cx: &mut Context<Self>) {
        self.open_requests += 1;
        cx.emit(OpenStateChanged);
        cx.notify();
    }

    /// Mark the end of an open/attach request started with `begin_open`.
    pub fn end_open(&mut self, cx: &mut Context<Self>) {
        self.open_requests = self.open_requests.saturating_sub(1);
        cx.emit(OpenStateChanged);
        cx.notify();
    }

    /// Refresh catalog + history from the blocking DB layer.
    /// Call inside `smol::unblock`-spawned tasks' completion on the UI thread
    /// after the blocking load has landed.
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
        // Session-scoped S3 secrets live in the connection, so a new
        // connection starts unconfigured.
        self.s3_config = None;
        self.is_ready = true;
        // Catalog first: ConnectionChanged then re-runs every dashboard and
        // clears the marks CatalogChanged left on the background ones.
        cx.emit(CatalogChanged);
        cx.emit(ConnectionChanged);
        cx.notify();
    }

    pub fn set_attached_files(&mut self, files: Vec<AttachedFileView>, cx: &mut Context<Self>) {
        self.attached_files = files;
        cx.emit(AttachedFilesChanged);
        cx.notify();
    }

    pub fn set_s3_configured(
        &mut self,
        config: Option<crate::s3::S3Config>,
        cx: &mut Context<Self>,
    ) {
        self.s3_config = config;
        cx.emit(S3ConfigChanged);
        cx.notify();
    }

    /// Replace just the catalog (e.g. after a query that may have run DDL).
    pub fn set_catalog(&mut self, catalog: Vec<DatabaseInfo>, cx: &mut Context<Self>) {
        self.catalog = catalog;
        cx.emit(CatalogChanged);
        cx.notify();
    }

    pub fn set_history(&mut self, history: Vec<HistoryEntry>, cx: &mut Context<Self>) {
        self.history = Rc::new(history);
        cx.emit(HistoryChanged);
        cx.notify();
    }

    /// Record where unqualified names now resolve. The status bar shows it,
    /// and it rides on the stats event it is always set beside.
    pub fn set_search_path(
        &mut self,
        search_path: Option<crate::script::SearchPath>,
        cx: &mut Context<Self>,
    ) {
        if self.search_path != search_path {
            self.search_path = search_path;
            cx.emit(QueryStatsChanged);
            cx.notify();
        }
    }

    pub fn set_last_query(&mut self, stats: QueryStats, sql: String, cx: &mut Context<Self>) {
        self.last_query = Some(stats);
        self.last_sql = Some(sql);
        cx.emit(QueryStatsChanged);
        cx.notify();
    }
}

/// Blocking helper: load catalog + history together off the UI thread.
pub fn load_sidebar_data() -> (Vec<DatabaseInfo>, Vec<HistoryEntry>) {
    let catalog = crate::schema::load_catalog().unwrap_or_default();
    let history = crate::history::recent(200).unwrap_or_default();
    (catalog, history)
}

/// Blocking helper: the three panel data sets, reloaded after anything changed
/// the connection or the set of attached files.
pub fn reload_workspace() -> (Vec<DatabaseInfo>, Vec<HistoryEntry>, Vec<AttachedFileView>) {
    let (catalog, history) = load_sidebar_data();
    (catalog, history, load_attached_files())
}

/// Blocking helper: re-attach every registered data file into the current
/// connection, each under the view name it was registered with. Files that no
/// longer exist are skipped (their registration is kept, so they reappear when
/// the file comes back).
pub fn reattach_registered_files() -> Vec<String> {
    reattach_files(&crate::history::attached_files().unwrap_or_default())
}

/// Blocking: attach the database at `path` beside the open one, registering
/// it so every later connection attaches it too. Answers its alias.
pub fn attach_database(path: &str, read_only: bool) -> anyhow::Result<String> {
    let expanded = crate::db::expand_tilde(path.trim());
    // A database that does not exist yet is created by the attach, so it has
    // no canonical path to resolve; it still needs an absolute one, or the
    // registration would mean another file from another working directory.
    let path = crate::sources::canonical_file_path(&expanded)
        .or_else(|_| std::path::absolute(&expanded).map(|p| p.to_string_lossy().into_owned()))?;
    let registered = crate::history::attached_databases().unwrap_or_default();
    let attachment = crate::db::with_connection(|conn| {
        if let Some(alias) = database_at(conn, &path)? {
            anyhow::bail!(trf("error.database_already_attached", &[&alias]));
        }
        // Keep the alias it had, so SQL written against it still runs.
        let alias = match registered.iter().find(|d| d.path == path) {
            Some(known) if !database_named(conn, &known.alias)? => known.alias.clone(),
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

/// Blocking: detach a database and forget its registration, so it does not
/// come back with the next connection.
pub fn detach_database(alias: &str) -> anyhow::Result<()> {
    crate::db::with_connection(|conn| crate::db::detach_database_of(conn, alias))?;
    crate::history::remove_attached_database(alias)?;
    Ok(())
}

/// Blocking: attach every registered database into the current connection.
/// One whose file is gone is skipped quietly and keeps its registration —
/// attaching it would create an empty database in its place — and so is one
/// that is already open, as the main database or otherwise.
pub fn reattach_registered_databases() -> Vec<String> {
    let registered = crate::history::attached_databases().unwrap_or_default();
    let mut problems = Vec::new();
    for database in registered {
        let attached = crate::db::with_connection(|conn| {
            let path = registered_path(&database.path)?;
            if !std::path::Path::new(&path).exists() || database_at(conn, &path)?.is_some() {
                return Ok(());
            }
            if database_named(conn, &database.alias)? {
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

/// The database already open on the file at `path`, if any.
fn database_at(conn: &duckdb::Connection, path: &str) -> anyhow::Result<Option<String>> {
    let canonical = crate::sources::canonical_file_path(path).unwrap_or_else(|_| path.into());
    let mut stmt =
        conn.prepare("SELECT database_name, path FROM duckdb_databases() WHERE path IS NOT NULL")?;
    let found = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .filter_map(|row| row.ok())
        .find(|(_, open)| {
            crate::sources::canonical_file_path(open).unwrap_or_else(|_| open.clone()) == canonical
        })
        .map(|(name, _)| name);
    Ok(found)
}

fn database_named(conn: &duckdb::Connection, alias: &str) -> anyhow::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM duckdb_databases() WHERE lower(database_name) = lower(?1)",
        [alias],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// A registration whose path is relative was recorded against a working
/// directory the current process does not know; re-binding it to today's cwd
/// would silently attach a different file, so it is reported instead.
fn registered_path(path: &str) -> anyhow::Result<String> {
    let expanded = crate::db::expand_tilde(path);
    anyhow::ensure!(
        std::path::Path::new(&expanded).is_absolute(),
        trf("error.relative_attachment", &[path])
    );
    Ok(expanded)
}

fn reattach_files(files: &[crate::history::AttachedFile]) -> Vec<String> {
    let mut problems = Vec::new();
    for file in files {
        match registered_path(&file.path) {
            Ok(path) => {
                let attached = match &file.sheet {
                    Some(sheet) => {
                        crate::db::attach_excel_sheet_as(&path, Some(sheet), &file.view_name)
                    }
                    None => crate::db::attach_data_file_as(&path, &file.view_name),
                };
                // A missing file stays quiet, as documented above; anything
                // else — a name the open database already uses, above all —
                // is the user's to hear about.
                if let Err(e) = attached {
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

/// What one request to open paths produced, for the UI to report and render.
#[derive(Debug, Default)]
pub struct RequestReport {
    /// Paths that could not be resolved, one message each.
    pub problems: Vec<String>,
    /// Views created, in attachment order.
    pub created: Vec<String>,
    /// Files that could not be attached, one message each.
    pub failed: Vec<String>,
    /// Set when the request carried more files than [`crate::sources::MAX_FILES`].
    pub truncated: bool,
}

/// Blocking helper: attach every path, registering the new ones so they come
/// back with the next launch. A file that is already registered is attached
/// under its registered names — a workbook has one registry row per sheet —
/// and keeps its place in the registry rather than being written again on
/// every open.
pub fn attach_data_files(paths: &[String]) -> RequestReport {
    let registered = crate::history::attached_files().unwrap_or_default();
    let mut report = RequestReport::default();
    let mut seen = std::collections::BTreeSet::new();

    for path in paths {
        let path = match crate::sources::canonical_file_path(path) {
            Ok(path) => path,
            Err(e) => {
                report
                    .failed
                    .push(trf("notify.attach.failed", &[&e.to_string()]));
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
                    .and_then(|path| crate::sources::canonical_file_path(&path).ok())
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
                Err(e) => report
                    .failed
                    .push(trf("notify.attach.failed", &[&e.to_string()])),
            }
            continue;
        }

        for file in known {
            let attached = match &file.sheet {
                Some(sheet) => {
                    crate::db::attach_excel_sheet_as(&path, Some(sheet), &file.view_name)
                }
                None => crate::db::attach_data_file_as(&path, &file.view_name),
            };
            match attached {
                Ok(()) => report.created.push(file.view_name.clone()),
                Err(e) => report
                    .failed
                    .push(trf("notify.attach.failed", &[&e.to_string()])),
            }
        }
    }

    report
}

/// The panels' share of a request: everything they redraw, plus its report.
pub struct AttachOutcome {
    pub report: RequestReport,
    pub catalog: Vec<DatabaseInfo>,
    pub history: Vec<HistoryEntry>,
    pub attached: Vec<AttachedFileView>,
}

/// A request that opened a database, replacing the previous connection.
pub struct ConnectOutcome {
    pub target: DatabaseTarget,
    pub server: ServerInfo,
    /// Set when the named database could not be opened and the request fell
    /// back to the in-memory connection.
    pub database_error: Option<String>,
    /// Where unqualified names resolve in the new session.
    pub search_path: Option<crate::script::SearchPath>,
    pub attach: AttachOutcome,
}

/// Blocking result of a request to open paths.
pub enum OpenOutcome {
    /// A database was opened and the registered files were re-attached into it.
    Connected(ConnectOutcome),
    /// Data files were added to the connection that was already open.
    Attached(AttachOutcome),
}

/// Blocking: open whatever `paths` name.
///
/// `connect_default` is true at startup, where the request has to end with a
/// usable connection — with no database among `paths` it opens the in-memory
/// one. In a running app it is false, so a request carrying only data files
/// attaches them to the current connection instead of discarding the tables it
/// already holds.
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

    let mut target = match &sources.database {
        Some(path) => DatabaseTarget::File(path.clone()),
        None => DatabaseTarget::Memory,
    };
    let opened = match &target {
        DatabaseTarget::File(path) => crate::db::open_file(path),
        DatabaseTarget::Memory => crate::db::open_memory(),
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

/// Blocking helper: registered files with row counts resolved against the
/// current connection (`None` when the count query fails).
///
/// This runs on every startup and after every attach, and a count over a
/// CSV or JSON view reads the whole file. So a count is kept, keyed by the
/// file's size and modification time, and only an unchanged file reuses it:
/// attaching a small file next to three 2 GB CSVs no longer re-scans them.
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

/// Per view, not per path: the sheets of one workbook share a path.
fn count_key(view: &str, path: &str) -> String {
    format!("row_count:{view}:{path}")
}

/// Size and modification time, or `None` for a path that is not one file
/// (a glob, a folder): those are counted every time.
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

/// Format a duration for compact display: `184 ms` / `1.36 s`.
pub fn format_duration(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

/// Format a row estimate for compact display: `318K` / `2.4M`.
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
