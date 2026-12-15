//! Workspace layer: where people and agents work. The window (SQL editor,
//! notebooks, dashboards), the command line an agent drives, projects, and
//! what the app remembers between runs.
//!
//! Top layer: it may use every layer below it.

pub(crate) mod app;
pub(crate) mod cli;
pub(crate) mod crash;
pub(crate) mod handoff;
pub(crate) mod html_page;
pub(crate) mod metrics_cli;
pub(crate) mod model_meanings;
pub(crate) mod notebook;
pub(crate) mod project;
pub(crate) mod query_tabs;
pub(crate) mod recents;
pub(crate) mod remote;
pub(crate) mod schema_cli;
pub(crate) mod semantic;
pub(crate) mod setup;
pub(crate) mod spec;
pub(crate) mod state;
pub(crate) mod ui;
pub mod update;
