//! Durable canonical events. Workspace comes from the transaction, never the payload.
pub use core_wire::content::{Content, Delivery, ToolCall, ToolOutcome, ToolResult};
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
        input_seq: u64,
        request_hash: String,
        delivery: Delivery,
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
        from: u64,
        summary: String,
        checkpoint: String,
        episode: Option<String>,
        keep_from: String,
        through: u64,
    },
    Redaction {
        event_ids: Vec<String>,
        reason: RedactionReason,
        privacy_epoch: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub conversation_id: String,
    pub through: u64,
    pub branch_id: String,
    pub branch_head: String,
    pub privacy_epoch: u64,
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
        if let Event::Summary { from, through, .. } | Event::Handover { from, through, .. } =
            self.event
            && (from > through || through >= self.seq)
        {
            return Err(SessionError::InvalidCoverage);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RedactionReason {
    Forgotten,
    Replaced,
    Deleted,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub events: Vec<SessionEvent>,
    pub checkpoint: Checkpoint,
    pub applied_input_ids: Vec<String>,
    pub consumed_input_ids: Vec<String>,
    pub progress_length: u64,
}

impl Snapshot {
    /// Walk only the selected lineage. Revocations on any branch still apply.
    /// Never send a revoked body (including an affected summary) to an engine.
    pub fn project(&mut self) -> Result<(), SessionError> {
        use std::collections::{HashMap, HashSet};
        let mut records = HashMap::new();
        let mut masked = HashMap::new();
        for event in self.events.drain(..) {
            event.check(event.seq)?;
            if event.conversation_id != self.checkpoint.conversation_id
                || event.seq > self.checkpoint.through
                || event.event_id.is_empty()
            {
                return Err(SessionError::InvalidCoverage);
            }
            if let Event::Redaction {
                event_ids,
                reason,
                privacy_epoch,
            } = &event.event
            {
                if *privacy_epoch > self.checkpoint.privacy_epoch {
                    return Err(SessionError::InvalidCoverage);
                }
                for id in event_ids {
                    masked.insert(id.clone(), *reason);
                }
            }
            if records.insert(event.event_id.clone(), event).is_some() {
                return Err(SessionError::SequenceGap);
            }
        }
        let mut next = Some(self.checkpoint.branch_head.clone());
        while let Some(id) = next {
            let event = records.remove(&id).ok_or(SessionError::MissingParent)?;
            if self
                .events
                .last()
                .is_some_and(|child| child.seq <= event.seq)
            {
                return Err(SessionError::SequenceGap);
            }
            next = event.parent_id.clone();
            if let Event::Branch { from_event_id, .. } = &event.event
                && next.as_ref() != Some(from_event_id)
            {
                return Err(SessionError::MissingParent);
            }
            self.events.push(event);
        }
        self.events.reverse();
        if !matches!(
            self.events.first().map(|e| &e.event),
            Some(Event::SessionStart { .. })
        ) {
            return Err(SessionError::MissingParent);
        }
        if let Some(branch) = self
            .events
            .iter()
            .rev()
            .find_map(|record| match &record.event {
                Event::Branch { branch_id, .. } => Some(branch_id),
                _ => None,
            })
            && branch != &self.checkpoint.branch_id
        {
            return Err(SessionError::InvalidCoverage);
        }
        let mut invalid = Vec::new();
        let mut calls = HashSet::new();
        for event in &mut self.events {
            let stale = match &event.event {
                Event::Summary { from, through, .. } | Event::Handover { from, through, .. } => {
                    invalid.iter().any(|seq| (*from..=*through).contains(seq))
                }
                _ => false,
            };
            if stale || masked.contains_key(&event.event_id) {
                invalid.push(event.seq);
                // Retain the link as a tombstone so descendants keep their ids.
                event.event = Event::Redaction {
                    event_ids: vec![event.event_id.clone()],
                    reason: masked
                        .get(&event.event_id)
                        .copied()
                        .unwrap_or(RedactionReason::Forgotten),
                    privacy_epoch: self.checkpoint.privacy_epoch,
                };
                if self.checkpoint.summary_id.as_ref() == Some(&event.event_id) {
                    self.checkpoint.summary_id = None;
                }
                event.source_ref = None;
                continue;
            }
            match &event.event {
                Event::ToolRequest(call) => {
                    if !calls.insert(call.call_id.clone()) {
                        return Err(SessionError::DuplicateCall);
                    }
                }
                Event::Assistant { content } => {
                    for part in content {
                        if let Content::ToolRequest(call) = part
                            && !calls.insert(call.call_id.clone())
                        {
                            return Err(SessionError::DuplicateCall);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
