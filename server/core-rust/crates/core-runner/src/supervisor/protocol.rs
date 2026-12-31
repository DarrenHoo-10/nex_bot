use super::checkpoint::{Assembly, part_size};
use FailureCode::{InvalidFrame, SequenceGap};
use core_domain::{
    ports::{RunCommand, RunEvent, RunOutcome, RunSpec},
    session::v1::{Event, Snapshot, VERSION as SCHEMA},
};
use core_wire::runner::v1::*;
use std::collections::{HashMap, HashSet};

enum Reply {
    Tool(String),
    Media(u64, u32),
    Permit(Purpose),
    Context,
    Activation,
    Ack,
    Commit(Box<Delta>),
    Finish,
}

// Only a matching Ack makes these changes visible. Concurrent tool responses
// never get overwritten by a stale clone of the whole protocol state.
struct Delta {
    id: String,
    through: u64,
    head: String,
    consumed: Vec<String>,
    progress: u64,
    events: HashMap<String, (u64, i64)>,
    retained: HashSet<String>,
    summary_id: Option<String>,
    proposals: HashMap<String, (String, ToolCall)>,
    results: HashSet<String>,
}

#[derive(Default)]
pub struct Ids {
    // Reserve IDs globally, but allow references only along the selected
    // parent chain, including source boundaries cut from the engine's view.
    events: HashMap<String, Option<(u64, i64)>>,
    calls: HashSet<String>,
    inputs: HashMap<String, (u64, String)>,
}
impl Ids {
    pub fn history(snapshot: &Snapshot) -> Self {
        let mut ids = Self::default();
        let mut records = HashMap::with_capacity(snapshot.events.len());
        for record in &snapshot.events {
            records.insert(record.event_id.as_str(), record);
            ids.events.insert(record.event_id.clone(), None);
            ids.calls
                .extend(record.event.calls().map(|c| c.call_id.clone()));
            match &record.event {
                Event::Input {
                    input_seq,
                    request_hash,
                    ..
                } => {
                    ids.inputs
                        .insert(record.event_id.clone(), (*input_seq, request_hash.clone()));
                }
                Event::Redaction { event_ids, .. } => ids
                    .events
                    .extend(event_ids.iter().cloned().map(|id| (id, None))),
                Event::ToolResult(result) => {
                    ids.calls.insert(result.call_id.clone());
                }
                _ => (),
            }
        }
        for record in &snapshot.events {
            if let Event::Redaction { event_ids, .. } = &record.event {
                for id in event_ids {
                    ids.inputs.remove(id);
                }
            }
        }
        let mut head = Some(snapshot.checkpoint.branch_head.as_str());
        while let Some(record) = head.and_then(|id| records.remove(id)) {
            ids.events.insert(
                record.event_id.clone(),
                Some((record.seq, record.created_ms)),
            );
            head = record.parent_id.as_deref();
        }
        ids
    }
    fn position(&self, id: &str) -> Option<(u64, i64)> {
        self.events.get(id).copied().flatten()
    }
    fn add(&mut self, input: &Input) -> Result<(), FailureCode> {
        let identity = (input.seq, input.request_hash.clone());
        if input.event_id.is_empty() || input.request_hash.is_empty() {
            return Err(InvalidFrame);
        }
        if let Some(existing) = self.inputs.get(&input.event_id) {
            return if *existing == identity {
                Ok(())
            } else {
                Err(InvalidFrame)
            };
        }
        if self.events.contains_key(&input.event_id) {
            return Err(InvalidFrame);
        }
        self.inputs.insert(input.event_id.clone(), identity);
        Ok(())
    }
}

