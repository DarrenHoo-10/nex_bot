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
    Notice {
        content: Vec<Content>,
    },
    Excerpt {
        target_id: String,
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
    pub schema_version: u16,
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
    pub schema_version: u16,
    pub anchor: Option<Anchor>,
    pub events: Vec<SessionEvent>,
    pub checkpoint: Checkpoint,
    pub applied_input_ids: Vec<String>,
    pub consumed_input_ids: Vec<String>,
    pub progress_length: u64,
}

/// Proof of the cut selected by Core, never an engine-supplied replacement root.
#[derive(Clone, Serialize, Deserialize)]
pub struct Anchor {
    pub parent_id: String,
    pub parent_seq: u64,
    pub first_id: String,
    pub summary_id: String,
    pub summary_seq: u64,
    pub through: u64,
    pub privacy_epoch: u64,
    pub branch_id: String,
}

impl Event {
    pub fn calls(&self) -> impl Iterator<Item = &ToolCall> {
        let (single, parts) = match self {
            Self::ToolRequest(c) => (Some(c), &[][..]),
            Self::Assistant { content } => (None, content.as_slice()),
            _ => (None, &[][..]),
        };
        single
            .into_iter()
            .chain(parts.iter().filter_map(|part| match part {
                Content::ToolRequest(c) => Some(c),
                _ => None,
            }))
    }
}

impl Snapshot {
    pub fn validate_anchor(&self) -> Result<(), SessionError> {
        let cp = &self.checkpoint;
        if self.schema_version != VERSION || cp.schema_version != VERSION {
            return Err(SessionError::UnsupportedVersion);
        }
        let first = self.events.first().ok_or(SessionError::MissingParent)?;
        if let Some(anchor) = &self.anchor {
            if anchor.privacy_epoch != cp.privacy_epoch
                || anchor.through != cp.through
                || anchor.branch_id != cp.branch_id
                || anchor.first_id != first.event_id
                || first.parent_id.as_ref() != Some(&anchor.parent_id)
                || first.seq <= anchor.parent_seq
                || cp.summary_id.as_ref() != Some(&anchor.summary_id)
                || !self.events.iter().any(|e| {
                    e.event_id == anchor.summary_id
                        && e.seq == anchor.summary_seq
                        && matches!(e.event, Event::Summary { .. } | Event::Handover { .. })
                })
            {
                return Err(SessionError::InvalidCoverage);
            }
        } else if first.parent_id.is_some() || !matches!(first.event, Event::SessionStart { .. }) {
            return Err(SessionError::MissingParent);
        }
        if self
            .events
            .last()
            .is_none_or(|event| event.event_id != cp.branch_head || event.seq > cp.through)
            || self.events.windows(2).any(|pair| {
                pair[1].parent_id.as_ref() != Some(&pair[0].event_id) || pair[1].seq <= pair[0].seq
            })
        {
            return Err(SessionError::MissingParent);
        }
        Ok(())
    }

