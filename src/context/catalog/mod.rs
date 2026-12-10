//! Catalog: the data and what is known about it. Schemas, the databases and
//! sources the connection reaches, and what a statement reads.

pub(crate) mod connections;
pub(crate) mod lineage;
pub(crate) mod schema;
