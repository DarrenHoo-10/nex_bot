//! Durable canonical events. Workspace comes from the transaction, never the payload.
pub use core_wire::content::{Content, Delivery, ToolCall, ToolOutcome, ToolResult};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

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
        merged_summary_ids: Vec<String>,
        source_first_id: String,
        source_first_ms: i64,
        source_last_id: String,
        source_last_ms: i64,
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
    // Mirrors isKeptEntry in the adapter. A standalone withdrawal changes
    // visibility, but has no model message and cannot be a compaction boundary.
    fn visible(&self) -> bool {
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
    fn summary_range(&self) -> Option<RangeInclusive<u64>> {
        match self {
            Self::Summary { from, through, .. } | Self::Handover { from, through, .. } => {
                Some(*from..=*through)
            }
            _ => None,
        }
    }

    pub fn dependencies(&self) -> impl Iterator<Item = &str> {
        let (linked, blocks) = match self {
            Self::Handover {
                merged_summary_ids, ..
            } => (merged_summary_ids.as_slice(), &[][..]),
            Self::Summary { content, .. } => (&[][..], content.as_slice()),
            _ => (&[][..], &[][..]),
        };
        linked
            .iter()
            .map(String::as_str)
            .chain(blocks.iter().filter_map(|part| match part {
                Content::SummaryRef { event_id } => Some(event_id.as_str()),
                _ => None,
            }))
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

/// For D08 only. Pass a single conversation in parent-before-child order,
/// before projection. Old Pi compactions have no list of summaries read.
/// Inherit the closest compaction on the parent chain, never a sibling's.
pub fn link_legacy_handovers(events: &mut [SessionEvent]) -> Result<(), SessionError> {
    use std::collections::HashMap;
    let mut latest = HashMap::<&String, (usize, Option<usize>)>::new();
    let mut links = Vec::new();
    for (index, record) in events.iter().enumerate() {
        let previous = match record.parent_id.as_ref() {
            None if matches!(record.event, Event::SessionStart { .. }) => None,
            Some(id) => {
                let &(parent, previous) = latest.get(id).ok_or(SessionError::MissingParent)?;
                if events[parent].conversation_id != record.conversation_id
                    || events[parent].seq >= record.seq
                    || matches!(&record.event, Event::Branch { from_event_id, .. } if from_event_id != id)
                {
                    return Err(SessionError::MissingParent);
                }
                previous
            }
            _ => return Err(SessionError::MissingParent),
        };
        if let Event::Handover {
            merged_summary_ids, ..
        } = &record.event
            && merged_summary_ids.is_empty()
            && let Some(i) = previous
        {
            links.push((index, events[i].event_id.clone()));
        }
        let current = record.event.summary_range().map(|_| index).or(previous);
        if record.event_id.is_empty() || latest.insert(&record.event_id, (index, current)).is_some()
        {
            return Err(SessionError::SequenceGap);
        }
    }
    for (index, previous) in links {
        if let Event::Handover {
            merged_summary_ids, ..
        } = &mut events[index].event
        {
            merged_summary_ids.push(previous);
        }
    }
    Ok(())
}

/// Active branch only. Invalid records still constrain the start of a rebuild
/// without dependencies. A prepared summary may predate newer compactions.
#[derive(Clone, Default)]
pub struct SummaryLineage {
    // Prefix bounds over previous start positions, indexed by record seq.
    starts: Vec<(u64, RangeInclusive<u64>)>,
    valid: std::collections::HashMap<String, u64>,
}

impl SummaryLineage {
    fn remember(&mut self, seq: u64, from: u64) {
        let bounds = if let Some((_, prev)) = self.starts.last() {
            if prev.contains(&from) {
                return;
            }
            from.min(*prev.start())..=from.max(*prev.end())
        } else {
            from..=from
        };
        self.starts.push((seq, bounds));
    }

    fn covers_prefix(&self, range: RangeInclusive<u64>, water: u64) -> bool {
        let n = self.starts.partition_point(|(seq, _)| *seq <= water);
        self.starts[..n].last().is_none_or(|(_, bounds)| {
            range.contains(bounds.start()) && range.contains(bounds.end())
        })
    }

    pub fn proves<'a>(
        &self,
        range: RangeInclusive<u64>,
        water: u64,
        dependencies: impl Iterator<Item = &'a str>,
    ) -> bool {
        let mut dependencies = dependencies.peekable();
        if dependencies.peek().is_none() {
            return self.covers_prefix(range, water);
        }
        dependencies.all(|id| self.valid.get(id).is_some_and(|&seq| seq <= water))
    }

    /// Validate one proposed summary before exposing it to subsequent records.
    pub fn extend(&mut self, record: &SessionEvent) -> Result<(), SessionError> {
        let range = record
            .event
            .summary_range()
            .ok_or(SessionError::InvalidCoverage)?;
        let water = record
            .seq
            .checked_sub(1)
            .ok_or(SessionError::InvalidCoverage)?;
        if !self.proves(range.clone(), water, record.event.dependencies()) {
            return Err(SessionError::InvalidCoverage);
        }
        self.remember(record.seq, *range.start());
        self.valid.insert(record.event_id.clone(), record.seq);
        Ok(())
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
        self.project_with_lineage(prepared).map(drop)
    }

    /// Preserve the proof for validating future checkpoints, even when the
    /// last compaction or its predecessors no longer appear in the sent tail.
    pub fn project_with_lineage(
        &mut self,
        prepared: &mut Option<core_wire::runner::v1::PreparedHandover>,
    ) -> Result<SummaryLineage, SessionError> {
        use std::collections::{HashMap, HashSet};
        if self.anchor.is_some() {
            self.validate_anchor()?;
        }
        let cp = &self.checkpoint;
        let mut records = HashMap::with_capacity(self.events.len());
        let mut masked = HashMap::new();
        let mut epochs = HashSet::new();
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
                epochs.insert(*privacy_epoch);
                for id in event_ids {
                    let last = withdrawn_at.entry(id.clone()).or_insert(0u64);
                    if *last <= event.seq {
                        *last = event.seq;
                        masked.insert(id.clone(), *reason);
                    }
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
        // Each missing half carries the withdrawal of its counterpart. An
        // orphan with no withdrawal was already absent at its own sequence.
        let pending: HashSet<_> = cp.pending_call_ids.iter().cloned().collect();
        let mut hidden = HashMap::new();
        for (call, &i) in &calls {
            let request = &self.events[i];
            let result = results.get(call).map(|&j| &self.events[j]);
            let cause = withdrawn_at
                .get(&request.event_id)
                .copied()
                .max(result.and_then(|r| withdrawn_at.get(&r.event_id).copied()))
                .or_else(|| (result.is_none() && !pending.contains(call)).then_some(request.seq));
            if let Some(at) = cause {
                hidden.insert(call.clone(), at);
            }
        }
        for (call, &i) in &results {
            let result = &self.events[i];
            if let Some(at) = hidden
                .get(call)
                .copied()
                .or_else(|| (!calls.contains_key(call)).then_some(result.seq))
            {
                let cause = withdrawn_at.entry(result.event_id.clone()).or_insert(at);
                *cause = (*cause).max(at);
            }
        }
        self.checkpoint.pending_call_ids.retain(|id| {
            calls.contains_key(id) && !hidden.contains_key(id) && !results.contains_key(id)
        });

        let mut lineage = SummaryLineage::default();
        let mut invalid = std::collections::BTreeMap::<u64, u64>::new();
        let mut invalid_at = HashMap::new();
        let mut seen = HashSet::new();
        for record in &mut self.events {
            let id = &record.event_id;
            let seq = record.seq;
            let direct = withdrawn_at.get(id).copied();
            let mut partial = None;
            if let Event::Assistant { content } = &mut record.event {
                content.retain(|part| {
                    if let Content::ToolRequest(call) = part
                        && let Some(&at) = hidden.get(&call.call_id)
                    {
                        partial = partial.max(Some(at));
                        return false;
                    }
                    true
                });
            }
            let derived = match &record.event {
                Event::Summary { from, through, .. } | Event::Handover { from, through, .. } => {
                    let range_at = invalid
                        .range(*from..=*through)
                        .map(|(_, &at)| at)
                        .filter(|&at| at >= seq)
                        .max();
                    // Core already verified the anchor before removing its ancestors.
                    let dependency_at = if self.anchor.as_ref().is_some_and(|a| &a.summary_id == id)
                    {
                        None
                    } else if record.event.dependencies().next().is_none() {
                        (!lineage.covers_prefix(*from..=*through, seq)).then_some(seq)
                    } else {
                        record
                            .event
                            .dependencies()
                            .filter(|dep| !lineage.valid.contains_key(*dep))
                            .map(|dep| invalid_at.get(dep).copied().unwrap_or(seq))
                            .max()
                    };
                    lineage.remember(seq, *from);
                    range_at.max(dependency_at)
                }
                Event::Excerpt { target_id, .. } => invalid_at
                    .get(target_id)
                    .copied()
                    .or_else(|| (!seen.contains(target_id.as_str())).then_some(seq)),
                Event::ToolRequest(call) => hidden.get(&call.call_id).copied(),
                Event::Assistant { content } if content.is_empty() => partial,
                _ => None,
            };
            let cause = direct.max(derived);
            if let Some(at) = cause.max(partial) {
                invalid.insert(seq, at);
                invalid_at.insert(id.clone(), at);
            }
            if cause.is_some() {
                record.event = Event::Redaction {
                    event_ids: vec![id.clone()],
                    reason: masked.get(id).copied().unwrap_or(RedactionReason::Deleted),
                    privacy_epoch: self.checkpoint.privacy_epoch,
                };
                record.source_ref = None;
            } else if record.event.summary_range().is_some() {
                lineage.valid.insert(id.clone(), seq);
            }
            seen.insert(id.as_str());
        }
        if let Some(p) = prepared {
            let cp = &self.checkpoint;
            let find = |id: &str| self.events.iter().find(|r| r.event_id == id && r.visible());
            let proof = p.history_through <= cp.through
                && p.privacy_epoch <= cp.privacy_epoch
                && epochs.iter().filter(|&&e| e > p.privacy_epoch).count() as u64
                    == cp.privacy_epoch - p.privacy_epoch
                && find(&p.first_entry)
                    .zip(find(&p.last_entry))
                    .is_some_and(|(first, last)| {
                        lineage.proves(
                            first.seq..=last.seq,
                            p.history_through,
                            p.merged_summary_ids.iter().map(String::as_str),
                        ) && first.seq <= last.seq
                            && last.seq <= p.history_through
                            && first.created_ms == p.started_at
                            && last.created_ms == p.ended_at
                            && !invalid
                                .range(first.seq..=last.seq)
                                .any(|(_, at)| *at > p.history_through)
                    });
            if !proof {
                *prepared = None;
            }
        }
        self.cut_prefix(&calls)?;
        self.validate_anchor()?;
        Ok(lineage)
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
