//! Local execution boundary. Process lifecycle belongs to the supervisor.
pub mod supervisor;
pub mod transport;
pub use core_domain::ports::{RunHandle, RunSpec, Runner};
pub mod tools;
