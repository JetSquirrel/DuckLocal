//! Left sidebar: Schema / 指标 / 查询历史 / 扩展 tabs. The schema page renders the
//! catalog as a tree (数据库 → schema → 表/视图 → 列); the metrics page builds a
//! request to a semantic model from ticked boxes; the history page lists
//! recent queries and refills the active editor on click; the extensions
//! page lists DuckDB's extensions and installs, loads or updates them.
//!
//! ```text
//! src/workspace/ui/sidebar/model.rs    what each tree row is and can act on
//! src/workspace/ui/sidebar/sql.rs      generated SELECT/ALTER statements (pure, tested)
//! src/workspace/ui/sidebar/s3.rs       the lazy S3 browse tree and its async loads
//! src/workspace/ui/sidebar/tree.rs     catalog + files + S3, as TreeItems
//! src/workspace/ui/sidebar/actions.rs  refresh, remove-file, alter-type actions
//! src/workspace/ui/sidebar/selection.rs  files picked together, columns ticked
//! src/workspace/ui/sidebar/extensions.rs  the 扩展 page
//! src/workspace/ui/sidebar/metrics.rs  the 指标 page: metrics, fields and a condition, ticked
//! ```

mod actions;
mod extensions;
#[cfg(test)]
mod metrics;
#[cfg(not(test))]
mod metrics {
    use std::path::PathBuf;

    use gpui_kit::{div, AnyElement, Context, IntoElement, Window};

    use super::Sidebar;

    /// Where the model and the definitions of its datasets come from.
    #[allow(dead_code)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct ModelSource {
        pub(super) model: PathBuf,
        pub(super) views: Option<PathBuf>,
    }

    /// Placeholder when the Metrics tab is hidden (`!METRICS_SHOWN`): holds no
    /// `InputState` or `InputEvent` subscription.
    pub(super) struct MetricsPage;

    impl MetricsPage {
        pub(super) fn is_loading(&self) -> bool {
            false
        }

        pub(super) fn has_source(&self) -> bool {
            false
        }
    }

    impl Sidebar {
        pub(super) fn ensure_metrics_model(&mut self, _cx: &mut Context<Self>) {}
        pub(super) fn select_metrics_model(
            &mut self,
            _source: ModelSource,
            _cx: &mut Context<Self>,
        ) {
        }
        pub(super) fn pick_metrics_model(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        }
        pub(super) fn load_metrics_model(&mut self, _cx: &mut Context<Self>) {}
        pub(super) fn render_metrics(&mut self, _cx: &mut Context<Self>) -> AnyElement {
            div().into_any_element()
        }
    }
}
mod model;
mod s3;
mod selection;
mod sql;
mod tree;

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::tree::{tree, TreeEvent, TreeItem, TreeState};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf, Language};
use crate::storage::history::HistoryEntry;
use crate::workspace::recents::{RecentDocument, RecentKind};
use crate::workspace::semantic::ModelEntry;
use crate::workspace::state::{
    format_rows, AppState, AttachedFilesChanged, CatalogChanged, ConnectionChanged, HistoryChanged,
    RecentsChanged, S3ConfigChanged, S3ObjectAdded,
};
use crate::workspace::ui::workspace::TabKind;
use crate::workspace::ui::workspace::Workspace;

use self::extensions::ExtensionList;
use self::metrics::MetricsPage;
use self::model::{ColumnRef, MetricRef};
use self::model::{SchemaNodeKind, SchemaNodeMeta};
use self::s3::S3Browse;
use self::selection::{ColumnPick, FileSelection};
use self::sql::{
    overview_sql, select_column_sql, select_columns_sql, select_s3_file_sql, select_star_sql,
    table_info_text,
};
use self::tree::{build_tree_items, filter_tree};

/// What the sidebar shows: the tree, or one of the pages its header's
/// buttons open in its place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Schema,
    Metrics,
    History,
    Extensions,
}

/// The Metrics page's button is hidden from the window until its design
/// settles; the tests keep driving it, so the code stays working while it is
/// out of sight.
const METRICS_SHOWN: bool = cfg!(test);

/// A child's indent, in rems: an xsmall icon and the gap after it, so a
/// child's icon stands under its parent's name and the levels read at once.
const INDENT_PER_DEPTH: f32 = 1.25;

pub struct Sidebar {
    state: Entity<AppState>,
    workspace: Entity<Workspace>,
    tab: SidebarTab,
    tree_state: Entity<TreeState>,
    /// Unfiltered tree items cached between data updates so typing in the
    /// search box only re-filters without rebuilding from the catalog.
    unfiltered_items: Vec<TreeItem>,
    /// Set when a deferred tree rebuild is already queued for this cycle.
    tree_dirty: bool,
    node_meta: Rc<HashMap<SharedString, SchemaNodeMeta>>,
    /// S3 browse tree, present while S3 is configured.
    s3_browse: Option<S3Browse>,
    /// Recently opened dashboards and notebooks, shown as clickable groups.
    recents: Rc<Vec<RecentDocument>>,
    /// The semantic models beside those dashboards, read off the UI thread
    /// whenever the list changes.
    models: Rc<Vec<ModelEntry>>,
    /// Whether a metric's SQL is run once it is in the editor. Tests turn it
    /// off: running goes through the query thread, which they do not drive.
    run_metrics: bool,
    /// A schema reload is in flight; the refresh button shows loading and
    /// repeat clicks are ignored until it finishes.
    refreshing_schema: bool,
    /// Local files picked together with Shift or Cmd+click, for one remove.
    file_selection: FileSelection,
    /// Columns ticked in the tree, which the editor selects.
    column_pick: ColumnPick,
    /// Narrows the schema tree to rows whose name holds the text.
    search: Entity<InputState>,
    extensions: ExtensionList,
    /// The extensions loaded on every new connection, read with the list.
    extensions_at_launch: std::collections::BTreeSet<String>,
    /// The extension an install, load or update is running for; every
    /// extension button waits while one is.
    extension_busy: Option<String>,
    /// A community extension's name, to install one the page doesn't list.
    community_name: Entity<InputState>,
    /// The 指标 page: the model chosen there and the request being ticked.
    metrics: MetricsPage,
    /// The language the tree's group labels were built in. Nothing notifies
    /// on a language switch beyond `cx.refresh_windows()`, so render compares
    /// and rebuilds the tree when it no longer matches.
    tree_language: Language,
    _subscriptions: Vec<Subscription>,
}

