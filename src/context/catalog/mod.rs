//! Catalog: what is known about the data. How far the databases and sources
//! the connection reaches are, and what a statement reads. Reading the
//! connection's own catalog is compute's (`compute::catalog`).

pub(crate) mod connections;
pub(crate) mod lineage;