pub struct Protocol {
    conversation: String,
    branch: String,
    privacy_epoch: u64,
    base: String,
    through: u64,
    head: String,
    maintain: bool,
    model: String,
    max_tokens: u32,
    tools: HashSet<String>,
    invocation: Option<(String, Purpose)>,
    pending: HashMap<String, (u64, Reply)>,
    effects: HashMap<String, PendingState>,
    proposals: HashMap<String, (String, ToolCall)>,
    delivered: HashMap<String, ToolResult>,
    ids: Ids,
    // Immutable across Ack. through/head above are commit cursors.
    snapshot_head: String,
    snapshot_through: u64,
    run_water: u64,
    excerptable: HashSet<String>,
    retained: HashSet<String>,
    branch_seq: HashSet<u64>,
    prepared: Option<PreparedHandover>,
    summary_id: Option<String>,
    consumed: Vec<String>,
    progress_length: u64,
    unknown: bool,
    finishing: bool,
    pub completed: bool,
    assembly: Assembly,
    pub limit: usize,
}
impl Protocol {
    /// Suppress an exact replay that was already applied before the retained
    /// prefix. Sending it to a cold engine would project the same input twice.
    pub fn replayed(&self, input: &Input) -> bool {
        self.ids.events.contains_key(&input.event_id)
            && self.ids.inputs.contains_key(&input.event_id)
    }

    pub fn new(spec: &RunSpec, mut ids: Ids) -> Result<Self, FailureCode> {
        let cp = &spec.history.checkpoint;
        for input in &spec.start.inputs {
            ids.add(input)?;
        }
        let tools: HashSet<_> = spec.start.tools.iter().map(|t| t.name.clone()).collect();
        if tools.len() != spec.start.tools.len()
            || tools.contains("")
            || cp.pending_call_ids.len() != spec.pending_calls.len()
            || cp
                .pending_call_ids
                .iter()
                .any(|id| !spec.pending_calls.contains_key(id))
            || (spec.start.mode == Mode::Maintain && !spec.pending_calls.is_empty())
        {
            return Err(InvalidFrame);
        }
        Ok(Self {
            conversation: cp.conversation_id.clone(),
            branch: cp.branch_id.clone(),
            privacy_epoch: cp.privacy_epoch,
            base: spec.run_id.clone(),
            through: cp.through,
            head: cp.branch_head.clone(),
            maintain: spec.start.mode == Mode::Maintain,
            model: spec.start.model.clone(),
            max_tokens: spec.start.max_output_tokens,
            tools,
            invocation: None,
            pending: HashMap::new(),
            effects: spec.pending_calls.clone(),
            proposals: HashMap::new(),
            delivered: HashMap::new(),
            snapshot_head: cp.branch_head.clone(),
            snapshot_through: cp.through,
            run_water: spec
                .start
                .prepared_handover
                .as_ref()
                .map_or(cp.through, |p| cp.through.min(p.history_through)),
            excerptable: spec
                .history
                .events
                .iter()
                .filter(|r| r.excerptable())
                .map(|r| r.event_id.clone())
                .collect(),
            retained: spec
                .history
                .events
                .iter()
                .filter(|r| r.visible())
                .map(|r| r.event_id.clone())
                .collect(),
            branch_seq: ids.events.values().flatten().map(|(seq, _)| *seq).collect(),
            ids,
            prepared: spec.start.prepared_handover.clone(),
            summary_id: cp.summary_id.clone(),
            consumed: spec.history.consumed_input_ids.clone(),
            progress_length: spec.history.progress_length,
            unknown: false,
            finishing: false,
            completed: false,
            assembly: Assembly::default(),
            limit: MAX_FRAME_BYTES,
        })
    }

