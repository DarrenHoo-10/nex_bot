use super::*;
use core_store::postgres::Notice;
use tokio::sync::broadcast;

const RECHECK: Duration = Duration::from_secs(15);

/// Subscribe before loading the initial snapshot, so a commit racing startup
/// or the registration of a pending request cannot be missed.
struct Active {
    notices: broadcast::Receiver<Notice>,
    sent: u64,
    pending: HashMap<String, String>,
    awaiting: bool,
}

impl Active {
    async fn wake(&mut self) -> Result<()> {
        loop {
            match self.notices.recv().await {
                Ok(n)
                    if n.topic == DISPATCH
                        || n.topic == "runtime.stop"
                        || n.topic == "runtime.result" && !self.pending.is_empty() =>
                {
                    break;
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => return Err(CoreError::StaleFence),
            }
        }
        Ok(())
    }

    // One fresh snapshot covers every hint already in the queue.
    fn coalesce(&mut self) {
        for _ in 0..self.notices.len() {
            if matches!(
                self.notices.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ) {
                break;
            }
        }
    }
}

impl Driver {
    async fn update_active(
        &self,
        run: &Run,
        stream: &mut RunStream,
        active: &mut Active,
        handle: &RunHandle,
    ) -> Result<bool> {
        let stamp = stream.watch.snapshot().await;
        active.coalesce();
        let mut read = self.store.read(&self.ctx).await?;
        if !read.run_alive(run).await? {
            return Err(CoreError::StaleFence);
        }
        // A parallel proposal can park only after every submitted call
        // has a durable disposition, including those still being issued.
        if active.awaiting && read.parkable(run).await? {
            return Ok(true);
        }
        let inputs = read.live_inputs(run, active.sent).await?;
        let ids: Vec<_> = active.pending.keys().cloned().collect();
        let mut ready = read.ready_tools(run, &ids).await?;
        if stream.stamp != Some(stamp) {
            if let Some(task) = &run.task {
                stream.topic = read.stream_topic(task).await?;
            }
            stream.stamp = Some(stamp);
        }
        if let Some(key) = &self.vault {
            stream.masks.refresh(&mut read, key).await?;
        }
        if !ready.is_empty() {
            let masks = stream.masks.current();
            if !masks.is_empty() {
                for result in &mut ready {
                    result.result = media::mask_media_value(&result.result, &masks).0;
                }
            }
        }
        drop(read);
        // A stop or rotation raced this read. Leave the cursors untouched.
        // The unread watch revision will wake the next pass.
        if stream.watch.if_current(stamp, || ()).is_none() {
            return Ok(false);
        }
        for input in inputs {
            active.sent = input.seq;
            send(handle, None, Message::AddInput(input)).await?;
        }
        for mut result in ready {
            self.deliver_pairing(run, &mut result);
            let key = active
                .pending
                .remove(&result.call_id)
                .ok_or(CoreError::Invalid)?;
            send(handle, Some(key), Message::ToolResult(result)).await?;
        }
        Ok(false)
    }

    /// None means the claimed snapshot was stale before starting the supervisor.
    pub(super) async fn run_one(
        &self,
        run: &Run,
        mut start: StartRun,
    ) -> Result<Option<RunOutcome>> {
        let guard = self.engine.run_masks.register(self.ctx.wid(), run);
        let cancelled = guard.masks().cancelled.clone();
        if cancelled.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let mut stream = self.new_stream(guard.masks().clone());
        let notices = self.store.subscribe_topics();
        let stamp = stream.watch.snapshot().await;
        let mut read = self.store.read(&self.ctx).await?;
        if let Some(vault) = &self.vault {
            stream.masks.refresh(&mut read, vault).await?;
        }
        if start.tools.is_empty() {
            start.tools = declarations()?;
        }
        let spec = match read.load_run(run, start).await {
            Err(CoreError::StaleFence) => return Ok(None),
            result => result?,
        };
        if let Some(task) = &run.task {
            stream.topic = read.stream_topic(task).await?;
        }
        stream.stamp = Some(stamp);
        drop(read);
        let mut active = Active {
            notices,
            sent: spec.start.inputs.iter().map(|i| i.seq).max().unwrap_or(0),
            pending: HashMap::new(),
            awaiting: false,
        };
        let call = Call {
            cancel: self.stop.child_token(),
            deadline: Instant::now()
                + Duration::from_millis(run.deadline.saturating_sub(now()).max(0) as u64),
        };
        let mut handle = self.engine.supervisor.start(spec, &call).await?;
        let revoked = stream.revoked.clone();
        let mut cache = MediaCache::new();
        let mut next_check = Instant::now() + RECHECK;
        let mut finished = false;
        let mut park = false;
        let result: Result<()> = async {
            loop {
                let due = stream.due;
                tokio::select! {
                    biased;
                    () = revoked.cancelled() => return Err(CoreError::StaleFence),
                    () = cancelled.cancelled() => return Err(CoreError::StaleFence),
                    () = self.stop.cancelled() => break,
                    () = tokio::time::sleep_until(call.deadline) => return Err(CoreError::Timeout),
                    () = tokio::time::sleep_until(due.unwrap_or(call.deadline)), if due.is_some() => {
                        self.save_batch(run, &mut stream).await?;
                    }
                    wake = async {
                        tokio::select! {
                            () = stream.watch.changed() => Ok(()),
                            () = tokio::time::sleep_until(next_check) => Ok(()),
                            signal = active.wake() => signal,
                        }
                    } => {
                        wake?;
                        next_check = Instant::now() + RECHECK;
                        if self.update_active(run, &mut stream, &mut active, &handle).await? {
                            park = true;
                            break;
                        }
                    }
                    next = handle.events.recv() => {
                        let Some(event) = next else { break };
                        let terminal = matches!(&event,RunEvent::Message(Frame{message:Message::Finish{..},..}));
                        if let Some(mut command) = self.process_with_state(run,event,&call,&mut cache,&mut stream).await? {
                            if !terminal && stream.stamp.and_then(|s| stream.watch.if_current(s, || ())).is_none() {
                                self.refresh_stream(run, &mut stream).await?;
                            }
                            if let Message::ToolResult(result) = &mut command.message {
                                let masks = stream.masks.current();
                                if !masks.is_empty() {
                                    result.result = media::mask_media_value(&result.result,&masks).0;
                                }
                                self.deliver_pairing(run,result);
                            }
                            if let Message::ToolPending{call_id,state} = &command.message {
                                active.pending.insert(call_id.clone(),command.request_id.clone().ok_or(CoreError::Invalid)?);
                                active.awaiting |= *state==PendingState::Approval;
                            }
                            if active.awaiting && matches!(&command.message, Message::ToolPending { .. } | Message::ToolResult(_)) {
                                // A locally completed intent can be the last of a parallel proposal.
                                next_check = Instant::now();
                            }
                            finished = terminal;
                            if send(&handle,command.request_id,command.message).await.is_err() || terminal {
                                break;
                            }
                        }
                    }
                }
            }
            Ok(())
        }.await;
        if !finished {
            handle.cancel.cancel();
            if matches!(result, Err(CoreError::StaleFence)) {
                stream.discard();
            } else {
                // Never release a partial secret on EOF or failed registration.
                // The last confirmed safe prefix may still be saved if live.
                let _ = self.save_batch(run, &mut stream).await;
            }
        }
        let outcome = handle.outcome.await;
        result?;
        if finished {
            Ok(Some(RunOutcome::Completed))
        } else if park {
            Ok(Some(RunOutcome::AwaitingApproval))
        } else {
            outcome.map(Some).map_err(|_| CoreError::Internal)
        }
    }
}
