//! Durable canonical events. Workspace comes from the transaction, never the payload.
pub use core_wire::content::{Content, Delivery, ToolCall, ToolOutcome, ToolResult};
pub use core_wire::runner::v1::SummarySegment;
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
        role: NoticeRole,
        content: Vec<Content>,
    },
    Excerpt {
        #[serde(default)]
        history_through: u64,
        target_id: String,
        content: Vec<Content>,
    },
    Assistant {
        content: Vec<Content>,
    },
    ToolRequest(ToolCall),
    ToolResult(ToolResult),
    Summary {
        #[serde(default)]
        history_through: u64,
        from: u64,
        through: u64,
        content: Vec<Content>,
    },
    Branch {
        from_event_id: String,
        branch_id: String,
    },
    Handover {
        #[serde(default)]
        history_through: u64,
        source_first_id: String,
        source_first_ms: i64,
        source_last_id: String,
        source_last_ms: i64,
        from: u64,
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        segments: Vec<SummarySegment>,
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
pub enum NoticeRole {
    User,
    Assistant,
    System,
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

impl SessionEvent {
    // Even a visible placeholder must not be overwritten with an excerpt.
    pub fn excerptable(&self) -> bool {
        self.visible() && !matches!(self.event, Event::Redaction { .. })
    }

    // Mirrors isKeptEntry in the adapter. A standalone withdrawal changes
    // visibility, but has no model message and cannot be a compaction boundary.
    pub fn visible(&self) -> bool {
        match &self.event {
            Event::SessionStart { .. } | Event::Branch { .. } | Event::Excerpt { .. } => false,
            Event::Redaction {
                event_ids, reason, ..
            } => *reason != RedactionReason::Deleted && event_ids.contains(&self.event_id),
            _ => true,
        }
    }
}

impl Event {
    /// Written by Core from the snapshot used for generation, never from
    /// the engine's requested range or the commit-time high-water mark.
    pub fn stamp(&mut self, watermark: u64) {
        match self {
            Self::Summary {
                history_through, ..
            }
            | Self::Handover {
                history_through, ..
            }
            | Self::Excerpt {
                history_through, ..
            } => *history_through = watermark,
            _ => (),
        }
    }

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
        self.project_for(&mut None)
    }

    pub fn project_for(
        &mut self,
        prepared: &mut Option<core_wire::runner::v1::PreparedHandover>,
    ) -> Result<(), SessionError> {
        self.project_inner(prepared, true)
    }

    /// An explicit history reference may point behind the context cut.
    /// Apply the same lineage and privacy rules without cutting the prefix.
    pub fn project_history(&mut self) -> Result<(), SessionError> {
        self.project_inner(&mut None, false)
    }

    fn project_inner(
        &mut self,
        prepared: &mut Option<core_wire::runner::v1::PreparedHandover>,
        cut: bool,
    ) -> Result<(), SessionError> {
        use std::collections::{HashMap, HashSet};
        if self.anchor.is_some() {
            self.validate_anchor()?;
        }
        let cp = &self.checkpoint;
        let mut records = HashMap::with_capacity(self.events.len());
        let mut masked = HashMap::new();
        let mut root = false;
        let mut withdrawn_at = HashMap::new();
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
                    // Imported in-place deletions count at their own
                    // position. A later explicit withdrawal wins globally.
                    let last = withdrawn_at.entry(id.clone()).or_insert(0u64);
                    if *last <= event.seq {
                        *last = event.seq;
                        masked.insert(id.clone(), *reason);
                    }
                }
            }
            if self.anchor.is_none() && event.parent_id.is_none() {
                if root || !matches!(event.event, Event::SessionStart { .. }) {
                    return Err(SessionError::MissingParent);
                }
                root = true;
            }
            if records.insert(event.event_id.clone(), event).is_some() {
                return Err(SessionError::SequenceGap);
            }
        }
        if withdrawn_at.keys().any(|id| {
            records
                .get(id)
                .is_some_and(|e| matches!(e.event, Event::SessionStart { .. }))
        }) {
            return Err(SessionError::InvalidCoverage);
        }
        // Tombstones can live on a different branch from either half of
        // the exchange. Collect the latest explicit withdrawal per call
        // while the event map still includes every branch.
        let mut withdrawn_calls = HashMap::<String, u64>::new();
        for (id, &at) in &withdrawn_at {
            if let Some(record) = records.get(id) {
                let mut mark = |call: &str| {
                    let latest = withdrawn_calls.entry(call.to_owned()).or_default();
                    *latest = (*latest).max(at);
                };
                for request in record.event.calls() {
                    mark(&request.call_id);
                }
                if let Event::ToolResult(result) = &record.event {
                    mark(&result.call_id);
                }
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
        // Orphans are hidden but do not manufacture a new withdrawal.
        let pending: HashSet<_> = cp.pending_call_ids.iter().cloned().collect();
        let mut hidden = HashMap::new();
        for call in calls.keys() {
            let cause = withdrawn_calls
                .get(call)
                .copied()
                .or_else(|| (!results.contains_key(call) && !pending.contains(call)).then_some(0));
            if let Some(at) = cause {
                hidden.insert(call.clone(), at);
            }
        }
        for call in results.keys() {
            if !calls.contains_key(call) {
                hidden.insert(
                    call.clone(),
                    withdrawn_calls.get(call).copied().unwrap_or(0),
                );
            }
        }
        self.checkpoint.pending_call_ids.retain(|id| {
            calls.contains_key(id) && !hidden.contains_key(id) && !results.contains_key(id)
        });

        let cp = &self.checkpoint;
        // Redactions are global, but only IDs encountered on this parent
        // chain contribute to the high-water mark. Check an event *before*
        // adding its own withdrawal, so descendants alone inherit that hit.
        let mut latest = 0;
        let mut target_hits = HashMap::new();
        for record in &mut self.events {
            let id = &record.event_id;
            let direct = withdrawn_at.get(id).copied();
            let mut paired = match &record.event {
                Event::ToolRequest(c) => hidden.get(&c.call_id).copied(),
                Event::ToolResult(r) => hidden.get(&r.call_id).copied(),
                _ => None,
            };
            if let Event::Assistant { content } = &mut record.event {
                content.retain(|part| {
                    if let Content::ToolRequest(call) = part
                        && let Some(&hit) = hidden.get(&call.call_id)
                    {
                        paired = paired.max(Some(hit));
                        return false;
                    }
                    true
                });
            }
            let stale = match &record.event {
                Event::Summary {
                    history_through, ..
                }
                | Event::Handover {
                    history_through, ..
                } => latest > *history_through,
                Event::Excerpt {
                    target_id,
                    history_through,
                    ..
                } => target_hits
                    .get(target_id)
                    .is_none_or(|hit| *hit > *history_through),
                Event::ToolRequest(_) | Event::ToolResult(_) => paired.is_some(),
                Event::Assistant { content } => content.is_empty() && paired.is_some(),
                _ => false,
            };
            // A projected tombstone already reflects the whole conversation.
            // On a second pass the selected branch may still contain an older
            // withdrawal, but not the newer one on a sibling branch.
            let projected = matches!(&record.event, Event::Redaction{event_ids,privacy_epoch,..}
                if *privacy_epoch==cp.privacy_epoch && event_ids.contains(id));
            if !projected && (direct.is_some() || stale) {
                record.event = Event::Redaction {
                    event_ids: vec![id.clone()],
                    // A trailing Forgotten withdrawal may name both the
                    // visible message and already deleted derived events.
                    reason: if matches!(
                        record.event,
                        Event::Redaction {
                            reason: RedactionReason::Deleted,
                            ..
                        }
                    ) {
                        RedactionReason::Deleted
                    } else {
                        masked.get(id).copied().unwrap_or(RedactionReason::Deleted)
                    },
                    privacy_epoch: cp.privacy_epoch,
                };
                record.source_ref = None;
            }
            // A stripped tool changes excerpts of its enclosing assistant,
            // even if the assistant still contains text or other calls.
            if record.excerptable() {
                target_hits.insert(id.clone(), paired.unwrap_or(0));
            }
            latest = latest.max(direct.max(paired).unwrap_or(0));
        }
        // Check the complete path including events added *after* preparing.
        // Otherwise min(run, preparation) could poison every subsequent run.
        if let Some(p) = prepared
            && (latest > p.history_through
                || !self.events.iter().any(|e| e.event_id == p.branch_head))
        {
            *prepared = None;
        }
        if cut {
            self.cut_prefix(&calls)?;
        }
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
        while cut < at && !self.events[cut].visible() {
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