fn history_time(started_at: &str, today: &str) -> String {
    match started_at.split_once(' ') {
        Some((date, clock)) if date == today => clock.to_string(),
        Some((date, clock)) if date.len() >= 10 => match date.get(5..) {
            Some(short) => format!("{short} {}", clock.get(..5).unwrap_or(clock)),
            None => started_at.to_owned(),
        },
        _ => started_at.to_owned(),
    }
}

impl Sidebar {
    pub fn new(
        state: Entity<AppState>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("sidebar.search.placeholder")));
        let community_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("sidebar.extensions.community_placeholder"))
        });
        #[cfg(test)]
        let metrics_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("sidebar.builder.where.placeholder"))
        });
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut subscriptions = vec![
            cx.subscribe_in(
                &community_name,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.install_typed_extension(window, cx);
                    }
                },
            ),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_tree_filter(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&state, |this, _, _: &CatalogChanged, cx| {
                // A new connection also emits CatalogChanged; only drop the
                // browse tree when S3 actually became unconfigured.
                if this.state.read(cx).s3_config.is_none() {
                    this.s3_browse = None;
                }
                this.schedule_tree_rebuild(cx);
            }),
            cx.subscribe(&state, |_, _, _: &HistoryChanged, cx| cx.notify()),
            // Another database is another engine instance, with its own
            // loaded set.
            cx.subscribe(&state, |this, _, _: &ConnectionChanged, cx| {
                this.extensions = ExtensionList::NotLoaded;
                if this.tab == SidebarTab::Extensions {
                    this.reload_extensions(cx);
                }
            }),
            cx.subscribe(&state, |this, _, _: &AttachedFilesChanged, cx| {
                this.reload_models(cx);
                this.schedule_tree_rebuild(cx);
            }),
            cx.subscribe(&state, |this, _, _: &RecentsChanged, cx| {
                this.recents = Rc::new(crate::workspace::recents::list());
                this.reload_models(cx);
                this.schedule_tree_rebuild(cx);
            }),
            cx.subscribe(&state, |this, _, _: &S3ConfigChanged, cx| {
                this.s3_browse = this
                    .state
                    .read(cx)
                    .s3_config
                    .as_ref()
                    .map(|_| S3Browse::default());
                this.schedule_tree_rebuild(cx);
            }),
            cx.subscribe(&state, |this, _, S3ObjectAdded(uri), cx| {
                this.relist_s3_folder_of(uri, cx);
            }),
            cx.subscribe(&tree_state, |this, _, event: &TreeEvent, cx| {
                this.on_tree_event(event, cx);
            }),
        ];
        #[cfg(test)]
        subscriptions.push(
            cx.subscribe(&metrics_filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.recompile_metrics(cx);
                }
            }),
        );
        #[cfg(test)]
        let metrics = MetricsPage::new(metrics_filter);
        #[cfg(not(test))]
        let metrics = MetricsPage;
        let s3_browse = state
            .read(cx)
            .s3_config
            .as_ref()
            .map(|_| S3Browse::default());
        let mut sidebar = Self {
            state,
            workspace,
            tab: SidebarTab::Schema,
            tree_state,
            unfiltered_items: Vec::new(),
            tree_dirty: false,
            node_meta: Rc::new(HashMap::new()),
            s3_browse,
            recents: Rc::new(crate::workspace::recents::list()),
            models: Rc::new(Vec::new()),
            run_metrics: true,
            refreshing_schema: false,
            file_selection: FileSelection::default(),
            column_pick: ColumnPick::default(),
            search,
            extensions: ExtensionList::NotLoaded,
            extensions_at_launch: Default::default(),
            extension_busy: None,
            community_name,
            metrics,
            tree_language: crate::i18n::current(),
            _subscriptions: subscriptions,
        };
        sidebar.reload_models(cx);
        sidebar
    }

    /// Look for semantic models beside the remembered dashboards and the
    /// opened files on this machine, off the UI thread: loading one opens a
    /// DuckDB parser.
    fn reload_models(&mut self, cx: &mut Context<Self>) {
        let files: Vec<std::path::PathBuf> = self
            .state
            .read(cx)
            .attached_files
            .iter()
            .filter(|file| !file.path.contains("://"))
            .map(|file| std::path::PathBuf::from(&file.path))
            .collect();
        let dashboards: Vec<std::path::PathBuf> = self
            .recents
            .iter()
            .map(|doc| std::path::PathBuf::from(&doc.path))
            .chain(files)
            .collect();
        if dashboards.is_empty() {
            if !self.models.is_empty() {
                self.models = Rc::new(Vec::new());
                self.rebuild_tree(cx);
            }
            return;
        }
        let discovery =
            cx.background_spawn(async move { crate::workspace::semantic::discover(&dashboards) });
        cx.spawn(async move |this, cx| {
            let models = discovery.await;
            this.update(cx, |this, cx| {
                if *this.models != models {
                    this.models = Rc::new(models);
                    this.rebuild_tree(cx);
                    if this.tab == SidebarTab::Metrics {
                        this.ensure_metrics_model(cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Compile `metric`, by day when `by_time`, put the SQL in the editor and
    /// run it. A metric that will not compile says why.
    fn run_metric(
        &mut self,
        metric: MetricRef,
        by_time: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let run = self.run_metrics;
        let by = by_time
            .then(|| {
                metric
                    .time_field
                    .as_ref()
                    .map(|field| format!("{field}:day"))
            })
            .flatten();
        let compiling = cx.background_spawn(async move {
            crate::workspace::semantic::metric_sql(
                &metric.model,
                metric.views.as_deref(),
                &metric.name,
                by.as_deref(),
            )
        });
        cx.spawn_in(window, async move |_, cx| {
            let result = compiling.await;
            cx.update(|window, cx| match result {
                Ok(sql) => workspace.update(cx, |ws, cx| {
                    ws.fill_active_editor(sql, window, cx);
                    if run {
                        ws.run_active(window, cx);
                    }
                }),
                Err(e) => window.push_notification(
                    gpui_kit::component::notification::Notification::error(e),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// Coalesce back-to-back catalog/file/recents events emitted in the same
    /// update cycle into a single `rebuild_tree`.
    fn schedule_tree_rebuild(&mut self, cx: &mut Context<Self>) {
        if self.tree_dirty {
            return;
        }
        self.tree_dirty = true;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.tree_dirty {
                    this.rebuild_tree(cx);
                    cx.notify();
                }
            });
        });
    }

    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        self.tree_dirty = false;
        let (items, meta, order) = {
            let state = self.state.read(cx);
            let (items, meta) = build_tree_items(
                &state.catalog,
                &state.attached_files,
                &self.recents,
                &self.models,
                self.s3_browse.as_ref(),
            );
            let order: Vec<i64> = state.attached_files.iter().map(|file| file.id).collect();
            (items, meta, order)
        };
        self.column_pick.retain(|table, name| {
            meta.values()
                .filter_map(|meta| meta.column.as_ref())
                .any(|column| column.table == *table && column.name == name)
        });
        self.unfiltered_items = items;
        self.node_meta = Rc::new(meta);
        self.file_selection.retain(&order);
        self.tree_language = crate::i18n::current();
        self.apply_tree_filter(cx);
    }

    fn apply_tree_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let items = filter_tree(self.unfiltered_items.clone(), &query);
        self.tree_state.update(cx, |state, cx| {
            state.set_items(items, cx);
        });
    }

    /// The registered files' ids, in the order the list shows them.
    fn file_order(&self, cx: &App) -> Vec<i64> {
        self.state
            .read(cx)
            .attached_files
            .iter()
            .map(|file| file.id)
            .collect()
    }

    fn click_file(&mut self, id: i64, shift: bool, toggle: bool, cx: &mut Context<Self>) {
        let order = self.file_order(cx);
        self.file_selection.click(id, &order, shift, toggle);
        // The tree draws its own one selected row over whatever the row
        // asks for: keep it on the file just clicked, or on none when that
        // click dropped it.
        let row = SharedString::from(format!("file:{id}"));
        let picked = self.file_selection.contains(id);
        self.tree_state.update(cx, |tree, cx| {
            let ix = tree.index_of(&row).filter(|_| picked);
            tree.set_selected_index(ix, cx);
        });
        cx.notify();
    }

    /// Tick or untick `column`, and put the ticked columns' SELECT in the
    /// editor: all of the table's once the last is unticked.
    fn toggle_column(&mut self, column: &ColumnRef, window: &mut Window, cx: &mut Context<Self>) {
        let table = &column.table;
        let order: Vec<String> = self
            .state
            .read(cx)
            .catalog
            .iter()
            .filter(|db| db.name == table.database)
            .flat_map(|db| db.tables.iter())
            .find(|t| t.schema == table.schema && t.name == table.name)
            .map(|t| t.columns.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        self.column_pick.toggle(table, &column.name, &order);
        let path = self.state.read(cx).search_path.clone();
        let sql = match self.column_pick.picked() {
            Some((table, names)) => select_columns_sql(table, &names, path.as_ref()),
            None => return,
        };
        self.workspace
            .update(cx, |ws, cx| ws.fill_active_editor(sql, window, cx));
        cx.notify();
    }

    fn clear_file_selection(&mut self, cx: &mut Context<Self>) {
        if !self.file_selection.is_empty() {
            self.file_selection.clear();
            cx.notify();
        }
    }

    /// Ask to remove file `id`, and with it every file picked beside it.
    fn confirm_remove_files_from(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.file_selection.targets(id, &self.file_order(cx));
        let files: Vec<_> = targets
            .iter()
            .filter_map(|id| {
                self.node_meta
                    .get(&SharedString::from(format!("file:{id}")))
                    .and_then(|meta| meta.file.clone())
            })
            .collect();
        if !files.is_empty() {
            self.confirm_remove_files(files, window, cx);
        }
    }

    /// The picked files' ids, in list order, and the tree's own selected row.
    #[cfg(test)]
    pub(crate) fn picked_files(&self, cx: &App) -> (Vec<i64>, Option<usize>) {
        let order = self.file_order(cx);
        let picked = order
            .iter()
            .copied()
            .filter(|id| self.file_selection.contains(*id))
            .collect();
        (picked, self.tree_state.read(cx).selected_index())
    }

    /// Stand in `documents` for the remembered dashboards, as a launch that
    /// read them would, and leave a metric's SQL in the editor unrun.
    #[cfg(test)]
    pub(crate) fn set_recents(&mut self, documents: Vec<RecentDocument>, cx: &mut Context<Self>) {
        self.recents = Rc::new(documents);
        self.run_metrics = false;
        self.reload_models(cx);
        self.rebuild_tree(cx);
    }

    /// Whether a page (History, Extensions, Metrics) is open in place of
    /// the tree.
    #[cfg(test)]
    pub(crate) fn page_open(&self) -> bool {
        self.tab != SidebarTab::Schema
    }

    /// The label of the tree row at `ix`, as the tree would draw it.
    #[cfg(test)]
    pub(crate) fn tree_label(&self, ix: usize, cx: &App) -> Option<SharedString> {
        let state = self.tree_state.read(cx);
        state.entry(ix).map(|entry| entry.item().label.clone())
    }

    fn render_history_item(
        &self,
        entry: &HistoryEntry,
        today: &str,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let first_line = entry.sql.lines().next().unwrap_or("").trim().to_string();
        let time = history_time(&entry.started_at, today);
        let duration = crate::workspace::state::format_duration(entry.duration_ms);
        let rows = entry
            .row_count
            .map(|n| trf("sidebar.history.rows", &[&format_rows(n)]))
            .unwrap_or_else(|| "—".to_string());
        let ok = entry.ok;
        let sql = entry.sql.clone();
        let id = entry.id;

        let workspace = self.workspace.clone();
        div()
            .id(("history", id as usize))
            .w_full()
            .px_3()
            .py_2()
            .when(!is_last, |this| this.border_b_1())
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(|this| this.bg(cx.theme().accent))
            .active(|this| this.bg(cx.theme().accent.opacity(0.7)))
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .when(ok, |this| this.text_color(cx.theme().foreground))
                    .when(!ok, |this| this.text_color(cx.theme().danger))
                    .child(first_line),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(time)
                    .child(duration)
                    .child(rows)
                    .when(!ok, |this| {
                        this.child(
                            div()
                                .text_color(cx.theme().danger)
                                .child(tr("sidebar.history.failed")),
                        )
                    }),
            )
            .on_click(move |_, window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.fill_active_editor(sql.clone(), window, cx);
                });
            })
    }

    fn render_schema(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let meta = self.node_meta.clone();
        let recents = self.recents.clone();
        let has_items = {
            let state = self.state.read(cx);
            state.catalog_has_content()
                || !state.attached_files.is_empty()
                || state.s3_config.is_some()
                || !recents.is_empty()
                || !self.models.is_empty()
        };

        if !has_items {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .text_center()
                        .child(tr("sidebar.schema.empty")),
                )
                .into_any_element();
        }

        let sidebar = cx.entity().downgrade();
        let workspace = self.workspace.clone();
        let state = self.state.clone();
        let s3_endpoint = self
            .state
            .read(cx)
            .s3_config
            .as_ref()
            .map(|config| config.endpoint.clone());
        // What the rows draw and count from; a click re-renders with the new one.
        let order = self.file_order(cx);
        let picked: Rc<Vec<i64>> = Rc::new(
            order
                .iter()
                .copied()
                .filter(|id| self.file_selection.contains(*id))
                .collect(),
        );
        let ticked = Rc::new(self.column_pick.clone());
        let refreshing_schema = self.refreshing_schema;
        let no_match = !self.search.read(cx).value().trim().is_empty()
            && self.tree_state.read(cx).entry(0).is_none();
        let menu = RowMenu {
            picked: picked.clone(),
            meta: meta.clone(),
            sidebar: sidebar.clone(),
            workspace: workspace.clone(),
            state: state.clone(),
        };
        let rows = tree(&self.tree_state, move |ix, entry, selected, window, cx| {
            let item = entry.item();
            let node_meta = meta.get(&item.id);
            let icon: Option<gpui_kit::assets::IconName> = node_meta.and_then(|m| match m.kind {
                SchemaNodeKind::Database => Some(gpui_kit::assets::IconName::Database),
                // A group wears what it holds, as a database does: the
                // labels above them now say which part of the tree it is.
                SchemaNodeKind::LocalFilesGroup => Some(if entry.is_expanded() {
                    IconName::FolderOpen.into()
                } else {
                    IconName::Folder.into()
                }),
                SchemaNodeKind::DashboardsGroup => Some(if item.id.as_ref() == "group:notebooks" {
                    TabKind::Notebook.glyph()
                } else {
                    gpui_kit::assets::IconName::LayoutDashboard
                }),
                SchemaNodeKind::MetricsGroup => Some(gpui_kit::assets::IconName::Layers),
                SchemaNodeKind::S3Status => Some(gpui_kit::assets::IconName::Inbox),
                SchemaNodeKind::SectionLabel => None,
                SchemaNodeKind::Schema => Some(if entry.is_expanded() {
                    IconName::FolderOpen.into()
                } else {
                    IconName::Folder.into()
                }),
                // The glyph its tab wears, so a document reads the same here.
                SchemaNodeKind::RecentDocument => m.doc.as_ref().map(|doc| match doc.kind {
                    RecentKind::Dashboard => TabKind::Dashboard.glyph(),
                    RecentKind::Notebook => TabKind::Notebook.glyph(),
                }),
                SchemaNodeKind::SemanticModel => Some(IconName::BookOpen.into()),
                SchemaNodeKind::Metric => Some(gpui_kit::assets::IconName::Sigma),
                SchemaNodeKind::Table => Some(IconName::GalleryVerticalEnd.into()),
                SchemaNodeKind::View => Some(IconName::Eye.into()),
                SchemaNodeKind::File | SchemaNodeKind::S3File => Some(IconName::File.into()),
                SchemaNodeKind::S3Bucket => Some(gpui_kit::assets::IconName::Inbox),
                SchemaNodeKind::S3Prefix => Some(if entry.is_expanded() {
                    IconName::FolderOpen.into()
                } else {
                    IconName::Folder.into()
                }),
                SchemaNodeKind::Column | SchemaNodeKind::S3Message => None,
            });

            let group_name = item.id.clone();
            // One level of heading over one kind of row. The labels (Data,
            // Work) are small and muted and act on nothing; every row that
            // holds rows (Local files, S3, a database, Dashboards) is drawn
            // alike under them, so a database no longer reads as a different
            // sort of thing from the files beside it.
            let is_label = node_meta.is_some_and(|m| m.kind == SchemaNodeKind::SectionLabel);
            let is_data_label = is_label && item.id.as_ref() == "label:data";
            // The rows that hold rows wear their part's colour: what can be
            // queried in one, what was made from it in another, the
            // semantic models in a third. Everything inside stays muted.
            let icon_color = match node_meta.map(|m| m.kind) {
                Some(
                    SchemaNodeKind::LocalFilesGroup
                    | SchemaNodeKind::S3Status
                    | SchemaNodeKind::Database,
                ) => crate::workspace::ui::palette::color(0, cx),
                Some(SchemaNodeKind::DashboardsGroup) => crate::workspace::ui::palette::color(1, cx),
                Some(SchemaNodeKind::MetricsGroup) => crate::workspace::ui::palette::color(6, cx),
                _ => cx.theme().muted_foreground,
            };
            let hint = node_meta.and_then(|m| m.hint.clone());
            let tooltip: Option<SharedString> = match node_meta.map(|m| m.kind) {
                Some(SchemaNodeKind::S3Status) => s3_endpoint.clone().map(Into::into),
                _ => node_meta.and_then(|m| m.tooltip.clone()),
            };
            let file = node_meta.and_then(|m| m.file.clone());
            let table = node_meta.and_then(|m| m.table.clone());
            let column = node_meta.and_then(|m| m.column.clone());
            let s3_uri = node_meta.and_then(|m| m.s3_uri.clone());
            let doc = node_meta.and_then(|m| m.doc.clone());
            let metric = node_meta.and_then(|m| m.metric.clone());
            // Its button opens the Metrics tab, hidden for now.
            let semantic_model = node_meta
                .and_then(|m| m.semantic_model.clone())
                .filter(|_| METRICS_SHOWN);
            let offers_model = node_meta.is_some_and(|m| m.offers_model);
            let removable_doc = doc.clone();
            let is_s3_root = node_meta.map(|m| m.kind) == Some(SchemaNodeKind::S3Status);
            let editable_column = column.clone().filter(|column| !column.table.is_view);
            let has_actions = is_s3_root
                || is_data_label
                || metric.is_some()
                || semantic_model.is_some()
                || table.is_some()
                || editable_column.is_some()
                || removable_doc.is_some()
                || file.is_some();
            let detail = node_meta.and_then(|m| m.detail.clone());
            // The tree marks only its own selected row, and overrides
            // `selected` with it: the other picked files take the same
            // background themselves.
            let file_id = file.as_ref().map(|file| file.id);
            let also_picked = !selected && file_id.is_some_and(|id| picked.contains(&id));
            let remove_count = match file_id {
                Some(id) if picked.contains(&id) => picked.len(),
                _ => 1,
            };
            ListItem::new(ix)
                .selected(selected)
                .when(also_picked, |this| {
                    this.bg(if cx.theme().list.active_highlight {
                        cx.theme().list_active
                    } else {
                        cx.theme().accent
                    })
                })
                .on_mouse_down(MouseButton::Left, {
                    let sidebar = sidebar.clone();
                    move |event, _, cx| {
                        let Some(sidebar) = sidebar.upgrade() else {
                            return;
                        };
                        let shift = event.modifiers.shift;
                        let toggle = event.modifiers.secondary(cx);
                        sidebar.update(cx, |this, cx| match file_id {
                            Some(id) => this.click_file(id, shift, toggle, cx),
                            None => this.clear_file_selection(cx),
                        });
                        // A Shift or Cmd+click picks; it does not also open
                        // the file's columns the way a plain click does.
                        if file_id.is_some() && (shift || toggle) {
                            cx.stop_propagation();
                        }
                    }
                })
                .pl(window.rem_size() * (INDENT_PER_DEPTH * entry.depth() as f32) + px(12.))
                // A part after the first is set off by a rule above its label.
                .when(is_label && ix > 0, |this| {
                    this.border_t_1().border_color(cx.theme().border)
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .group(group_name.clone())
                        // A label starts where the icons do: it heads them.
                        // No gap after its empty icon slot, or it starts a
                        // gap's width to the right of them.
                        .when(is_label, |this| this.gap_0().items_end().pb_0p5())
                        .child(match (icon, &column) {
                            _ if is_label => div().into_any_element(),
                            (Some(icon), _) => Icon::new(icon)
                                .xsmall()
                                .text_color(icon_color)
                                .into_any_element(),
                            // A column's tick puts it in the editor's SELECT.
                            (None, Some(column)) => {
                                let sidebar = sidebar.clone();
                                let column = column.clone();
                                Checkbox::new(("pick-column", ix))
                                    .xsmall()
                                    .checked(ticked.contains(&column.table, &column.name))
                                    .on_click(move |_, window, cx| {
                                        if let Some(sidebar) = sidebar.upgrade() {
                                            sidebar.update(cx, |this, cx| {
                                                this.toggle_column(&column, window, cx)
                                            });
                                        }
                                    })
                                    .into_any_element()
                            }
                            // The width of an xsmall icon, so rows line up at every size.
                            (None, None) => div().w_3().flex_shrink_0().into_any_element(),
                        })
                        .child(
                            h_flex()
                                .id(("row-label", ix))
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .items_baseline()
                                .map(|this| {
                                    if is_label {
                                        this.text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().muted_foreground)
                                    } else if entry.depth() == 0 {
                                        // A top-level row heads the rows below it.
                                        this.text_sm().font_weight(FontWeight::MEDIUM)
                                    } else {
                                        this.text_sm()
                                    }
                                })
                                // The name keeps most of the row; the muted
                                // hint that tells same-named rows apart gives
                                // way first.
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_shrink_0()
                                        .max_w(relative(if hint.is_some() { 0.7 } else { 1. }))
                                        .truncate()
                                        .child(item.label.clone()),
                                )
                                .when_some(hint, |this, hint| {
                                    this.child(
                                        div()
                                            .min_w_0()
                                            .flex_shrink(1.)
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(hint),
                                    )
                                })
                                .when_some(tooltip, |this, tooltip| {
                                    this.tooltip(move |window, cx| {
                                        Tooltip::new(tooltip.clone()).build(window, cx)
                                    })
                                })
                                // The name ticks the column as its box does.
                                .when_some(column, |this, column| {
                                    let sidebar = sidebar.clone();
                                    this.cursor_pointer()
                                        .hover(|this| this.text_color(cx.theme().primary))
                                        .active(|this| {
                                            this.text_color(cx.theme().primary.opacity(0.7))
                                        })
                                        .on_click(move |_, window, cx| {
                                            if let Some(sidebar) = sidebar.upgrade() {
                                                sidebar.update(cx, |this, cx| {
                                                    this.toggle_column(&column, window, cx)
                                                });
                                            }
                                        })
                                })
                                .when_some(s3_uri, |this, uri| {
                                    let workspace = workspace.clone();
                                    let state = state.clone();
                                    this.cursor_pointer()
                                        .hover(|this| this.text_color(cx.theme().primary))
                                        .active(|this| {
                                            this.text_color(cx.theme().primary.opacity(0.7))
                                        })
                                        .on_click(move |_, window, cx| {
                                            workspace.update(cx, |ws, cx| {
                                                ws.fill_active_editor(
                                                    select_s3_file_sql(&uri),
                                                    window,
                                                    cx,
                                                );
                                            });
                                            if uri.to_lowercase().ends_with(".parquet") {
                                                crate::workspace::ui::encrypted::open_if_encrypted(
                                                    &state,
                                                    workspace.clone(),
                                                    uri.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        })
                                })
                                .when_some(metric.clone(), |this, metric| {
                                    let sidebar = sidebar.clone();
                                    this.cursor_pointer()
                                        .hover(|this| this.text_color(cx.theme().primary))
                                        .active(|this| {
                                            this.text_color(cx.theme().primary.opacity(0.7))
                                        })
                                        .on_click(move |_, window, cx| {
                                            if let Some(sidebar) = sidebar.upgrade() {
                                                sidebar.update(cx, |this, cx| {
                                                    this.run_metric(metric.clone(), false, window, cx)
                                                });
                                            }
                                        })
                                })
                                .when(offers_model, |this| {
                                    let workspace = workspace.clone();
                                    this.cursor_pointer()
                                        .hover(|this| this.text_color(cx.theme().primary))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            workspace.update(cx, |ws, cx| {
                                                ws.offer_model(window, cx)
                                            });
                                        })
                                })
                                .when_some(doc, |this, doc| {
                                    let workspace = workspace.clone();
                                    let state = state.clone();
                                    this.cursor_pointer()
                                        .hover(|this| this.text_color(cx.theme().primary))
                                        .active(|this| {
                                            this.text_color(cx.theme().primary.opacity(0.7))
                                        })
                                        .on_click(move |_, window, cx| {
                                            let path = std::path::PathBuf::from(&doc.path);
                                            if !path.exists() {
                                                crate::workspace::recents::remove(&doc.path);
                                                window.push_notification(
                                                    trf("sidebar.recents.gone", &[&doc.title]),
                                                    cx,
                                                );
                                                state.update(cx, |_, cx| {
                                                    cx.emit(RecentsChanged);
                                                });
                                                return;
                                            }
                                            workspace.update(cx, |ws, cx| match doc.kind {
                                                RecentKind::Dashboard => {
                                                    ws.open_dashboard(path, window, cx)
                                                }
                                                RecentKind::Notebook => {
                                                    ws.open_notebook(path, window, cx)
                                                }
                                            });
                                        })
                                }),
                        )
                        // The count and the hover actions share one slot at the
                        // row's end: the count steps aside while the pointer is
                        // on the row, so no row keeps an empty column for
                        // buttons it is not showing.
                        .when(detail.is_some() || has_actions, |this| this.child(
                            h_flex()
                                .relative()
                                .flex_shrink_0()
                                .justify_end()
                                .when(has_actions, |this| {
                                    this.min_w(crate::workspace::ui::scale::design(44.))
                                })
                                .when_some(detail, |this, detail| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .when(has_actions, |this| {
                                                this.group_hover(group_name.clone(), |style| {
                                                    style.opacity(0.)
                                                })
                                            })
                                            .child(detail),
                                    )
                                })
                                .when(has_actions, |this| this.child(
                                    h_flex()
                                        .id(("row-actions", ix))
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .right_0()
                                        .items_center()
                                        .justify_end()
                                        .gap_1()
                                        .opacity(0.)
                                        .group_hover(group_name, |style| style.opacity(1.))
                                        // A press on a button is not a click on
                                        // the row: it keeps the files picked.
                                        .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(|_, _, cx: &mut App| cx.stop_propagation())
                                        // Reading the data again belongs to the data.
                                        .when(is_data_label, |this| {
                                            let sidebar = sidebar.clone();
                                            this.child(
                                                Button::new("refresh-schema")
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::RotateCw)
                                                    .tooltip(tr("sidebar.refresh_schema"))
                                                    .loading(refreshing_schema)
                                                    .disabled(refreshing_schema)
                                                    .on_click(move |event, window, cx| {
                                                        if let Some(sidebar) = sidebar.upgrade() {
                                                            sidebar.update(cx, |this, cx| {
                                                                this.refresh_schema(event, window, cx);
                                                            });
                                                        }
                                                    }),
                                            )
                                        })
                                        .when(is_s3_root, |this| {
                                            let sidebar = sidebar.clone();
                                            this.child(
                                                Button::new(("refresh-s3", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::RotateCw)
                                                    .tooltip(tr("sidebar.s3.refresh_buckets"))
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(sidebar) = sidebar.upgrade() {
                                                            sidebar.update(cx, |this, cx| {
                                                                this.refresh_s3(cx);
                                                            });
                                                        }
                                                    }),
                                            )
                                        })
                                        .when_some(semantic_model, |this, source| {
                                            let sidebar = sidebar.clone();
                                            this.child(
                                                Button::new(("model-build", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(gpui_kit::assets::IconName::ListChecks)
                                                    .tooltip(tr("sidebar.builder.open_model"))
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(sidebar) = sidebar.upgrade() {
                                                            sidebar.update(cx, |this, cx| {
                                                                this.tab = SidebarTab::Metrics;
                                                                this.select_metrics_model(
                                                                    source.clone(),
                                                                    cx,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }
                                                    }),
                                            )
                                        })
                                        .when_some(metric, |this, metric| {
                                            let by_time = metric.time_field.clone().map(|field| {
                                                let sidebar = sidebar.clone();
                                                let metric = metric.clone();
                                                Button::new(("metric-by-day", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(gpui_kit::assets::IconName::ChartLine)
                                                    .tooltip(trf("sidebar.metrics.by_day", &[&field]))
                                                    .on_click(move |_, window, cx| {
                                                        if let Some(sidebar) = sidebar.upgrade() {
                                                            sidebar.update(cx, |this, cx| {
                                                                this.run_metric(metric.clone(), true, window, cx)
                                                            });
                                                        }
                                                    })
                                            });
                                            let sidebar = sidebar.clone();
                                            this.children(by_time).child(
                                                Button::new(("metric-run", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Play)
                                                    .tooltip(tr("sidebar.metrics.run"))
                                                    .on_click(move |_, window, cx| {
                                                        if let Some(sidebar) = sidebar.upgrade() {
                                                            sidebar.update(cx, |this, cx| {
                                                                this.run_metric(metric.clone(), false, window, cx)
                                                            });
                                                        }
                                                    }),
                                            )
                                        })
                                        .when_some(table, |this, table| {
                                            let workspace = workspace.clone();
                                            let state = state.clone();
                                            this.child(
                                                Button::new(("generate-query", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Play)
                                                    .tooltip(tr("sidebar.table.generate_select"))
                                                    .on_click(move |_, window, cx| {
                                                        let path = state.read(cx).search_path.clone();
                                                        workspace.update(cx, |ws, cx| {
                                                            ws.fill_active_editor(
                                                                select_star_sql(&table, path.as_ref()),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                        })
                                        .when_some(editable_column, |this, column| {
                                            this.child(
                                                Button::new(("edit-column-type", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(gpui_kit::assets::IconName::CaseSensitive)
                                                    .tooltip(tr("sidebar.column.edit_type"))
                                                    .on_click({
                                                        let sidebar = sidebar.clone();
                                                        move |_, window, cx| {
                                                            if let Some(sidebar) = sidebar.upgrade() {
                                                                sidebar.update(cx, |this, cx| {
                                                                    this.open_alter_type_dialog(
                                                                        column.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        }
                                                    }),
                                            )
                                        })
                                        // A recent dashboard leaves the list —
                                        // only the list: its files and any open tab
                                        // stay, so there is nothing to confirm.
                                        .when_some(removable_doc, |this, doc| {
                                            let state = state.clone();
                                            this.child(
                                                Button::new(("remove-recent", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Close)
                                                    .tooltip(tr("sidebar.recent.remove"))
                                                    .on_click(move |_, _, cx| {
                                                        crate::workspace::recents::remove(&doc.path);
                                                        state.update(cx, |_, cx| {
                                                            cx.emit(RecentsChanged);
                                                        });
                                                    }),
                                            )
                                        })
                                        .when_some(file, |this, file| {
                                            this.child(
                                                Button::new(("remove-file", file.id as usize))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Close)
                                                    .tooltip(remove_label(remove_count))
                                                    .on_click({
                                                        let sidebar = sidebar.clone();
                                                        move |_, window, cx| {
                                                            if let Some(sidebar) = sidebar.upgrade() {
                                                                sidebar.update(cx, |this, cx| {
                                                                    this.confirm_remove_files_from(
                                                                        file.id,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        }
                                                    }),
                                            )
                                        }),
                                ))
                        ))
                )
        })
        // Every hover button on a row is a shortcut to an entry here: the
        // buttons only show under the pointer, and a command that can only
        // be found by hovering is not one a keyboard or a new user finds.
        .context_menu(move |_, entry, popup, _, cx| menu.build(&entry.item().id, popup, cx));

        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().map(|this| {
                if no_match {
                    this.p_4()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .text_center()
                        .child(tr("sidebar.search.no_match"))
                } else {
                    this.child(rows)
                }
            }))
            .into_any_element()
    }
}

/// What a schema row's context menu needs: the row's metadata and handles
/// to act on.
struct RowMenu {
    /// The files picked together, in list order.
    picked: Rc<Vec<i64>>,
    meta: Rc<HashMap<SharedString, SchemaNodeMeta>>,
    sidebar: WeakEntity<Sidebar>,
    workspace: Entity<Workspace>,
    state: Entity<AppState>,
}

impl RowMenu {
    fn build(&self, id: &SharedString, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(meta) = self.meta.get(id) else {
            return menu;
        };
        if meta.column.is_some() || meta.table.is_some() {
            let workspace = self.workspace.clone();
            let state = self.state.clone();
            let (column, table) = (meta.column.clone(), meta.table.clone());
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.table.generate_select"))
                    .icon(IconName::Play)
                    .on_click(move |_, window, cx| {
                        // Read at click time: a Run since the menu opened
                        // may have moved the search path.
                        let path = state.read(cx).search_path.clone();
                        let sql = match (&column, &table) {
                            (Some(column), _) => select_column_sql(column, path.as_ref()),
                            (None, Some(table)) => select_star_sql(table, path.as_ref()),
                            (None, None) => return,
                        };
                        workspace.update(cx, |ws, cx| ws.fill_active_editor(sql, window, cx));
                    }),
            );
        }
        if let Some(table) = meta.table.clone() {
            let workspace = self.workspace.clone();
            let state = self.state.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.menu.overview"))
                    .icon(gpui_kit::assets::IconName::ChartColumn)
                    .on_click(move |_, window, cx| {
                        let path = state.read(cx).search_path.clone();
                        let sql = overview_sql(&table, path.as_ref());
                        workspace.update(cx, |ws, cx| ws.run_for_overview(sql, window, cx));
                    }),
            );
        }
        let name = meta
            .column
            .as_ref()
            .map(|column| column.name.clone())
            .or_else(|| meta.table.as_ref().map(|table| table.name.clone()))
            .or_else(|| meta.file.as_ref().map(|file| file.view_name.clone()));
        if let Some(name) = name {
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.menu.copy_name"))
                    .icon(IconName::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                    }),
            );
        }
        // A table row, or a file row's view — not a column's row, which
        // already says all there is about the column.
        if let Some(table) = meta.table.clone().filter(|_| meta.column.is_none()) {
            let state = self.state.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.menu.copy_table_info"))
                    .icon(IconName::Copy)
                    .on_click(move |_, _, cx| {
                        // The columns come from the catalog, read at click
                        // time; the row itself does not carry them.
                        let text = state
                            .read(cx)
                            .catalog
                            .iter()
                            .filter(|db| db.name == table.database)
                            .flat_map(|db| &db.tables)
                            .find(|t| t.schema == table.schema && t.name == table.name)
                            .map(table_info_text);
                        if let Some(text) = text {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }),
            );
        }
        if let Some(column) = meta.column.clone().filter(|column| !column.table.is_view) {
            let sidebar = self.sidebar.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.column.edit_type"))
                    .icon(gpui_kit::assets::IconName::CaseSensitive)
                    .on_click(move |_, window, cx| {
                        if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |this, cx| {
                                this.open_alter_type_dialog(column.clone(), window, cx)
                            });
                        }
                    }),
            );
        }
        // A table or view row of the catalog. A registered file's row has
        // its own Remove, which also forgets the file; a bare DROP would
        // leave it in the registry to come back at the next launch.
        if let Some(table) = meta
            .table
            .clone()
            .filter(|_| meta.column.is_none() && meta.file.is_none())
        {
            let sidebar = self.sidebar.clone();
            let label = if table.is_view {
                "sidebar.menu.drop_view"
            } else {
                "sidebar.menu.drop_table"
            };
            menu = menu.separator().item(
                PopupMenuItem::new(tr(label))
                    .icon(gpui_kit::assets::IconName::Delete)
                    .on_click(move |_, window, cx| {
                        if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |this, cx| {
                                this.confirm_drop_relation(table.clone(), window, cx)
                            });
                        }
                    }),
            );
        }
        if let Some(database) = meta.database.clone() {
            // Where unqualified names resolve now; unknown until a Run
            // reports it, when the open database is the safe guess.
            let in_use = match &self.state.read(cx).search_path {
                Some(path) => path.database.eq_ignore_ascii_case(&database.name),
                None => database.is_main,
            };
            if !in_use {
                let sidebar = self.sidebar.clone();
                let name = database.name.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("sidebar.database.use"))
                        .icon(IconName::CircleCheck)
                        .on_click(move |_, window, cx| {
                            if let Some(sidebar) = sidebar.upgrade() {
                                sidebar.update(cx, |this, cx| {
                                    this.use_database(name.clone(), window, cx)
                                });
                            }
                        }),
                );
            }
            if !database.is_main {
                let state = self.state.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(tr("sidebar.database.detach"))
                        .icon(gpui_kit::assets::IconName::DatabaseX)
                        .on_click(move |_, window, cx| {
                            crate::workspace::ui::detach_database(
                                state.clone(),
                                database.name.clone(),
                                window,
                                cx,
                            );
                        }),
                );
            }
        }
        if meta.kind == SchemaNodeKind::S3Status {
            let sidebar = self.sidebar.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("sidebar.s3.refresh_buckets"))
                    .icon(IconName::RotateCw)
                    .on_click(move |_, _, cx| {
                        if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |this, cx| this.refresh_s3(cx));
                        }
                    }),
            );
        }
        if let Some(doc) = meta.doc.clone() {
            let state = self.state.clone();
            menu = menu.separator().item(
                PopupMenuItem::new(tr("sidebar.menu.remove_recent"))
                    .icon(IconName::Close)
                    .on_click(move |_, _, cx| {
                        crate::workspace::recents::remove(&doc.path);
                        state.update(cx, |_, cx| cx.emit(RecentsChanged));
                    }),
            );
        }
        if let Some(file) = meta.file.clone() {
            let sidebar = self.sidebar.clone();
            let count = if self.picked.contains(&file.id) {
                self.picked.len()
            } else {
                1
            };
            menu = menu.separator().item(
                PopupMenuItem::new(remove_label(count))
                    .icon(IconName::Close)
                    .on_click(move |_, window, cx| {
                        if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |this, cx| {
                                this.confirm_remove_files_from(file.id, window, cx)
                            });
                        }
                    }),
            );
        }
        menu
    }
}

/// What the remove action on a file row says: the picked files' count when
/// it takes more than the one.
fn remove_label(count: usize) -> SharedString {
    if count > 1 {
        trf("sidebar.file.remove_many", &[&count.to_string()]).into()
    } else {
        tr("sidebar.file.remove").into()
    }
}

impl Sidebar {
    /// The sidebar's top row, the same on every page so a switch moves
    /// nothing under the pointer: on the left the search, or on a page the
    /// way back and the page's name, in the same space; on the right the
    /// page buttons, the open one marked and a second click on it the way
    /// back; then the open page's own action, in one place for all.
    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.tab;
        let page = |id: &'static str, icon: gpui_kit::assets::IconName, tip, tab: SidebarTab| {
            let open = current == tab;
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .selected(open)
                .tooltip(tr(tip))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_page(if open { SidebarTab::Schema } else { tab }, cx)
                }))
        };
        let leading = if current == SidebarTab::Schema {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    Input::new(&self.search)
                        .prefix(Icon::new(IconName::Search).xsmall())
                        .cleanable(true)
                        .small(),
                )
                .into_any_element()
        } else {
            let title = tr(match current {
                SidebarTab::Metrics => "sidebar.tab.metrics",
                SidebarTab::History => "sidebar.tab.history",
                SidebarTab::Extensions => "sidebar.tab.extensions",
                SidebarTab::Schema => "sidebar.tab.schema",
            });
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(
                    Button::new("sidebar-back")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronLeft)
                        .tooltip(tr("sidebar.back"))
                        .on_click(
                            cx.listener(|this, _, _, cx| this.show_page(SidebarTab::Schema, cx)),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .into_any_element()
        };
        // The open page's own action, before the page buttons so those
        // never move. The tree's refresh is on its Data label instead.
        let action = match current {
            SidebarTab::Extensions => Some(
                Button::new("refresh-extensions")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RotateCw)
                    .tooltip(tr("sidebar.extensions.refresh"))
                    .loading(matches!(self.extensions, ExtensionList::Loading))
                    .on_click(cx.listener(|this, _, _, cx| this.reload_extensions(cx))),
            ),
            SidebarTab::Metrics => Some(
                Button::new("reload-metrics-model")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RotateCw)
                    .tooltip(tr("sidebar.builder.reload"))
                    .loading(self.metrics.is_loading())
                    .disabled(!self.metrics.has_source() || self.metrics.is_loading())
                    .on_click(cx.listener(|this, _, _, cx| this.load_metrics_model(cx))),
            ),
            SidebarTab::Schema | SidebarTab::History => None,
        };
        h_flex()
            .h(px(44.))
            .flex_none()
            .px_2()
            .gap_1()
            .items_center()
            .child(leading)
            .children(action)
            .when(current == SidebarTab::Metrics, |this| {
                this.child(
                    Button::new("pick-metrics-model")
                        .ghost()
                        .xsmall()
                        .icon(IconName::FolderOpen)
                        .tooltip(tr("sidebar.builder.pick"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.pick_metrics_model(window, cx)),
                        ),
                )
            })
            .when(METRICS_SHOWN, |this| {
                this.child(page(
                    "sidebar-metrics",
                    gpui_kit::assets::IconName::Sigma,
                    "sidebar.tab.metrics",
                    SidebarTab::Metrics,
                ))
            })
            .child(page(
                "sidebar-history",
                gpui_kit::assets::IconName::Clock,
                "sidebar.tab.history",
                SidebarTab::History,
            ))
            .child(page(
                "sidebar-extensions",
                gpui_kit::assets::IconName::Puzzle,
                "sidebar.tab.extensions",
                SidebarTab::Extensions,
            ))
    }

    /// Show `tab`'s page in the sidebar, loading what it lists.
    fn show_page(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        self.tab = tab;
        match tab {
            SidebarTab::Extensions => self.reload_extensions(cx),
            SidebarTab::Metrics => self.ensure_metrics_model(cx),
            _ => {}
        }
        cx.notify();
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.tree_language != crate::i18n::current() {
            self.search.update(cx, |input, cx| {
                input.set_placeholder(tr("sidebar.search.placeholder"), window, cx);
            });
            self.community_name.update(cx, |input, cx| {
                input.set_placeholder(tr("sidebar.extensions.community_placeholder"), window, cx);
            });
            self.rebuild_tree(cx);
        }
        // An `Rc` handle: the list is read while `cx` is borrowed mutably for
        // rendering, and copying 200 entries every frame is not the way to do it.
        let history: Rc<Vec<HistoryEntry>> = self.state.read(cx).history.clone();

        v_flex()
            .size_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .child(self.render_header(cx))
            .child(self.render_page(history, window, cx))
    }
}

