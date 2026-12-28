//! PG schema history is maintained by SQLx, not the SQLite version table.
use crate::import::{Disposition, Mapping};
pub const TABLES: &[Mapping] = &[Mapping::omit("schema_migrations", Disposition::Skip)];