    /// Resolve revocations across branches before cutting any covered prefix.
    pub fn project(&mut self) -> Result<(), SessionError> {
        use std::collections::{HashMap, HashSet};
        if self.anchor.is_some() {
            self.validate_anchor()?;
        }
        let cp = &self.checkpoint;
        let mut records = HashMap::with_capacity(self.events.len());
        let mut masked = HashMap::new();
        for event in self.events.drain(..) {
            event.check(event.seq)?;
            if event.conversation_id != cp.conversation_id
                || event.seq > cp.through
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
                if *privacy_epoch > cp.privacy_epoch {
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
        let mut next = Some(cp.branch_head.clone());
        while let Some(id) = next {
            if self.anchor.as_ref().is_some_and(|a| a.parent_id == id) {
                break;
            }
            let record = records.remove(&id).ok_or(SessionError::MissingParent)?;
            next = record.parent_id.clone();
            if let Event::Branch { from_event_id, .. } = &record.event
                && next.as_ref() != Some(from_event_id)
            {
                return Err(SessionError::MissingParent);
            }
            self.events.push(record);
        }
        self.events.reverse();
        self.validate_anchor()?;
        if let Some(branch) = self.events.iter().rev().find_map(|e| match &e.event {
            Event::Branch { branch_id, .. } => Some(branch_id),
            _ => None,
        }) && branch != &cp.branch_id
        {
            return Err(SessionError::InvalidCoverage);
        }

        // A deleted half of a tool exchange must not turn the other half into a
        // new proposal. Also handle pre-existing tombstones without a call id.
        let mut calls = HashMap::new();
        let mut results = HashMap::new();
        for (index, record) in self.events.iter().enumerate() {
            for call in record.event.calls() {
                if calls.insert(call.call_id.clone(), index).is_some() {
                    return Err(SessionError::DuplicateCall);
                }
            }
            if let Event::ToolResult(result) = &record.event
                && results.insert(result.call_id.clone(), index).is_some()
            {
                return Err(SessionError::DuplicateCall);
            }
        }
        let ids: Vec<_> = self.events.iter().map(|e| e.event_id.clone()).collect();
        let pending: HashSet<_> = cp.pending_call_ids.iter().cloned().collect();
        let mut hidden = HashSet::new();
        for (call, &i) in &calls {
            if masked.contains_key(&ids[i])
                || results
                    .get(call)
                    .is_some_and(|&j| masked.contains_key(&ids[j]))
                || (!results.contains_key(call) && !pending.contains(call))
            {
                hidden.insert(call.clone());
            }
        }
        for (call, &i) in &results {
            if hidden.contains(call) || !calls.contains_key(call) {
                masked
                    .entry(ids[i].clone())
                    .or_insert(RedactionReason::Deleted);
            }
        }
        self.checkpoint.pending_call_ids.retain(|id| {
            calls.contains_key(id) && !hidden.contains(id) && !results.contains_key(id)
        });
        let mut invalid = std::collections::BTreeSet::new();
        for record in &mut self.events {
            let stale = match &mut record.event {
                Event::Summary { from, through, .. } | Event::Handover { from, through, .. } => {
                    invalid.range(*from..=*through).next().is_some()
                }
                Event::Excerpt { target_id, .. } => masked.contains_key(target_id),
                Event::ToolRequest(call) => hidden.contains(&call.call_id),
                Event::Assistant { content } => {
                    let before = content.len();
                    content.retain(|part| !matches!(part,Content::ToolRequest(call) if hidden.contains(&call.call_id)));
                    if content.len() != before {
                        invalid.insert(record.seq);
                    }
                    content.is_empty() && before != 0
                }
                _ => false,
            };
            if stale || masked.contains_key(&record.event_id) {
                invalid.insert(record.seq);
                let reason = *masked
                    .entry(record.event_id.clone())
                    .or_insert(RedactionReason::Deleted);
                record.event = Event::Redaction {
                    event_ids: vec![record.event_id.clone()],
                    reason,
                    privacy_epoch: self.checkpoint.privacy_epoch,
                };
                record.source_ref = None;
            }
        }
        self.cut_prefix(&calls)?;
        self.validate_anchor()
    }

    fn cut_prefix(
        &mut self,
        calls: &std::collections::HashMap<String, usize>,
    ) -> Result<(), SessionError> {
        let cp = &mut self.checkpoint;
        let Some((at, summary)) = self
            .events
            .iter()
            .enumerate()
            .rev()
            .find(|(_, e)| matches!(e.event, Event::Summary { .. } | Event::Handover { .. }))
        else {
            cp.summary_id = None;
            return Ok(());
        };
        let summary_id = summary.event_id.clone();
        let summary_seq = summary.seq;
        let mut cut = match &summary.event {
            Event::Summary { through, .. } => self.events.partition_point(|e| e.seq <= *through),
            Event::Handover { keep_from, .. } => self
                .events
                .iter()
                .position(|r| &r.event_id == keep_from)
                .filter(|i| *i <= at)
                .ok_or(SessionError::InvalidCoverage)?,
            _ => return Err(SessionError::InvalidCoverage),
        };
        while cut < at
            && matches!(
                self.events[cut].event,
                Event::Branch { .. }
                    | Event::Redaction {
                        reason: RedactionReason::Deleted,
                        ..
                    }
            )
        {
            cut += 1;
        }
        // Keep both halves when a tail starts inside a tool exchange.
        for index in (0..self.events.len()).rev() {
            let record = &self.events[index];
            if index >= cut
                && let Event::ToolResult(result) = &record.event
                && let Some(&source) = calls.get(&result.call_id)
            {
                cut = cut.min(source);
            }
            if cp.pending_input_ids.contains(&record.event_id)
                || record
                    .event
                    .calls()
                    .any(|c| cp.pending_call_ids.contains(&c.call_id))
            {
                cut = cut.min(index);
            }
        }
        let first = self.events[cut].event_id.clone();
        if let Event::Handover { keep_from, .. } = &mut self.events[at].event {
            *keep_from = first;
        }
        cp.summary_id = Some(summary_id.clone());
        if cut > 0 {
            let parent = &self.events[cut - 1];
            self.anchor = Some(Anchor {
                parent_id: parent.event_id.clone(),
                parent_seq: parent.seq,
                first_id: self.events[cut].event_id.clone(),
                summary_id,
                summary_seq,
                through: cp.through,
                privacy_epoch: cp.privacy_epoch,
                branch_id: cp.branch_id.clone(),
            });
            self.events.drain(..cut);
        }
        Ok(())
    }
}
