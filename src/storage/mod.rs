//! Storage layer: where data is kept and how it is addressed. Local files
//! and folders, S3 objects, database files. Nothing here runs a query.
//!
//! Lowest layer: it may use the shared modules at the crate root and nothing
//! above it (`tests/layers.rs` holds every layer to that).

#[cfg(feature = "athena")]
pub(crate) mod aws;
pub(crate) mod duckdb_file;
pub(crate) mod epoch;
pub(crate) mod files;
pub(crate) mod history;
pub(crate) mod s3;
pub(crate) mod settings;
pub(crate) mod sources;
pub(crate) mod workspaces;