    fn validate(&self, id: String, s: &mut Snapshot) -> Result<Delta, FailureCode> {
        let cp = &s.checkpoint;
        if s.schema_version != SCHEMA
            || cp.schema_version != SCHEMA
            || s.anchor.is_some()
            || cp.conversation_id != self.conversation
            || cp.branch_id != self.branch
            || cp.privacy_epoch != self.privacy_epoch
            || cp.model != self.model
            || (self.maintain
                && (!s.consumed_input_ids.is_empty()
                    || !s.applied_input_ids.is_empty()
                    || s.progress_length != 0))
        {
            return Err(InvalidFrame);
        }
        let mut d = Delta {
            id,
            through: self.through,
            head: self.head.clone(),
            consumed: s.consumed_input_ids.clone(),
            progress: s.progress_length,
            events: HashMap::new(),
            retained: HashSet::new(),
            summary_id: self.summary_id.clone(),
            proposals: HashMap::new(),
            results: HashSet::new(),
        };
        let mut unresolved: HashSet<_> = self
            .effects
            .keys()
            .chain(self.proposals.keys())
            .chain(self.delivered.keys())
            .cloned()
            .collect();
        for record in &mut s.events {
            record
                .event
                .stamp(if matches!(record.event, Event::Excerpt { .. }) {
                    self.snapshot_through
                } else {
                    self.run_water
                });
            d.through = d.through.checked_add(1).ok_or(SequenceGap)?;
            record.check(d.through).map_err(|e| match e {
                core_domain::session::v1::SessionError::SequenceGap => SequenceGap,
                _ => InvalidFrame,
            })?;
            let eid = &record.event_id;
            if record.conversation_id != self.conversation
                || record.parent_id.as_ref() != Some(&d.head)
                || eid.is_empty()
                || self.ids.events.contains_key(eid)
                || d.events.contains_key(eid)
                || (self.ids.inputs.contains_key(eid)
                    && !matches!(record.event, Event::Input { .. }))
            {
                return Err(InvalidFrame);
            }
            let position = |id: &str| d.events.get(id).copied().or_else(|| self.ids.position(id));
            match &record.event {
                Event::Summary {
                    from,
                    through,
                    content,
                    ..
                } if [from, through].iter().all(|&&n| {
                    self.branch_seq.contains(&n) || (n > self.through && n < record.seq)
                }) && content.iter().all(|p| matches!(p, Content::Text { .. })) => {}
                Event::Excerpt {
                    content, target_id, ..
                } if (self.excerptable.contains(target_id) || d.retained.contains(target_id))
                    && content.iter().all(|c| matches!(c, Content::Text { .. })) => {}
                Event::Handover {
                    keep_from,
                    source_first_id,
                    source_last_id,
                    source_first_ms,
                    source_last_ms,
                    from,
                    through,
                    ..
                } if (self.retained.contains(keep_from) || d.retained.contains(keep_from))
                    && !source_first_id.is_empty()
                    && !source_last_id.is_empty()
                    && position(source_first_id) == Some((*from, *source_first_ms))
                    && position(source_last_id) == Some((*through, *source_last_ms)) => {}
                _ if self.maintain => return Err(InvalidFrame),
                Event::Input {
                    input_seq,
                    request_hash,
                    content,
                    ..
                } if self
                    .ids
                    .inputs
                    .get(eid)
                    .is_some_and(|(n, h)| n == input_seq && h == request_hash)
                    && content
                        .iter()
                        .all(|c| matches!(c, Content::Text { .. } | Content::Media(_))) => {}
                Event::Assistant { .. } | Event::ToolRequest(_) => {
                    if let Event::Assistant { content } = &record.event
                        && content.iter().any(|p| matches!(p, Content::ToolResult(_)))
                    {
                        return Err(InvalidFrame);
                    }
                    for call in record.event.calls() {
                        if call.call_id.is_empty()
                            || self.ids.calls.contains(&call.call_id)
                            || !unresolved.insert(call.call_id.clone())
                            || d.proposals
                                .insert(call.call_id.clone(), (eid.clone(), call.clone()))
                                .is_some()
                        {
                            return Err(InvalidFrame);
                        }
                    }
                }
                Event::ToolResult(result) => {
                    let key = &result.call_id;
                    let local = result.outcome == ToolOutcome::ValidationFailed
                        && result.media.is_empty()
                        && (d.proposals.contains_key(key) || self.proposals.contains_key(key));
                    if (!local && self.delivered.get(key) != Some(result))
                        || !unresolved.remove(key)
                        || self.effects.contains_key(key)
                        || !d.results.insert(key.clone())
                    {
                        return Err(InvalidFrame);
                    }
                }
                _ => return Err(InvalidFrame),
            }
            if matches!(record.event, Event::Summary { .. } | Event::Handover { .. }) {
                d.summary_id = Some(eid.clone());
            }
            if record.visible() {
                d.retained.insert(eid.clone());
            }
            d.events
                .insert(eid.clone(), (record.seq, record.created_ms));
            d.head.clone_from(eid);
        }
        if d.through != cp.through || d.head != cp.branch_head {
            return Err(SequenceGap);
        }
        if cp.summary_id != d.summary_id
            || cp.pending_call_ids.len() != unresolved.len()
            || cp.pending_call_ids.iter().any(|id| !unresolved.remove(id))
            || s.applied_input_ids.iter().any(|id| {
                !self.ids.inputs.contains_key(id)
                    || !(self.ids.events.contains_key(id) || d.events.contains_key(id))
            })
            || s.consumed_input_ids
                .iter()
                .any(|id| !s.applied_input_ids.contains(id) || cp.pending_input_ids.contains(id))
        {
            return Err(InvalidFrame);
        }
        Ok(d)
    }

