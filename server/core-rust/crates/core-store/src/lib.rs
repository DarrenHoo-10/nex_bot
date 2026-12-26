//! Scoped persistence contracts shared by the production store and fixtures.
pub mod domains;
pub mod events;
pub mod postgres;
pub mod scope;

#[cfg(feature = "test-support")]
pub mod test_support;

pub use scope::{ReadTx, Store, WriteTx};
