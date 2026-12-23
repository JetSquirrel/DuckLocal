//! Dashboard, notebook, and SQL document flows: opening, creating, saving,
//! remembering recent/open files, exporting (HTML/SQL/notebook), and file
//! picker dialogs.

use std::path::{Path, PathBuf};

use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::*;

use super::{DashboardTab, Destination, NotebookTab, Workspace, WorkspaceTab};
use crate::i18n::{tr, trf};
use crate::workspace::spec::tabs::OpenDocument;
use crate::workspace::spec::view::{Dashboard, DashboardEvent};
use crate::workspace::ui::notebook::{Notebook, NotebookEvent};
use crate::workspace::ui::SaveSpec;

/// A new dashboard's text: one text panel saying what to add.
pub(super) fn starter_dashboard(hint: &str) -> String {
    let escaped = hint.replace('\\', "\\\\").replace('"', "\\\"");
    format!("plot \"start\" {{\n  type = \"text\"\n  text = \"{escaped}\"\n}}\n")
}

impl Workspace {
    /// Open a `.dash` spec as a dashboard tab. The same file twice is the
    /// same tab brought forward, and the open set is remembered
    /// between launches.
    pub fn open_dashboard(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_dashboard(path, None, window, cx);
    }

    pub(crate) fn restore_dashboard(
        &mut self,
        path: PathBuf,
        title: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Absolute before anything keeps it: `ducklocal report.dash` names a
        // file in the shell's folder, and the remembered tabs and the recent
        // list are read back by a launch from anywhere.
        let path = std::path::absolute(&path).unwrap_or(path);
        let existing = self.tabs.iter().position(|tab| {
            tab.as_dashboard()
                .is_some_and(|dashboard| crate::storage::files::same_file(&dashboard.path, &path))
        });
        if let Some(ix) = existing {
            let title = self.tabs[ix].title().to_string();
            self.note_recent(
                &path,
                crate::workspace::recents::RecentKind::Dashboard,
                &title,
                cx,
            );
            self.activate(ix, window, cx);
            return;
        }

        let id = self.next_id();
        let title = title
            .map(str::to_owned)
            .unwrap_or_else(|| crate::workspace::spec::tabs::title_for(&path));
        let host = cx.new(|cx| Dashboard::new(id, path.clone(), cx));
        let events = cx.subscribe_in(&host, window, |this, _, event, window, cx| match event {
            DashboardEvent::OpenSql { sql, title } => {
                this.open_query_tab(sql.clone(), Some(title.clone()), window, cx);
            }
        });
        self.tabs.push(WorkspaceTab::Dashboard(DashboardTab {
            id,
            title: title.clone().into(),
            path: path.clone(),
            host,
            stale: false,
            _events: events,
        }));
        self.active = self.tabs.len() - 1;
        self.note_recent(
            &path,
            crate::workspace::recents::RecentKind::Dashboard,
            &title,
            cx,
        );
        self.remember_dashboards();
        cx.notify();
    }

    /// Open a `.sql` file as a notebook tab; the same file twice is the same
    /// tab brought forward.
    pub fn open_notebook(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let existing = self.tabs.iter().position(|tab| {
            tab.as_notebook()
                .and_then(|notebook| notebook.path.as_deref())
                .is_some_and(|open| crate::storage::files::same_file(open, &path))
        });
        if let Some(ix) = existing {
            let title = self.tabs[ix].title().to_string();
            self.note_recent(
                &path,
                crate::workspace::recents::RecentKind::Notebook,
                &title,
                cx,
            );
            self.activate(ix, window, cx);
            return;
        }
        let title = crate::workspace::notebook::title_for(&path);
        self.note_recent(
            &path,
            crate::workspace::recents::RecentKind::Notebook,
            &title,
            cx,
        );
        self.push_notebook(Some(path), title, window, cx);
    }

