use super::checkpoint::Assembly;
use FailureCode::{InvalidFrame, SequenceGap};
use core_domain::ports::{RunCommand, RunEvent, RunOutcome, RunSpec};
use core_domain::session::v1::Event;
use core_wire::runner::v1::*;
use std::collections::{HashMap, HashSet};

enum Reply {
    Tool(String),
    Media,
    Permit(Purpose),
    Context,
    Activation,
    Ack,
    Commit(String, u64),
    Finish,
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
    invocation: Option<(String, Purpose)>,
    pending: HashMap<String, (u64, Reply)>,
    effects: HashMap<String, PendingState>,
    proposals: HashMap<String, (String, ToolCall)>,
    seen: HashSet<String>,
    consumed: Vec<String>,
    progress_length: u64,
    unknown: bool,
    finishing: bool,
    pub completed: bool,
    assembly: Assembly,
}

impl Protocol {
    pub fn new(spec: &RunSpec) -> Self {
        let cp = &spec.history.checkpoint;
        Self {
            conversation: cp.conversation_id.clone(),
            branch: cp.branch_id.clone(),
            privacy_epoch: cp.privacy_epoch,
            base: spec.run_id.clone(),
            through: cp.through,
            head: cp.branch_head.clone(),
            maintain: spec.start.mode == Mode::Maintain,
            model: spec.start.model.clone(),
            max_tokens: spec.start.max_output_tokens,
            invocation: None,
            pending: HashMap::new(),
            effects: cp
                .pending_call_ids
                .iter()
                .map(|id| (id.clone(), PendingState::Executing))
                .collect(),
            proposals: HashMap::new(),
            seen: cp
                .pending_call_ids
                .iter()
                .cloned()
                .chain(
                    spec.history
                        .events
                        .iter()
                        .filter_map(|record| match &record.event {
                            Event::ToolResult(result) => Some(result.call_id.clone()),
                            _ => None,
                        }),
                )
                .collect(),
            consumed: spec.history.consumed_input_ids.clone(),
            progress_length: spec.history.progress_length,
            unknown: false,
            finishing: false,
            completed: false,
            assembly: Assembly::default(),
        }
    }

    fn register(&mut self, entry: &str, call: &ToolCall) -> Result<(), FailureCode> {
        if self.maintain || call.call_id.is_empty() || !self.seen.insert(call.call_id.clone()) {
            return Err(InvalidFrame);
        }
        self.proposals
            .insert(call.call_id.clone(), (entry.to_owned(), call.clone()));
        Ok(())
    }

