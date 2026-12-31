use super::*;
use core_store::domains::runtime::{CheckpointRegistration, bridge::PromptCache};

#[cfg(test)]
mod tests;

#[derive(Default)]
struct Timing {
    flush: Duration,
    begin: Duration,
    commit: Duration,
    backoff: Duration,
    retries: u8,
    first_permit: bool,
}

macro_rules! measure {
    ($total:expr, $future:expr) => {{
        let started = Instant::now();
        let result = $future.await;
        $total += started.elapsed();
        result
    }};
}

impl Timing {
    // From receipt of a complete runner event to the committed response.
    // Runner startup, model execution and channel wait are outside this clock.
    fn observe(&self, name: &'static str, elapsed: Duration, error: Option<&CoreError>) {
        if name != "permit"
            && name != "checkpoint"
            && elapsed < Duration::from_millis(100)
            && error.is_none()
        {
            return;
        }
        let name = if self.first_permit {
            "first_permit"
        } else {
            name
        };
        let status = match error {
            None => "ok",
            Some(CoreError::Busy) => "busy",
            Some(CoreError::ServiceStopping) => "shutdown",
            Some(CoreError::StaleFence) => "stale",
            Some(CoreError::Timeout) => "timeout",
            Some(_) => "failed",
        };
        let work = elapsed.saturating_sub(self.flush + self.begin + self.commit + self.backoff);
        eprintln!(
            "D08 core_event={name} status={status} flush_ms={} begin_ms={} work_ms={} commit_ms={} backoff_ms={} retries={} total_ms={}",
            self.flush.as_millis(),
            self.begin.as_millis(),
            work.as_millis(),
            self.commit.as_millis(),
            self.backoff.as_millis(),
            self.retries,
            elapsed.as_millis()
        );
    }
}

impl Driver {
    pub(super) async fn process_with_state(
        &self,
        run: &Run,
        event: RunEvent,
        call: &Call,
        media_cache: &mut MediaCache,
        stream: &mut RunStream,
    ) -> Result<Option<RunCommand>> {
        if let RunEvent::Message(Frame {
            run: id,
            generation,
            message: Message::TextDelta { offset, text },
            ..
        }) = &event
        {
            if id != &run.id || *generation != run.generation as u64 {
                return Err(CoreError::StaleFence);
            }
            self.push_text(run, stream, *offset, text).await?;
            return Ok(None);
        }
        if let RunEvent::Message(Frame {
            message:
                Message::MediaRead {
                    attachment_ref,
                    offset,
                    limit,
                },
            request_id,
            ..
        }) = &event
        {
            let result = if let Some((call_id, index)) =
                core_domain::domains::runtime::media::parse_tool_image_ref(attachment_ref)
            {
                self.read_tool_image(run, call_id, index, *offset, *limit, media_cache)
                    .await
            } else {
                self.engine
                    .ports
                    .media(run, attachment_ref, *offset, *limit, call)
                    .await
            };
            let message = match result {
                Ok((data, eof)) => Message::MediaChunk {
                    offset: *offset,
                    data,
                    eof,
                },
                Err(CoreError::NotFound) => Message::Failure {
                    code: FailureCode::MediaUnavailable,
                },
                Err(e) => return Err(e),
            };
            return Ok(Some(RunCommand {
                request_id: request_id.clone(),
                message,
            }));
        }
        // Usage is the definitive observation for an already issued model
        // permit. No permit, stream or checkpoint is replayed with it.
        if let RunEvent::Message(Frame {
            seq,
            request_id,
            message: Message::Usage(usage),
            ..
        }) = &event
        {
            if usage.purpose == Purpose::Answer {
                self.flush_stream_standalone(run, stream).await?;
            }
            let through = self
                .store
                .register_result(&self.ctx, &self.fence, &UsageReceipt { run, usage })
                .await?;
            return Ok(request_id.as_ref().map(|id| RunCommand {
                request_id: Some(id.clone()),
                message: Message::Ack {
                    seq: *seq,
                    committed_through: through as u64,
                },
            }));
        }
        let name = match &event {
            RunEvent::Checkpoint { .. } => "checkpoint",
            RunEvent::Message(frame) => match &frame.message {
                Message::ModelPermitRequest { .. } => "permit",
                Message::ToolIntent { .. } => "intent",
                Message::ToolLookup { .. } => "lookup",
                Message::HandoverContext { .. } => "context",
                Message::HandoverDiscard => "discard",
                Message::Compact(_) => "compact",
                Message::Finish { .. } => "finish",
                _ => return Err(CoreError::Invalid),
            },
        };
        let started = Instant::now();
        let mut timing = Timing::default();
        let result = self
            .apply_event(run, event, call, stream, &mut timing)
            .await;
        timing.observe(name, started.elapsed(), result.as_ref().err());
        result
    }