    fn commit(&mut self, d: Delta) {
        self.base = d.id;
        self.head = d.head;
        self.branch_seq
            .extend(d.events.values().map(|(seq, _)| *seq));
        self.through = d.through;
        self.consumed = d.consumed;
        self.progress_length = d.progress;
        self.ids.events.extend(
            d.events
                .into_iter()
                .map(|(id, position)| (id, Some(position))),
        );
        self.summary_id = d.summary_id;
        // New deltas cannot contain redactions or structural records.
        self.excerptable.extend(d.retained.iter().cloned());
        self.retained.extend(d.retained);
        self.ids.calls.extend(d.proposals.keys().cloned());
        self.proposals.extend(d.proposals);
        for key in d.results {
            self.proposals.remove(&key);
            self.delivered.remove(&key);
        }
    }

    pub fn receive(&mut self, mut frame: Frame) -> Result<Option<RunEvent>, FailureCode> {
        if self.finishing
            || self.unknown
            || (self.assembly.active() && !matches!(frame.message, Message::Checkpoint(_)))
            || self
                .pending
                .values()
                .any(|(_, r)| matches!(r, Reply::Commit(_)))
        {
            return Err(InvalidFrame);
        }
        let key = frame.request_id.as_deref().unwrap_or_default();
        let mut assembled = None;
        if let Message::Compact(c) = &mut frame.message {
            let (head, water, epoch) = if matches!(c.compact_mode, CompactMode::ActivatePrepared) {
                let p = self.prepared.take().ok_or(InvalidFrame)?;
                if p.first_entry != c.first_entry || p.last_entry != c.last_entry {
                    return Err(InvalidFrame);
                }
                (p.branch_head, p.history_through, p.privacy_epoch)
            } else {
                (
                    self.snapshot_head.clone(),
                    if matches!(c.compact_mode, CompactMode::Prepare) {
                        self.snapshot_through
                    } else {
                        self.run_water
                    },
                    self.privacy_epoch,
                )
            };
            c.branch_head = head;
            c.history_through = water;
            c.privacy_epoch = epoch;
        }
        let reply = match &frame.message {
            Message::Checkpoint(chunk) => {
                if chunk.base_id.as_deref() != Some(&self.base) || chunk.checkpoint_id == self.base
                {
                    return Err(SequenceGap);
                }
                let Some(mut snapshot) =
                    self.assembly
                        .append(key, chunk.clone(), part_size(self.limit))?
                else {
                    return Ok(None);
                };
                let delta = self.validate(chunk.checkpoint_id.clone(), &mut snapshot)?;
                assembled = Some(RunEvent::Checkpoint {
                    seq: frame.seq,
                    request_id: key.to_owned(),
                    id: chunk.checkpoint_id.clone(),
                    snapshot: Box::new(snapshot),
                });
                Reply::Commit(Box::new(delta))
            }
            Message::ToolIntent { entry_id, proposal }
                if !self.maintain && self.tools.contains(&proposal.name) =>
            {
                let (source, saved) = self
                    .proposals
                    .remove(&proposal.call_id)
                    .ok_or(InvalidFrame)?;
                if *entry_id != source || *proposal != saved {
                    return Err(InvalidFrame);
                }
                self.effects
                    .insert(proposal.call_id.clone(), PendingState::Executing);
                Reply::Tool(proposal.call_id.clone())
            }
            Message::ToolLookup { call_id }
                if !self.maintain
                    && self.effects.contains_key(call_id)
                    && !self
                        .pending
                        .values()
                        .any(|(_, r)| matches!(r,Reply::Tool(id) if id==call_id)) =>
            {
                Reply::Tool(call_id.clone())
            }
            Message::ModelPermitRequest {
                model,
                max_tokens,
                purpose,
            } if *model == self.model
                && *max_tokens > 0
                && *max_tokens <= self.max_tokens
                && self.invocation.is_none()
                && !self
                    .pending
                    .values()
                    .any(|(_, r)| matches!(r, Reply::Permit(_)))
                && self.effects.is_empty()
                && self.proposals.is_empty()
                && self.delivered.is_empty()
                && (!self.maintain || *purpose == Purpose::Compact) =>
            {
                Reply::Permit(*purpose)
            }
            Message::MediaRead {
                limit,
                offset,
                attachment_ref,
            } if !attachment_ref.is_empty()
                && *limit > 0
                && *limit as usize <= part_size(self.limit)
                && *offset <= 32 * 1024 * 1024
                && self
                    .pending
                    .values()
                    .filter(|(_, r)| matches!(r, Reply::Media(..)))
                    .count()
                    < 4 =>
            {
                Reply::Media(*offset, *limit)
            }
            Message::HandoverContext { .. } => Reply::Context,
            Message::Compact(c) if !matches!(c.compact_mode, CompactMode::RecordFailure) => {
                let (first, start) = self.ids.position(&c.first_entry).ok_or(InvalidFrame)?;
                let (last, end) = self.ids.position(&c.last_entry).ok_or(InvalidFrame)?;
                if first > last || c.started_at != Some(start) || c.ended_at != Some(end) {
                    return Err(InvalidFrame);
                }
                if matches!(
                    c.compact_mode,
                    CompactMode::Activate | CompactMode::ActivatePrepared
                ) {
                    Reply::Activation
                } else {
                    Reply::Ack
                }
            }
            Message::HandoverDiscard => {
                self.prepared = None;
                Reply::Ack
            }
            Message::Compact(_) => Reply::Ack,
            Message::Usage(usage) => {
                if self.invocation.as_ref() != Some(&(usage.invoke_id.clone(), usage.purpose)) {
                    return Err(InvalidFrame);
                }
                self.invocation = None;
                if key.is_empty() {
                    return Ok(Some(RunEvent::Message(frame)));
                }
                Reply::Ack
            }
            Message::TextDelta { .. } if !self.maintain && key.is_empty() => {
                return Ok(Some(RunEvent::Message(frame)));
            }
            Message::Finish {
                consumed_input_ids,
                progress_length,
                output,
                ..
            } if self.pending.is_empty()
                && self.invocation.is_none()
                && self.effects.is_empty()
                && self.proposals.is_empty()
                && self.delivered.is_empty()
                && self.consumed == *consumed_input_ids
                && self.progress_length == *progress_length
                && (!self.maintain || output.is_empty()) =>
            {
                self.finishing = true;
                Reply::Finish
            }
            Message::Failure { code } => return Err(*code),
            _ => return Err(InvalidFrame),
        };
        if key.is_empty()
            || self.pending.len() >= 128
            || self
                .pending
                .insert(key.to_owned(), (frame.seq, reply))
                .is_some()
        {
            return Err(InvalidFrame);
        }
        Ok(Some(assembled.unwrap_or(RunEvent::Message(frame))))
    }