    pub fn receive(&mut self, frame: Frame) -> Result<Option<RunEvent>, FailureCode> {
        if self.finishing
            || (self.assembly.active() && !matches!(frame.message, Message::Checkpoint(_)))
        {
            return Err(InvalidFrame);
        }
        let key = frame.request_id.as_deref().unwrap_or_default();
        let mut assembled = None;
        let reply = match &frame.message {
            Message::Checkpoint(chunk) => {
                if chunk.base_id.as_deref() != Some(&self.base)
                    || chunk.checkpoint_id == self.base
                    || self
                        .pending
                        .values()
                        .any(|(_, r)| matches!(r, Reply::Commit(..)))
                {
                    return Err(SequenceGap);
                }
                let Some(snapshot) = self.assembly.append(key, chunk.clone())? else {
                    return Ok(None);
                };
                let cp = &snapshot.checkpoint;
                if cp.conversation_id != self.conversation
                    || cp.branch_id != self.branch
                    || cp.privacy_epoch != self.privacy_epoch
                {
                    return Err(InvalidFrame);
                }
                let old_head = self.head.clone();
                let mut parent = &old_head;
                let mut seq = self.through;
                for event in &snapshot.events {
                    seq = seq.checked_add(1).ok_or(SequenceGap)?;
                    event.check(seq).map_err(|_| SequenceGap)?;
                    if event.conversation_id != self.conversation
                        || event.parent_id.as_ref() != Some(parent)
                        || event.event_id.is_empty()
                        || event.event_id == *parent
                    {
                        return Err(InvalidFrame);
                    }
                    match &event.event {
                        Event::ToolRequest(call) => self.register(&event.event_id, call)?,
                        Event::Assistant { content } => {
                            for item in content {
                                if let Content::ToolRequest(call) = item {
                                    self.register(&event.event_id, call)?;
                                }
                            }
                        }
                        Event::ToolResult(result) => {
                            self.proposals.remove(&result.call_id);
                        }
                        Event::Input { .. } if !self.maintain => (),
                        Event::Summary { .. } | Event::Handover { .. } => (),
                        _ => return Err(InvalidFrame),
                    }
                    parent = &event.event_id;
                }
                if seq != cp.through || parent != &cp.branch_head {
                    return Err(SequenceGap);
                }
                if snapshot.consumed_input_ids.iter().any(|id| {
                    !snapshot.applied_input_ids.contains(id) || cp.pending_input_ids.contains(id)
                }) {
                    return Err(InvalidFrame);
                }
                self.consumed.clone_from(&snapshot.consumed_input_ids);
                self.progress_length = snapshot.progress_length;
                self.head.clone_from(&cp.branch_head);
                assembled = Some(RunEvent::Checkpoint {
                    seq: frame.seq,
                    request_id: key.to_owned(),
                    id: chunk.checkpoint_id.clone(),
                    snapshot: Box::new(snapshot),
                });
                Reply::Commit(chunk.checkpoint_id.clone(), seq)
            }
            Message::ToolIntent {
                entry_id, proposal, ..
            } if !self.maintain => {
                let (source, saved) = self
                    .proposals
                    .remove(&proposal.call_id)
                    .ok_or(InvalidFrame)?;
                if *entry_id != source
                    || proposal.name != saved.name
                    || proposal.arguments != saved.arguments
                    || proposal.provider_id != saved.provider_id
                    || self
                        .pending
                        .values()
                        .any(|(_, r)| matches!(r, Reply::Commit(..)))
                {
                    return Err(InvalidFrame);
                }
                if self
                    .effects
                    .insert(proposal.call_id.clone(), PendingState::Executing)
                    .is_some()
                {
                    return Err(InvalidFrame);
                }
                Reply::Tool(proposal.call_id.clone())
            }
            Message::ToolLookup { call_id }
                if !self.maintain && self.effects.contains_key(call_id) =>
            {
                Reply::Tool(call_id.clone())
            }
            Message::ModelPermitRequest {
                model,
                max_tokens,
                purpose,
            } if *model == self.model
                && *max_tokens <= self.max_tokens
                && (!self.maintain || *purpose == Purpose::Compact) =>
            {
                Reply::Permit(*purpose)
            }
            Message::MediaRead { limit, .. } if (1..=524288).contains(limit) => Reply::Media,
            Message::HandoverContext { .. } => Reply::Context,
            Message::Compact(c)
                if matches!(
                    c.compact_mode,
                    CompactMode::Activate | CompactMode::ActivatePrepared
                ) =>
            {
                Reply::Activation
            }
            Message::Compact(_) | Message::HandoverDiscard => Reply::Ack,
            Message::Usage(usage) => {
                let Some((id, purpose)) = self.invocation.take() else {
                    return Err(InvalidFrame);
                };
                if id != usage.invoke_id || purpose != usage.purpose {
                    return Err(InvalidFrame);
                }
                if key.is_empty() {
                    return Ok(Some(RunEvent::Message(frame)));
                }
                Reply::Ack
            }
            Message::TextDelta { .. } if !self.maintain && key.is_empty() => {
                return Ok(Some(RunEvent::Message(frame)));
            }
            Message::ExtensionToolTrace(trace) if !self.maintain && key.is_empty() => {
                // Traces are audit records. Only ToolIntent can start an effect.
                if let ExtensionToolTrace::Start { proposal, .. } = trace
                    && !self.proposals.contains_key(&proposal.call_id)
                {
                    return Err(InvalidFrame);
                }
                return Ok(Some(RunEvent::Message(frame)));
            }
            Message::Finish {
                consumed_input_ids,
                progress_length,
                ..
            } if self.pending.is_empty()
                && self.invocation.is_none()
                && self.effects.is_empty()
                && self.proposals.is_empty()
                && !self.unknown
                && self.consumed == *consumed_input_ids
                && self.progress_length == *progress_length =>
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

    /// A durable commit wins even if the peer disconnects during the Ack write.
    pub fn command(&mut self, cmd: &RunCommand) -> Result<(), FailureCode> {
        if matches!(cmd.message, Message::AddInput(_)) && cmd.request_id.is_none() && !self.maintain
        {
            return Ok(());
        }
        let key = cmd.request_id.as_ref().ok_or(InvalidFrame)?;
        let (seq, reply) = self.pending.get(key).ok_or(InvalidFrame)?;
        match (&cmd.message, reply) {
            (Message::ToolPending { call_id, state }, Reply::Tool(id)) if id == call_id => {
                self.effects.insert(id.clone(), *state);
                return Ok(());
            }
            (Message::ToolResult(result), Reply::Tool(id)) if id == &result.call_id => {
                self.effects.remove(id);
                self.unknown |= result.outcome == ToolOutcome::Unknown;
            }
            (
                Message::Ack {
                    seq: accepted,
                    committed_through,
                },
                r,
            ) if seq == accepted => match r {
                Reply::Commit(id, through) if committed_through == through => {
                    self.base.clone_from(id);
                    self.through = *through;
                }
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
                self.invocation = Some((invoke_id.clone(), *purpose));
            }
            (Message::HandoverInfo(_), Reply::Context)
            | (Message::Activated { .. }, Reply::Activation)
            | (Message::MediaChunk { .. }, Reply::Media)
            | (
                Message::Failure { .. },
                Reply::Activation | Reply::Ack | Reply::Context | Reply::Media | Reply::Permit(_),
            ) => (),
            _ => return Err(InvalidFrame),
        }
        self.pending.remove(key);
        Ok(())
    }

    pub fn outcome(&self, failure: FailureCode) -> RunOutcome {
        if self.completed {
            RunOutcome::Completed
        } else if self.unknown
            || self.invocation.is_some()
            || failure == FailureCode::UnknownEffect
            || self
                .effects
                .values()
                .any(|state| *state == PendingState::Executing)
        {
            RunOutcome::UnknownEffect
        } else if !self.effects.is_empty() {
            RunOutcome::AwaitingApproval
        } else if failure == FailureCode::Cancelled {
            RunOutcome::Cancelled
        } else {
            RunOutcome::Recoverable(failure)
        }
    }
}
