//! Durable canonical events. Workspace comes from the transaction, never the payload.
pub use core_wire::content::{Content, ToolCall, ToolResult};
use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 1;

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionEvent {
    pub conversation_id: String,
    pub seq: u64,
    pub event_id: String,
    pub parent_id: Option<String>,
    pub schema_version: u16,
    #[serde(flatten)]
    pub event: Event,
    pub source_ref: Option<String>,
    pub created_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum Event {
    SessionStart {
        model: String,
    },
    Input {
        content: Vec<Content>,
    },
    Assistant {
        content: Vec<Content>,
    },
    ToolRequest(ToolCall),
    ToolResult(ToolResult),
    Summary {
        from: u64,
        through: u64,
        content: Vec<Content>,
    },
    Branch {
        from_event_id: String,
        branch_id: String,
    },
    Handover {
        to_conversation_id: String,
        through: u64,
    },
    Redaction {
        event_ids: Vec<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub conversation_id: String,
    pub through: u64,
    pub branch_head: String,
    pub summary_id: Option<String>,
    pub model: String,
    pub pending_call_ids: Vec<String>,
    pub pending_input_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionError {
    UnsupportedVersion,
    SequenceGap,
    MissingParent,
    DuplicateCall,
    InvalidCoverage,
}

impl SessionEvent {
    pub fn check(&self, next: u64) -> Result<(), SessionError> {
        if self.schema_version != VERSION {
            return Err(SessionError::UnsupportedVersion);
        }
        if self.seq != next {
            return Err(SessionError::SequenceGap);
        }
        if let Event::Summary { from, through, .. } = self.event
            && (from > through || through >= self.seq)
        {
            return Err(SessionError::InvalidCoverage);
        }
        Ok(())
    }
}