    async fn apply_event(
        &self,
        run: &Run,
        event: RunEvent,
        call: &Call,
        stream: &mut RunStream,
        timing: &mut Timing,
    ) -> Result<Option<RunCommand>> {
        // Flush once, outside any checkpoint attempt. No permit, tool
        // action, stream append or terminal transition enters that loop.
        measure!(timing.flush, self.flush_stream_standalone(run, stream))?;
        let masked_ports = RunMaskPorts::new(
            self.engine.ports.clone(),
            stream.masks.clone(),
            self.vault.clone(),
        );
        let ports: &Ports = &masked_ports;
        let Frame {
            seq,
            request_id,
            message,
            ..
        } = match event {
            RunEvent::Checkpoint {
                seq,
                request_id,
                id,
                snapshot,
            } => {
                let mut request = CheckpointRegistration::new(run, &id, snapshot)?;
                let through = self
                    .checkpoint(&mut request, call, stream, ports, timing)
                    .await?;
                return Ok(Some(RunCommand {
                    request_id: Some(request_id),
                    message: Message::Ack {
                        seq,
                        committed_through: through as u64,
                    },
                }));
            }
            RunEvent::Message(frame) => frame,
        };
        match message {
            Message::ModelPermitRequest {
                model,
                purpose,
                max_tokens,
            } => {
                let message = self
                    .issue_permit(
                        run,
                        request_id.as_deref().ok_or(CoreError::Invalid)?,
                        purpose,
                        &model,
                        max_tokens,
                        call,
                        stream,
                        ports,
                        timing,
                    )
                    .await?;
                return Ok(Some(RunCommand {
                    request_id,
                    message,
                }));
            }
            Message::ToolIntent { entry_id, proposal } => {
                let message = self
                    .propose_tool(run, entry_id, proposal, call, stream, ports, timing)
                    .await?;
                return Ok(Some(RunCommand {
                    request_id,
                    message,
                }));
            }
            message => {
                let mut tx = measure!(timing.begin, self.store.write(&self.ctx, &self.fence))?;
                let ack = |n: i64| {
                    Some(Message::Ack {
                        seq,
                        committed_through: n as u64,
                    })
                };
                let reply = match message {
                    Message::ToolLookup { call_id } => {
                        if let Some((entry, proposal)) = tx.unsubmitted(run, &call_id).await? {
                            if let Some(vault) = &self.vault {
                                stream.masks.refresh(&mut tx, vault).await?;
                            }
                            let result = tx
                                .propose(run, &map_intent(entry, proposal)?, ports)
                                .await?;
                            measure!(timing.commit, tx.commit())?;
                            return Ok(Some(RunCommand {
                                request_id,
                                message: tool_reply(call_id, result),
                            }));
                        }
                        drop(tx);
                        let mut read = self.store.read(&self.ctx).await?;
                        if !read.run_alive(run).await? {
                            return Err(CoreError::StaleFence);
                        }
                        if let Some(vault) = &self.vault {
                            stream.masks.refresh(&mut read, vault).await?;
                        }
                        let result = read.lookup_tool(run, &call_id).await?;
                        return Ok(Some(RunCommand {
                            request_id,
                            message: tool_reply(call_id, result),
                        }));
                    }
                    Message::HandoverContext { covered_ids } => Some(Message::HandoverInfo(
                        ports.context(&mut tx, run, &covered_ids).await?,
                    )),
                    Message::HandoverDiscard => ack(tx.discard_prepared(run).await?),
                    Message::Compact(c) => Some(tx.compact_run(run, &c, seq, ports).await?),
                    Message::Finish {
                        output,
                        maintenance_outcome,
                        context_estimate,
                        context_window,
                        prepared_deferred_reason,
                        ..
                    } => ack(
                        tx.finish_run_with_details(
                            run,
                            &output,
                            maintenance_outcome.as_ref(),
                            context_estimate,
                            context_window,
                            prepared_deferred_reason.as_deref(),
                            ports,
                        )
                        .await?,
                    ),
                    _ => return Err(CoreError::Invalid),
                };
                measure!(timing.commit, tx.commit())?;
                Ok(reply.map(|message| RunCommand {
                    request_id,
                    message,
                }))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn issue_permit(
        &self,
        run: &Run,
        key: &str,
        purpose: Purpose,
        model: &str,
        max_tokens: u32,
        call: &Call,
        stream: &RunStream,
        ports: &Ports,
        timing: &mut Timing,
    ) -> Result<Message> {
        let revoked = stream.revoked.clone();
        let cancelled = stream.masks.cancelled.clone();
        let stop = self.stop.clone();
        let call_cancel = call.cancel.clone();
        let check = move || {
            if revoked.is_cancelled()
                || cancelled.is_cancelled()
                || stop.is_cancelled()
                || call_cancel.is_cancelled()
            {
                return Err(CoreError::StaleFence);
            }
            Ok(())
        };
        check()?;
        if PromptCache::needs_refresh()
            && let (Some(task), Some(vault)) = (&run.task, &self.vault)
        {
            let refreshed = async {
                let mut read = self.store.read(&self.ctx).await?;
                read.prepare_task_prompt(
                    &run.conversation,
                    &run.bot,
                    task,
                    run.generation,
                    vault,
                )
                .await
            }
            .await;
            finish_prompt_refresh(refreshed)?;
        }
        check()?;
        // Retry only uncommitted Busy writes before COMMIT. A lost COMMIT
        // response is never replayed because tx.commit() stays outside the loop.
        let issue = async {
            loop {
                let attempt = async {
                    check()?;
                    let mut tx =
                        measure!(timing.begin, self.store.write(&self.ctx, &self.fence))?;
                    check()?;
                    tx.check_before_commit(Arc::new(check.clone()));
                    let (permit, first) = tx
                        .model_permit_with_position(run, key, purpose, model, max_tokens, ports)
                        .await?;
                    Ok((tx, permit, first))
                }
                .await;
                if let Err(error) = &attempt
                    && let Some(delay) = checkpoint_retry(error, timing.retries)
                {
                    timing.retries += 1;
                    measure!(timing.backoff, tokio::time::sleep(delay));
                } else {
                    break attempt;
                }
            }
        };
        let (tx, permit, first) = tokio::select! {
            biased;
            () = stream.revoked.cancelled() => return Err(CoreError::StaleFence),
            () = stream.masks.cancelled.cancelled() => return Err(CoreError::StaleFence),
            () = call.cancel.cancelled() => return Err(if self.stop.is_cancelled() {
                CoreError::ServiceStopping
            } else {
                CoreError::StaleFence
            }),
            () = tokio::time::sleep_until(call.deadline) => return Err(CoreError::Timeout),
            result = issue => result?,
        };
        timing.first_permit = first;
        measure!(timing.commit, tx.commit())?;
        Ok(permit)
    }

    #[allow(clippy::too_many_arguments)]
    async fn propose_tool(
        &self,
        run: &Run,
        entry_id: String,
        proposal: ToolCall,
        call: &Call,
        stream: &RunStream,
        ports: &Ports,
        timing: &mut Timing,
    ) -> Result<Message> {
        let intent = map_intent(entry_id, proposal)?;
        // Retry only uncommitted Busy writes before COMMIT. propose() performs
        // only database work; external tool dispatch happens asynchronously
        // after COMMIT.
        let propose = async {
            loop {
                let attempt = async {
                    let mut tx =
                        measure!(timing.begin, self.store.write(&self.ctx, &self.fence))?;
                    if let Some(vault) = &self.vault {
                        stream.masks.refresh(&mut tx, vault).await?;
                    }
                    let reply = tx.propose(run, &intent, ports).await?;
                    Ok((tx, reply))
                }
                .await;
                if let Err(error) = &attempt
                    && let Some(delay) = checkpoint_retry(error, timing.retries)
                {
                    timing.retries += 1;
                    measure!(timing.backoff, tokio::time::sleep(delay));
                } else {
                    break attempt;
                }
            }
        };
        let (tx, reply) = tokio::select! {
            biased;
            () = stream.revoked.cancelled() => return Err(CoreError::StaleFence),
            () = stream.masks.cancelled.cancelled() => return Err(CoreError::StaleFence),
            () = call.cancel.cancelled() => return Err(if self.stop.is_cancelled() {
                CoreError::ServiceStopping
            } else {
                CoreError::StaleFence
            }),
            () = tokio::time::sleep_until(call.deadline) => return Err(CoreError::Timeout),
            result = propose => result?,
        };
        measure!(timing.commit, tx.commit())?;
        Ok(tool_reply(intent.call.call_id, reply))
    }

    async fn checkpoint(
        &self,
        request: &mut CheckpointRegistration<'_>,
        call: &Call,
        stream: &RunStream,
        ports: &Ports,
        timing: &mut Timing,
    ) -> Result<i64> {
        let register = async {
            loop {
                let attempt = async {
                    let mut tx = measure!(timing.begin, self.store.write(&self.ctx, &self.fence))?;
                    let through = request.record(&mut tx, ports).await?;
                    Ok((tx, through))
                }
                .await;
                // Drop the failed writer before waiting. A new attempt uses
                // the same receipt identity and the original unmasked input.
                if let Err(error) = &attempt
                    && let Some(delay) = checkpoint_retry(error, timing.retries)
                {
                    timing.retries += 1;
                    measure!(timing.backoff, tokio::time::sleep(delay));
                } else {
                    break attempt;
                }
            }
        };
        let (tx, through) = tokio::select! {
            biased;
            () = stream.revoked.cancelled() => return Err(CoreError::StaleFence),
            () = stream.masks.cancelled.cancelled() => return Err(CoreError::StaleFence),
            // The call inherits the driver's shutdown token. This interrupts
            // only the uncommitted write, never the COMMIT below.
            () = call.cancel.cancelled() => return Err(if self.stop.is_cancelled() {
                CoreError::ServiceStopping
            } else {
                CoreError::StaleFence
            }),
            () = tokio::time::sleep_until(call.deadline) => return Err(CoreError::Timeout),
            result = register => result?,
        };
        // A lost COMMIT response is never evidence of rollback. This is
        // deliberately outside both the retry loop and the cancellation race.
        measure!(timing.commit, tx.commit())?;
        Ok(through)
    }
}

// Only the speculative read may degrade to an uncached permit. The writer
// still checks the exact lease, caller, model, grants and prompt inputs.
fn finish_prompt_refresh(result: Result<()>) -> Result<()> {
    if let Err(error) = result {
        PromptCache::disable();
        if !matches!(
            error,
            CoreError::Busy | CoreError::Timeout | CoreError::Internal
        ) {
            return Err(error);
        }
    }
    Ok(())
}

fn checkpoint_retry(error: &CoreError, retries: u8) -> Option<Duration> {
    (*error == CoreError::Busy && retries < 2).then(|| Duration::from_millis(50 << retries))
}
