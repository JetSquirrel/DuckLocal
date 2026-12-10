//! Context layer: what the data means and what the analysis is about.
//!
//! - **Intent**, the analysis's goal. It has no code of its own yet: today it
//!   lives in a notebook's Markdown cells and a project's manifest.
//! - **Semantic**, metrics and their business meaning: the Ossie model,
//!   compiled to SQL.
//! - **Catalog**, the data and what is known about it: schemas, what the
//!   connection reaches, and what a statement reads.
//!
//! It may use compute, storage and the shared modules, never workspace.

pub(crate) mod catalog;
pub(crate) mod semantic;
