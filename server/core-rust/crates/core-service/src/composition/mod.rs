//! Construction helpers used by the single local startup path.
mod channels;
pub mod feishu;
pub mod probes;
#[cfg(feature = "compose-fixtures")]
pub use channels::registry_peer;
pub use channels::{EdgeRequest, SignedEdge, SummaryModel, WorkspaceFinance, WorkspaceWecom};