impl Sidebar {
    /// The open page's body. A switch fades it in from a few pixels to the
    /// side rather than swapping it in one frame; the id carries the page,
    /// so each switch starts the fade again.
    fn render_page(
        &mut self,
        history: Rc<Vec<HistoryEntry>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = match self.tab {
            SidebarTab::Schema => "schema",
            SidebarTab::Metrics => "metrics",
            SidebarTab::History => "history",
            SidebarTab::Extensions => "extensions",
        };
        let from_side = if self.tab == SidebarTab::Schema {
            -1.
        } else {
            1.
        };
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .child(match self.tab {
                SidebarTab::Schema => self.render_schema(window, cx),
                SidebarTab::Metrics => self.render_metrics(cx),
                SidebarTab::Extensions => self.render_extensions(cx),
                SidebarTab::History => {
                    if history.is_empty() {
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .p_4()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_center()
                                    .child(tr("sidebar.history.empty")),
                            )
                            .into_any_element()
                    } else {
                        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                        v_flex()
                            .id("history-list")
                            .size_full()
                            .overflow_y_scroll()
                            .children(history.iter().enumerate().map(|(ix, entry)| {
                                self.render_history_item(entry, &today, ix + 1 == history.len(), cx)
                            }))
                            .into_any_element()
                    }
                }
            })
            .with_animation(
                SharedString::from(format!("sidebar-page-{key}")),
                Animation::new(PAGE_SWITCH).with_easing(ease_out_cubic),
                move |this, t| this.opacity(t).left(px(from_side * 8. * (1. - t))),
            )
    }
}

/// How long a page of the sidebar takes to come in.
const PAGE_SWITCH: std::time::Duration = std::time::Duration::from_millis(160);

fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

#[cfg(test)]
mod history_time_tests {
    #[test]
    fn imported_history_dates_remain_readable() {
        let date = "中文日期时间 12:00:00";
        assert_eq!(super::history_time(date, "2026-12-07"), date);
    }
}
