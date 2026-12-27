//! Construction helpers used by the single local startup path.
pub mod feishu;
pub(crate) use channels::ReceiverGate;
mod channels;
pub use channels::{EdgeRequest, SignedEdge, SummaryModel, WorkspaceFinance, WorkspaceWecom};
