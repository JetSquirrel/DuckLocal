//! Compute layer: where a query runs and what it costs. Today that is the
//! embedded DuckDB connection, the statements it runs, the limits put on
//! them, and the work done on results (profiles, overviews). Remote
//! execution targets join this layer (`docs/adr/0001-*`).
//!
//! It may use storage and the shared modules, never context or workspace.

#[cfg(feature = "athena")]
pub(crate) mod athena;
pub(crate) mod catalog;
pub(crate) mod databases;
pub(crate) mod db;
pub(crate) mod encrypted;
pub(crate) mod engine;
pub(crate) mod excel;
pub(crate) mod execution;
pub(crate) mod extensions;
pub(crate) mod overview;
pub(crate) mod overview_cache;
pub(crate) mod parse;
pub(crate) mod profile;
pub(crate) mod provider;
pub(crate) mod query;
pub(crate) mod restricted;
pub(crate) mod script;