    pub fn command(&mut self, cmd: &RunCommand) -> Result<(), FailureCode> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        if let Message::AddInput(input) = &cmd.message
            && cmd.request_id.is_none()
            && !self.maintain
        {
            if self.pending.values().any(|(_,r)|matches!(r,Reply::Commit(d) if d.events.contains_key(&input.event_id) && !self.ids.inputs.contains_key(&input.event_id))){return Err(InvalidFrame)}
            return self.ids.add(input);
        }
        let key = cmd.request_id.as_ref().ok_or(InvalidFrame)?;
        if let Message::ToolPending { call_id, state } = &cmd.message {
            if !matches!(self.pending.get(key),Some((_,Reply::Tool(id))) if id==call_id) {
                return Err(InvalidFrame);
            }
            self.effects.insert(call_id.clone(), *state);
            return Ok(());
        }
        let (seq, reply) = self.pending.remove(key).ok_or(InvalidFrame)?;
        match (&cmd.message, reply) {
            (Message::ToolResult(result), Reply::Tool(id))
                if id == result.call_id && result.outcome != ToolOutcome::ValidationFailed =>
            {
                self.effects.remove(&id);
                self.unknown |= result.outcome == ToolOutcome::Unknown;
                self.delivered.insert(id, result.clone());
            }
            (
                Message::Ack {
                    seq: accepted,
                    committed_through,
                },
                r,
            ) if seq == *accepted => match r {
                Reply::Commit(delta) if *committed_through == delta.through => self.commit(*delta),
                Reply::Finish if *committed_through == self.through => self.completed = true,
                Reply::Ack if *committed_through == self.through => (),
                _ => return Err(SequenceGap),
            },
            (
                Message::ModelPermit {
                    invoke_id,
                    credential,
                    ..
                },
                Reply::Permit(purpose),
            ) if !invoke_id.is_empty() && !credential.is_empty() && self.invocation.is_none() => {
                self.invocation = Some((invoke_id.clone(), purpose));
            }
            (Message::MediaChunk { offset, data, eof }, Reply::Media(start, limit))
                if *offset == start =>
            {
                let bytes = STANDARD.decode(data).map_err(|_| InvalidFrame)?;
                if bytes.len() > limit as usize
                    || (bytes.is_empty() && (!*eof || start == 0))
                    || start + bytes.len() as u64 > 32 * 1024 * 1024
                {
                    return Err(InvalidFrame);
                }
            }
            (Message::HandoverInfo(_), Reply::Context)
            | (Message::Activated { .. }, Reply::Activation)
            | (
                Message::Failure { .. },
                Reply::Activation
                | Reply::Ack
                | Reply::Context
                | Reply::Media(..)
                | Reply::Permit(_),
            ) => (),
            _ => return Err(InvalidFrame),
        }
        Ok(())
    }

    pub fn outcome(&self, failure: FailureCode) -> RunOutcome {
        if self.completed {
            RunOutcome::Completed
        } else if self.unknown
            || failure == FailureCode::UnknownEffect
            || self
                .effects
                .values()
                .any(|state| *state == PendingState::Executing)
        {
            RunOutcome::UnknownEffect
        } else if self
            .effects
            .values()
            .any(|state| *state == PendingState::Approval)
        {
            RunOutcome::AwaitingApproval
        } else if failure == FailureCode::Cancelled {
            RunOutcome::Cancelled
        } else {
            RunOutcome::Recoverable(failure)
        }
    }
}
