use core_domain::access::WorkspaceId;
pub use core_domain::access::{EffectKey, RequestHash};
pub use core_domain::ports::Effect;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Cursor(pub u64);

#[derive(Clone)]
pub struct Change {
    pub kind: String,
    pub created_ms: i64,
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub enum InputScope {
    /// Main and topic messages share one bot/client-id namespace.
    Bot(String),
    Conversation(String),
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct InputKey {
    pub scope: InputScope,
    pub client_id: String,
}

#[derive(Clone, Eq, PartialEq)]
pub struct InputReceipt {
    pub task_id: Option<String>,
    pub conversation_id: String,
    pub message_id: Option<String>,
}

#[derive(Clone, Eq, PartialEq)]
pub enum ReceiptState {
    Reserved,
    Replay(InputReceipt),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectState {
    Ready,
    Claimed,
    Sending,
    Sent,
    Unknown,
    Cancelled,
    Failed,
}

impl EffectState {
    /// Only an expired claim that never entered sending can be retried.
    pub fn after_interruption(self) -> Self {
        match self {
            Self::Claimed => Self::Ready,
            Self::Sending => Self::Unknown,
            state => state,
        }
    }
}

/// Only a confirmed commit may wake a subscriber or acknowledge an input.
pub struct Committed {
    pub wid: WorkspaceId,
    /// Only a sequence published by this transaction. No sequence is reserved
    /// for a pending refresh, an idempotent replay or an edge transaction.
    pub cursor: Option<Cursor>,
    pub effects: Vec<EffectKey>,
}