    /// The `+` menu's "New notebook": one empty SQL cell, saved to a file
    /// the first time it is saved.
    pub fn new_notebook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_notebook(None, tr("notebook.untitled").to_string(), window, cx);
    }

    fn push_notebook(
        &mut self,
        path: Option<PathBuf>,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_id();
        let state = self.state.clone();
        let host = cx.new(|cx| Notebook::new(state, path.clone(), window, cx));
        let mut last = (false, false);
        let observe = cx.observe(&host, move |_, host, cx| {
            let host = host.read(cx);
            let now = (host.is_dirty(cx), host.is_running());
            if now != last {
                last = now;
                cx.notify();
            }
        });
        let events = cx.subscribe(
            &host,
            move |this, _, event: &NotebookEvent, cx| match event {
                NotebookEvent::SavedAs(path) => {
                    let untitled = tr("notebook.untitled");
                    let mut title = None;
                    if let Some(WorkspaceTab::Notebook(tab)) =
                        this.tabs.iter_mut().find(|tab| tab.id() == id)
                    {
                        // A tab still called "Untitled" takes the file's name; one
                        // the user named keeps it.
                        if tab.title.as_ref() == untitled {
                            tab.title = crate::workspace::notebook::title_for(path).into();
                        }
                        tab.path = Some(path.clone());
                        title = Some(tab.title.to_string());
                    }
                    if let Some(title) = title {
                        this.note_recent(
                            path,
                            crate::workspace::recents::RecentKind::Notebook,
                            &title,
                            cx,
                        );
                    }
                    this.remember_notebooks();
                    cx.notify();
                }
            },
        );
        self.tabs.push(WorkspaceTab::Notebook(NotebookTab {
            id,
            title: title.into(),
            path,
            host,
            _subscriptions: [observe, events],
        }));
        self.active = self.tabs.len() - 1;
        self.editor_shown = true;
        self.remember_notebooks();
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    /// Startup has reopened the remembered notebooks: from here on the open
    /// set is written whenever it changes.
    pub fn notebooks_restored(&mut self) {
        self.notebooks_restored = true;
        self.remember_notebooks();
    }

    /// Write the open notebooks that have a file down for the next launch.
    /// An untitled one has nowhere to be reopened from.
    pub(super) fn remember_notebooks(&self) {
        if !self.notebooks_restored || self.left {
            return;
        }
        let open: Vec<OpenDocument> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let notebook = tab.as_notebook()?;
                let path = notebook.path.clone()?;
                Some(OpenDocument::new(path, notebook.title.to_string()))
            })
            .collect();
        crate::workspace::notebook::remember(&open);
    }

    /// The `+` menu's "Open notebook…": a `.sql` file, from the system
    /// picker.
    pub fn pick_notebook_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr("notebook.picker.prompt").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                for path in paths {
                    if crate::workspace::notebook::is_notebook(&path) {
                        this.open_notebook(path, window, cx);
                    } else {
                        window.push_notification(
                            trf("notebook.picker.not_a_notebook", &[&path.to_string_lossy()]),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Note an opening in the sidebar's recent-documents list, and let the
    /// sidebar know its document groups changed.
    fn note_recent(
        &self,
        path: &Path,
        kind: crate::workspace::recents::RecentKind,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        crate::workspace::recents::add(path, kind, title);
        self.state
            .update(cx, |_, cx| cx.emit(crate::workspace::state::RecentsChanged));
    }

    /// Startup has reopened the remembered dashboards: from here on the
    /// open set is written whenever it changes, starting now.
    pub fn dashboards_restored(&mut self) {
        self.dashboards_restored = true;
        self.remember_dashboards();
    }

    /// Write the open dashboards down, so the next launch can put them back.
    pub(super) fn remember_dashboards(&self) {
        if !self.dashboards_restored || self.left {
            return;
        }
        let open: Vec<OpenDocument> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                tab.as_dashboard().map(|dashboard| {
                    OpenDocument::new(dashboard.path.clone(), dashboard.title.to_string())
                })
            })
            .collect();
        crate::workspace::spec::tabs::remember(&open);
    }

    /// Put `cells` at the end of a notebook — an open one, or a new one —
    /// bring it forward, and run the first SQL cell among them, so what came
    /// over shows what it showed where it came from.
    pub fn send_to_notebook(
        &mut self,
        to: Destination,
        cells: Vec<crate::workspace::notebook::Cell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cells.is_empty() {
            return;
        }
        if to == Destination::New {
            self.new_notebook(window, cx);
        }
        let id = match to {
            Destination::Tab(id) => id,
            Destination::New => match self.tabs.last() {
                Some(tab) => tab.id(),
                None => return,
            },
        };
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return;
        };
        let Some(host) = self.tabs[ix].as_notebook().map(|tab| tab.host.clone()) else {
            return;
        };
        self.activate(ix, window, cx);
        host.update(cx, |notebook, cx| notebook.append_cells(cells, window, cx));
    }

    /// Add `.dash` blocks — `make(name)`, under a name built from `base` that
    /// the dashboard has free — to an open dashboard, as an unsaved edit in
    /// its source, or to a new `.dash` file, asked for where, and opened.
    pub fn send_to_dashboard(
        &mut self,
        to: Destination,
        base: &str,
        make: impl FnOnce(&str) -> String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = match to {
            Destination::Tab(id) => id,
            Destination::New => {
                // A file of its own: nothing else is named there yet.
                let text = make(base);
                self.new_dashboard_file(text, window, cx);
                return;
            }
        };
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return;
        };
        let Some(host) = self.tabs[ix].as_dashboard().map(|tab| tab.host.clone()) else {
            return;
        };
        self.activate(ix, window, cx);
        let added = host.update(cx, |dashboard, cx| {
            dashboard.append_blocks(base, make, window, cx)
        });
        match added {
            Ok(()) => {
                window.push_notification(Notification::info(tr("notify.dash_blocks_added")), cx)
            }
            Err(error) => window.push_notification(Notification::error(error), cx),
        }
        cx.notify();
    }

    /// The `+` menu's "New dashboard…": a `.dash` file the system picker
    /// names, holding one text panel that says what to add, opened as a tab.
    /// A dashboard is a file from the start: its blocks are edited in it.
    pub fn new_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = starter_dashboard(tr("dashboard.new.starter"));
        self.new_dashboard_file(text, window, cx);
    }

    /// "New dashboard…" in a destination menu: `text` as a `.dash` file the
    /// system picker names, then open as a tab.
    fn new_dashboard_file(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_new_path(
            &crate::workspace::ui::save_database::start_directory(),
            Some(tr("dashboard.new.suggested_name")),
        );
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let path = if crate::workspace::spec::tabs::is_spec(&path) {
                path
            } else {
                path.with_extension(crate::workspace::spec::tabs::EXTENSION)
            };
            let written = path.clone();
            let result = smol::unblock(move || std::fs::write(&written, text)).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.open_dashboard(path, window, cx),
                Err(e) => window.push_notification(
                    Notification::error(trf(
                        "dashboard.save_failed",
                        &[&path.to_string_lossy(), &e.to_string()],
                    )),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// The `+` menu's "Open dashboard…": a `.dash` file, from the system
    /// picker. Anything else is refused with a note, not opened as data.
    pub fn pick_dashboard_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("dashboard.picker.prompt").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if crate::workspace::spec::tabs::is_spec(&path) {
                    this.open_dashboard(path, window, cx);
                } else {
                    window.push_notification(
                        trf("dashboard.picker.not_a_spec", &[&path.to_string_lossy()]),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// The notebooks and dashboards holding edits their files do not, as
    /// (tab id, title): what quitting or closing the window would lose.
    pub fn unsaved_documents(&self, cx: &App) -> Vec<(u64, String)> {
        self.tabs
            .iter()
            .filter(|tab| tab.is_dirty(cx))
            .map(|tab| (tab.id(), tab.title().to_string()))
            .collect()
    }

    /// Save the dashboard tab's source back to its file; `false` — with the
    /// reason notified — when the write failed.
    pub(super) fn save_dashboard(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self
            .tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .and_then(|tab| tab.as_dashboard())
            .map(|tab| tab.host.clone())
        else {
            return false;
        };
        match host.update(cx, |dashboard, cx| dashboard.save(cx)) {
            Ok(()) => true,
            Err(message) => {
                window.push_notification(Notification::error(message), cx);
                false
            }
        }
    }

    /// ⌘S saves the active dashboard's source or notebook, or a query tab's
    /// SQL to a `.sql` file.
    pub(super) fn save_spec_action(
        &mut self,
        _: &SaveSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.tabs.get(self.active) {
            Some(WorkspaceTab::Query(_)) => self.save_query_as_sql(window, cx),
            Some(tab) => {
                let tab_id = tab.id();
                self.save_tab(tab_id, false, window, cx);
            }
            None => {}
        }
    }

    /// Write the active query tab's whole text to a `.sql` file the user
    /// names in the save panel, which starts on the tab's title.
    pub(super) fn save_query_as_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) else {
            return;
        };
        let sql = tab.editor.read(cx).value().to_string();
        let name = sql_file_name(&tab.title);
        let rx = cx.prompt_for_new_path(
            &crate::workspace::ui::save_database::start_directory(),
            Some(&name),
        );
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let shown = path.to_string_lossy().into_owned();
            let result = smol::unblock(move || std::fs::write(&path, sql)).await;
            cx.update(|window, cx| match result {
                Ok(()) => window.push_notification(trf("notify.query_saved", &[&shown]), cx),
                Err(e) => window.push_notification(
                    Notification::error(trf("notify.query_save_failed", &[&shown, &e.to_string()])),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// Save a dashboard's source or a notebook's cells, then close the tab
    /// when `close` asks and the save went through. An untitled notebook asks
    /// where to save first, so its close waits for the answer.
    pub(super) fn save_tab(
        &mut self,
        tab_id: u64,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id() == tab_id) else {
            return;
        };
        match tab {
            WorkspaceTab::Query(_) => {}
            WorkspaceTab::Dashboard(_) => {
                if self.save_dashboard(tab_id, window, cx) && close {
                    self.close_tab_confirmed(tab_id, window, cx);
                }
            }
            WorkspaceTab::Notebook(tab) => {
                let host = tab.host.clone();
                let view = cx.entity().downgrade();
                host.update(cx, |notebook, cx| {
                    notebook.save(window, cx, move |window, cx| {
                        if close {
                            view.update(cx, |this, cx| {
                                this.close_tab_confirmed(tab_id, window, cx)
                            })
                            .ok();
                        }
                    })
                });
            }
        }
    }
}

/// Ask where, beside the spec by default, and write the dashboard there as
/// one HTML page. The page is rendered before the panel opens, so what is
/// saved is what was on screen when the button was pressed.
pub(super) fn export_dashboard_html(
    host: &Entity<Dashboard>,
    spec_path: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(page) = host.read(cx).export_html() else {
        window.push_notification(
            Notification::warning(tr("dashboard.export_html.not_ready")),
            cx,
        );
        return;
    };
    let directory = spec_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = spec_path
        .file_stem()
        .map(|stem| format!("{}.html", stem.to_string_lossy()))
        .unwrap_or_else(|| "dashboard.html".to_string());
    save_export(page, directory, name, window, cx);
}

/// The notebook toolbar's Export: the notebook as `format`, to a file the
/// system picker names, beside the notebook by default.
pub(super) fn export_notebook(
    host: &Entity<Notebook>,
    notebook_path: Option<&Path>,
    format: crate::workspace::notebook::export::Format,
    window: &mut Window,
    cx: &mut App,
) {
    let contents = host.read(cx).export(format, cx);
    let directory = notebook_path
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::workspace::ui::save_database::start_directory);
    let stem = notebook_path
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "notebook".to_string());
    let suffix = match format {
        crate::workspace::notebook::export::Format::Report => "-report",
        _ => "",
    };
    let name = format!("{stem}{suffix}.{}", format.extension());
    save_export(contents, directory, name, window, cx);
}

/// Write `contents` where the system picker says, starting in `directory`
/// with `name`, and say how it went.
fn save_export(
    contents: String,
    directory: PathBuf,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    let page = contents;
    let rx = cx.prompt_for_new_path(&directory, Some(&name));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let written = {
                let path = path.clone();
                smol::unblock(move || std::fs::write(&path, page)).await
            };
            cx.update(move |window, cx| {
                let shown = crate::storage::files::compact_home(&path.to_string_lossy());
                match written {
                    Ok(()) => window.push_notification(
                        Notification::info(trf("dashboard.export_html.done", &[&shown])),
                        cx,
                    ),
                    Err(e) => window.push_notification(
                        Notification::error(trf("dashboard.export_html.failed", &[&e.to_string()])),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
}

/// The save panel's starting name for a query tab titled `title`: the title
/// with what Windows refuses in a file name replaced, and `.sql` added.
pub(super) fn sql_file_name(title: &str) -> String {
    let stem: String = title
        .trim()
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let stem = stem.trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "query" } else { stem };
    if stem.to_ascii_lowercase().ends_with(".sql") {
        stem.to_string()
    } else {
        format!("{stem}.sql")
    }
}
