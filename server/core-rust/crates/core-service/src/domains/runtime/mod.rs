//! D08 execution jobs. Only the parent owns grants, transactions and tool I/O.
use crate::{
    domains::conversations::Links,
    http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy},
};
use axum::{extract::State, http::Uri, response::Response, routing::post};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WorkspaceId, WriteFence},
    domains::{
        conversations::{now, text, user},
        runtime::*,
    },
    ports::{Call, RunCommand, RunEvent, RunHandle, RunOutcome},
};
use core_runner::{Runner, supervisor::Supervisor};
use core_store::{
    Store, WriteTx,
    domains::runtime::{BatchProgress, Ports, Reply, ToolReceipt, UsageReceipt},
    postgres::PgStore,
};
use core_wire::{public::LegacyResponse, runner::v1::*};
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OnceCell},
    task::JoinSet,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;

mod run_mask;
#[cfg(test)]
use run_mask::RunMasks;
use run_mask::{ActiveToolPorts, RunMaskPorts, RunMaskRegistry, RunStream};

/// D24 supplies an allowlisted audit projection, never the raw CLI arguments.
pub struct Audit;
impl crate::domains::cli_environment::Audit for Audit {
    fn record<'a>(
        &'a self,
        tx: &'a mut core_store::postgres::PgWrite,
        action: &'static str,
        entity: &'static str,
        id: &'a str,
        info: serde_json::Value,
    ) -> core_domain::domains::conversations::Pending<'a, ()> {
        Box::pin(tx.audit_run(action, entity, id, info))
    }
}

pub const ROUTES: &[Route] = &[
    Route::new("/api/cancel", Timeout::Normal, || post(control)),
    Route::new("/api/resume", Timeout::Normal, || post(control)),
];
#[derive(Deserialize)]
struct Task {
    #[serde(rename = "taskId")]
    task_id: String,
}
async fn control(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    uri: Uri,
    body: LegacyJson<Task>,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    tx.control_task(
        text(&body.value.task_id, 100)?,
        uri.path() == "/api/resume",
        &*state.service::<Links>()?.0,
    )
    .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}

type Startup = Mutex<HashMap<(WorkspaceId, u64), Arc<OnceCell<()>>>>;
pub struct Engine {
    supervisor: Supervisor,
    ports: Arc<Ports>,
    recovery: Startup,
    run_masks: Arc<RunMaskRegistry>,
}
impl Engine {
    pub fn new(supervisor: Supervisor, ports: Arc<Ports>) -> Self {
        Self {
            supervisor,
            ports,
            recovery: Default::default(),
            run_masks: Arc::new(RunMaskRegistry::default()),
        }
    }
}
const MEDIA_CACHE_MAX_ENTRIES: usize = 4;
const MEDIA_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct MediaCacheKey {
    call_id: String,
    index: usize,
    result_hash: String,
}

struct CachedMedia {
    key: MediaCacheKey,
    bytes: Vec<u8>,
}

/// Strictly bounded per-run LRU cache for decoded tool images served across
/// sequential `MediaRead` chunks. Always dropped when the run exits, and never
/// bypasses live authorization, retention, visibility, or revocation checks.
#[derive(Default)]
struct MediaCache {
    entries: Vec<CachedMedia>,
    total_bytes: usize,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    misses: usize,
}

impl MediaCache {
    fn new() -> Self {
        Self::default()
    }

    fn get(&mut self, call_id: &str, index: usize, result_hash: &str) -> Option<&[u8]> {
        if let Some(pos) = self.entries.iter().position(|entry| {
            entry.key.call_id == call_id
                && entry.key.index == index
                && entry.key.result_hash == result_hash
        }) {
            let entry = self.entries.remove(pos);
            self.entries.push(entry);
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return self.entries.last().map(|entry| entry.bytes.as_slice());
        }
        #[cfg(test)]
        {
            self.misses += 1;
        }
        None
    }

    fn evict(&mut self, call_id: &str, index: usize) {
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key.call_id == call_id && self.entries[i].key.index == index {
                let old = self.entries.remove(i);
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
            } else {
                i += 1;
            }
        }
    }

    fn insert(&mut self, call_id: &str, index: usize, result_hash: &str, bytes: Vec<u8>) {
        self.evict(call_id, index);
        if bytes.is_empty() || bytes.len() > MEDIA_CACHE_MAX_BYTES {
            return;
        }
        while self.entries.len() >= MEDIA_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(bytes.len()) > MEDIA_CACHE_MAX_BYTES
        {
            if self.entries.is_empty() {
                break;
            }
            let old = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        self.entries.push(CachedMedia {
            key: MediaCacheKey {
                call_id: call_id.to_owned(),
                index,
                result_hash: result_hash.to_owned(),
            },
            bytes,
        });
    }
}

#[derive(Clone)]
struct Driver {
    engine: Arc<Engine>,
    sync: Option<Arc<crate::domains::sync_push::Sync>>,
    vault: Option<Arc<core_domain::domains::vault::VaultKey>>,
    store: PgStore,
    ctx: WorkspaceContext,
    fence: WriteFence,
    stop: CancellationToken,
}
/// The shared runner catalog predates dev's Pi CLI entry. Preserve the
/// provider's field order and make the update idempotent across merges.
pub fn declarations() -> Result<Vec<ToolDefinition>> {
    let mut tools = core_runner::tools::builtins()?;
    let broker = tools
        .iter_mut()
        .find(|t| t.name == "broker")
        .ok_or(CoreError::Invalid)?;
    let engines = broker
        .input_schema
        .get_mut("properties")
        .and_then(|v| v["engine"]["anyOf"].as_array_mut())
        .ok_or(CoreError::Invalid)?;
    if !engines.iter().any(|v| v["const"] == "pi") {
        engines.push(json!({"type":"string","const":"pi"}));
    }
    Ok(tools)
}
impl Driver {
    async fn new(job: jobs::Run) -> Result<Self> {
        let driver = Self {
            engine: job.state.service::<Engine>()?,
            sync: job.state.service::<crate::domains::sync_push::Sync>().ok(),
            vault: job
                .state
                .service::<core_domain::domains::vault::VaultKey>()
                .ok(),
            store: job.state.store()?.clone(),
            ctx: job.context,
            fence: job.fence,
            stop: job.stop,
        };
        let key = (driver.ctx.wid(), driver.fence.epoch());
        let once = {
            let mut startup = driver.engine.recovery.lock().await;
            startup.retain(|(wid, epoch), _| *wid != key.0 || *epoch >= key.1);
            startup.entry(key).or_default().clone()
        };
        once.get_or_try_init(|| async {
            let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
            tx.recover_runs(&*driver.engine.ports).await?;
            tx.commit().await?;
            Ok::<(), CoreError>(())
        })
        .await?;
        Ok(driver)
    }
    fn publish_delta(
        &self,
        run: &Run,
        visible: Option<(bool, core_wire::domains::sync_push::Delta)>,
    ) {
        if let (Some(sync), Some((topic, delta))) = (&self.sync, visible) {
            sync.streams.publish(
                self.ctx.wid(),
                &run.bot,
                &run.conversation,
                topic,
                false,
                &delta,
            );
        }
    }

    async fn flush_stream_in_tx(
        &self,
        tx: &mut core_store::postgres::PgWrite,
        run: &Run,
        stream: &mut RunStream,
    ) -> Result<Option<(bool, core_wire::domains::sync_push::Delta)>> {
        if run.task.is_none() || !stream.has_pending() {
            return Ok(None);
        }
        let tail = if let Some(vault) = &self.vault {
            let latest = match stream.masks.refresh(tx, vault).await {
                Ok(masks) => masks,
                Err(error) => {
                    stream.discard();
                    return Err(error);
                }
            };
            stream.flush_with_masks(latest)
        } else {
            stream.flush()
        };
        if tail.is_empty() {
            return Ok(None);
        }
        tx.append_stream_text(run, &tail).await
    }

    async fn flush_stream_standalone(&self, run: &Run, stream: &mut RunStream) -> Result<()> {
        if run.task.is_none() || !stream.has_pending() {
            return Ok(());
        }
        let mut tx = self.store.write(&self.ctx, &self.fence).await?;
        let visible = self.flush_stream_in_tx(&mut tx, run, stream).await?;
        tx.commit().await?;
        self.publish_delta(run, visible);
        Ok(())
    }

    async fn flush_stream_best_effort(&self, run: &Run, stream: &mut RunStream) {
        if run.task.is_none() || !stream.has_pending() {
            return;
        }
        if self.flush_stream_standalone(run, stream).await.is_err() {
            stream.discard();
        }
    }

    async fn run_one(&self, run: &Run, mut start: StartRun) -> Result<RunOutcome> {
        let mask_guard = self.engine.run_masks.register(self.ctx.wid(), run);
        let mut read = self.store.read(&self.ctx).await?;
        // Snapshot the current vault into this run's monotonic protected set
        // before starting the runner, so a secret deleted or rotated before
        // the first delta or tool call stays masked for the entire run.
        if let Some(vault) = &self.vault {
            mask_guard.masks().refresh(&mut read, vault).await?;
        }
        if start.tools.is_empty() {
            start.tools = declarations()?;
        }
        let spec = read.load_run(run, start).await?;
        drop(read);
        let mut stream = RunStream::new(mask_guard.masks().clone());
        let mut sent = spec.start.inputs.iter().map(|i| i.seq).max().unwrap_or(0);
        let call = Call {
            cancel: self.stop.child_token(),
            deadline: Instant::now()
                + Duration::from_millis(run.deadline.saturating_sub(now()).max(0) as u64),
        };
        let mut handle = self.engine.supervisor.start(spec, &call).await?;
        let mut pending = HashMap::<String, String>::new();
        let mut media_cache = MediaCache::new();
        let mut awaiting = false;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut finished = false;
        loop {
            tokio::select! {
                biased;
                ()=self.stop.cancelled()=>{
                    self.flush_stream_best_effort(run,&mut stream).await;
                    handle.cancel.cancel();
                    break
                }
                _=tick.tick(),if !finished=>{
                    let mut read=self.store.read(&self.ctx).await?;
                    if !read.run_alive(run).await?{
                        stream.discard();
                        handle.cancel.cancel();
                        break
                    }
                    // A proposal can contain several parallel calls. Do not tear
                    // down the runner on the first approval request. Wait until
                    // every committed call has a durable disposition.
                    if awaiting && read.parkable(run).await? {
                        drop(read);
                        self.flush_stream_best_effort(run,&mut stream).await;
                        handle.cancel.cancel();
                        let _=handle.outcome.await;
                        return Ok(RunOutcome::AwaitingApproval)
                    }
                    let inputs=read.live_inputs(run,sent).await?;
                    let mut ready=Vec::new();
                    for (call_id,key) in &pending{
                        if let Reply::Result(result)=read.lookup_tool(run,call_id).await?{
                            ready.push((key.clone(),result));
                        }
                    }
                    if !ready.is_empty() {
                        let masks = if let Some(vault) = &self.vault {
                            stream.masks.refresh(&mut read, vault).await?
                        } else {
                            stream.masks.current()
                        };
                        if !masks.is_empty() {
                            for (_, result) in &mut ready {
                                result.result = core_domain::domains::runtime::media::mask_media_value(
                                    &result.result,
                                    &masks,
                                )
                                .0;
                            }
                        }
                    }
                    drop(read);
                    for input in inputs{
                        sent=input.seq;
                        send(&handle,None,Message::AddInput(input)).await?;
                    }
                    for (key,mut result) in ready{
                        self.deliver_pairing(run,&mut result);
                        pending.remove(&result.call_id);
                        send(&handle,Some(key),Message::ToolResult(result)).await?;
                    }
                }
                next=handle.events.recv()=>{
                    let Some(event)=next else{
                        self.flush_stream_best_effort(run,&mut stream).await;
                        break
                    };
                    let terminal=matches!(&event,RunEvent::Message(Frame{message:Message::Finish{..},..}));
                    let response=match self.process_with_state(run,event,&call,&mut media_cache,&mut stream).await {
                        Ok(response)=>response,
                        Err(error)=>{
                            // A failed registration cannot ACK the runner.
                            // Flush any safe tail if still verifiable, then
                            // cancel out of band and reap it before leaving work.
                            self.flush_stream_best_effort(run,&mut stream).await;
                            handle.cancel.cancel();
                            let _=handle.outcome.await;
                            return Err(error);
                        }
                    };
                    if let Some(mut command)=response{
                        if let Message::ToolResult(result)=&mut command.message{
                            let masks = stream.masks.current();
                            if !masks.is_empty() {
                                result.result = core_domain::domains::runtime::media::mask_media_value(
                                    &result.result,
                                    &masks,
                                )
                                .0;
                            }
                            self.deliver_pairing(run,result);
                        }
                        if let Message::ToolPending{call_id,state}= &command.message{
                            pending.insert(call_id.clone(),command.request_id.clone().ok_or(CoreError::Invalid)?);
                            awaiting |= *state==PendingState::Approval;
                        }
                        finished=terminal;
                        if send(&handle,command.request_id,command.message).await.is_err(){
                            self.flush_stream_best_effort(run,&mut stream).await;
                            break
                        }
                    }
                }
            }
        }
        let outcome = handle.outcome.await.map_err(|_| CoreError::Internal)?;
        Ok(if finished {
            RunOutcome::Completed
        } else {
            outcome
        })
    }

    fn deliver_pairing(&self, run: &Run, result: &mut ToolResult) {
        let Some(sealed) = result.result["command"]["sealedLinuxInstallation"].as_str() else {
            return;
        };
        match self
            .engine
            .ports
            .pairing_command(self.ctx.wid(), run, &result.call_id, sealed)
        {
            Ok(command) => result.result["command"] = json!(command),
            Err(_) => {
                result.result = json!({"error":"一次性安装命令已失效，请重新发起接入命令"});
                result.outcome = ToolOutcome::Failed;
            }
        }
    }

    async fn read_tool_image(
        &self,
        run: &Run,
        call_id: &str,
        index: usize,
        offset: u64,
        limit: u32,
        cache: &mut MediaCache,
    ) -> Result<(String, bool)> {
        use core_domain::domains::runtime::media::{
            MAX_MEDIA_BYTES, decode_stored_tool_image, slice_media_chunk, tool_image_policy,
        };
        if limit == 0 || offset > MAX_MEDIA_BYTES as u64 {
            return Err(CoreError::NotFound);
        }
        let mut read = self.store.read(&self.ctx).await?;
        let Some(auth) = read.authorize_tool_image(run, call_id, Some(index)).await? else {
            cache.evict(call_id, index);
            return Err(CoreError::NotFound);
        };
        let Some(policy) = tool_image_policy(&auth.tool_name) else {
            cache.evict(call_id, index);
            return Err(CoreError::NotFound);
        };
        if offset > policy.max_bytes as u64 {
            return Err(CoreError::NotFound);
        }
        if let Some(bytes) = cache.get(call_id, index, &auth.result_hash) {
            drop(read);
            return slice_media_chunk(bytes, offset, limit, policy.max_bytes)
                .ok_or(CoreError::NotFound);
        }
        let Some(result_json) = read
            .tool_image_result_json(
                &run.conversation,
                &run.bot,
                call_id,
                &auth.tool_name,
                &auth.result_hash,
            )
            .await?
        else {
            return Err(CoreError::NotFound);
        };
        drop(read);
        let bytes = decode_stored_tool_image(&auth.tool_name, &result_json, index)
            .ok_or(CoreError::NotFound)?;
        let chunk = slice_media_chunk(&bytes, offset, limit, policy.max_bytes)
            .ok_or(CoreError::NotFound)?;
        cache.insert(call_id, index, &auth.result_hash, bytes);
        Ok(chunk)
    }

    #[cfg(test)]
    async fn process(&self, run: &Run, event: RunEvent, call: &Call) -> Result<Option<RunCommand>> {
        let mut cache = MediaCache::new();
        self.process_with_cache(run, event, call, &mut cache).await
    }

    #[cfg(test)]
    async fn process_with_cache(
        &self,
        run: &Run,
        event: RunEvent,
        call: &Call,
        media_cache: &mut MediaCache,
    ) -> Result<Option<RunCommand>> {
        let mut stream = RunStream::new(Arc::new(RunMasks::new()));
        self.process_with_state(run, event, call, media_cache, &mut stream)
            .await
    }

    async fn process_with_state(
        &self,
        run: &Run,
        event: RunEvent,
        call: &Call,
        media_cache: &mut MediaCache,
        stream: &mut RunStream,
    ) -> Result<Option<RunCommand>> {
        let raw_ports = &*self.engine.ports;
        let masked_ports = RunMaskPorts::new(
            self.engine.ports.clone(),
            stream.masks.clone(),
            self.vault.clone(),
        );
        let ports: &Ports = &masked_ports;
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
                raw_ports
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
        if let RunEvent::Message(Frame {
            message: Message::TextDelta { offset, .. },
            ..
        }) = &event
        {
            stream.check_raw_offset(*offset)?;
        }
        let mut tx = self.store.write(&self.ctx, &self.fence).await?;
        let mut flushed = None;
        let (request_id, reply) = match event {
            RunEvent::Checkpoint {
                seq,
                request_id,
                id,
                mut snapshot,
            } => {
                flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                let n = tx.checkpoint_run(run, &id, &mut snapshot, ports).await?;
                (
                    Some(request_id),
                    Some(Message::Ack {
                        seq,
                        committed_through: n as u64,
                    }),
                )
            }
            RunEvent::Message(Frame {
                seq,
                request_id,
                message,
                ..
            }) => {
                let ack = |n: i64| {
                    Some(Message::Ack {
                        seq,
                        committed_through: n as u64,
                    })
                };
                let reply = match message {
                    Message::ModelPermitRequest {
                        model,
                        purpose,
                        max_tokens,
                    } => {
                        flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                        Some(
                            tx.model_permit(
                                run,
                                request_id.as_deref().ok_or(CoreError::Invalid)?,
                                purpose,
                                &model,
                                max_tokens,
                                ports,
                            )
                            .await?,
                        )
                    }
                    Message::ToolIntent { entry_id, proposal } => {
                        flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                        if let Some(vault) = &self.vault {
                            stream.masks.refresh(&mut tx, vault).await?;
                        }
                        let intent = map_intent(entry_id, proposal)?;
                        Some(tool_reply(
                            intent.call.call_id.clone(),
                            tx.propose(run, &intent, ports).await?,
                        ))
                    }
                    Message::ToolLookup { call_id } => {
                        flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                        if let Some((entry, proposal)) = tx.unsubmitted(run, &call_id).await? {
                            if let Some(vault) = &self.vault {
                                stream.masks.refresh(&mut tx, vault).await?;
                            }
                            let result = tx
                                .propose(run, &map_intent(entry, proposal)?, ports)
                                .await?;
                            tx.commit().await?;
                            self.publish_delta(run, flushed);
                            return Ok(Some(RunCommand {
                                request_id,
                                message: tool_reply(call_id, result),
                            }));
                        }
                        if flushed.is_some() {
                            tx.commit().await?;
                            self.publish_delta(run, flushed);
                        } else {
                            drop(tx);
                        }
                        let mut read = self.store.read(&self.ctx).await?;
                        if let Some(vault) = &self.vault {
                            stream.masks.refresh(&mut read, vault).await?;
                        }
                        let result = read.lookup_tool(run, &call_id).await?;
                        return Ok(Some(RunCommand {
                            request_id,
                            message: tool_reply(call_id, result),
                        }));
                    }
                    Message::TextDelta { offset, text } => {
                        tx.assert_run(run).await?;
                        let masked = if let Some(vault) = &self.vault {
                            let latest = match stream.masks.refresh(&mut tx, vault).await {
                                Ok(masks) => masks,
                                Err(error) => {
                                    stream.discard();
                                    return Err(error);
                                }
                            };
                            stream.advance_raw_offset(offset, &text)?;
                            stream.push_with_masks(&text, latest)
                        } else {
                            stream.advance_raw_offset(offset, &text)?;
                            let latest = stream.masks.current();
                            if !latest.is_empty() || stream.has_pending() {
                                stream.push_with_masks(&text, latest)
                            } else {
                                raw_ports.visible(&mut tx, run, &text).await?
                            }
                        };
                        let visible = if masked.is_empty() {
                            None
                        } else {
                            tx.append_stream_text(run, &masked).await?
                        };
                        tx.commit().await?;
                        self.publish_delta(run, visible);
                        return Ok(None);
                    }
                    Message::HandoverContext { covered_ids } => {
                        tx.assert_run(run).await?;
                        Some(Message::HandoverInfo(
                            ports.context(&mut tx, run, &covered_ids).await?,
                        ))
                    }
                    Message::HandoverDiscard => ack(tx.discard_prepared(run).await?),
                    Message::Compact(c) => {
                        flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                        Some(tx.compact_run(run, &c, seq, ports).await?)
                    }
                    Message::Finish { output, .. } => {
                        flushed = self.flush_stream_in_tx(&mut tx, run, stream).await?;
                        ack(tx.finish_run(run, &output, ports).await?)
                    }
                    _ => return Err(CoreError::Invalid),
                };
                (request_id, reply)
            }
        };
        tx.commit().await?;
        self.publish_delta(run, flushed);
        Ok(reply.map(|message| RunCommand {
            request_id,
            message,
        }))
    }
    async fn work(&self, run: Run, plan: StartRun) -> Result<()> {
        let outcome = match self.run_one(&run, plan).await {
            Ok(RunOutcome::Completed) | Err(CoreError::StaleFence) => return Ok(()),
            // Exhausted usage registration keeps the lease and invocation
            // in flight for the existing expiry / startup recovery path.
            Err(CoreError::UnknownEffect) => return Err(CoreError::UnknownEffect),
            Ok(outcome) => outcome,
            Err(CoreError::Forbidden | CoreError::Unauthorized) => {
                RunOutcome::Recoverable(FailureCode::PermitDenied)
            }
            Err(_) => RunOutcome::Recoverable(FailureCode::Internal),
        };
        let mut tx = self.store.write(&self.ctx, &self.fence).await?;
        match tx.interrupt_run(&run, outcome, &*self.engine.ports).await {
            Err(CoreError::StaleFence) => return Ok(()),
            result => result?,
        }
        tx.commit().await?;
        Ok(())
    }
}

fn map_intent(event: String, call: ToolCall) -> Result<Intent> {
    let arguments = core_runner::tools::action(&call)?;
    let action = text(
        arguments
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
        40,
    )?
    .to_owned();
    Ok(Intent {
        call,
        event,
        action,
        arguments,
    })
}
fn tool_reply(call_id: String, reply: Reply) -> Message {
    match reply {
        Reply::Result(result) => Message::ToolResult(result),
        Reply::Pending(state) => Message::ToolPending { call_id, state },
    }
}

async fn send(handle: &RunHandle, request_id: Option<String>, message: Message) -> Result<()> {
    handle
        .commands
        .send(RunCommand {
            request_id,
            message,
        })
        .await
        .map_err(|_| CoreError::Internal)
}

async fn dispatch(job: jobs::Run, maintenance: bool) -> Result<Option<Instant>> {
    let driver = Driver::new(job).await?;
    let mut active = JoinSet::new();
    let mut notices = driver.store.subscribe();
    let mut failed = None;
    loop {
        let slots = if maintenance {
            &driver.engine.supervisor.maintenance_slots
        } else {
            &driver.engine.supervisor.chat_slots
        };
        let free = slots.available_permits();
        if failed.is_none() && !driver.stop.is_cancelled() {
            for _ in 0..free {
                let claim = async {
                    let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
                    let claim = tx.claim_run(maintenance, &*driver.engine.ports).await?;
                    tx.commit().await?;
                    Ok::<_, CoreError>(claim)
                }
                .await;
                match claim {
                    Ok(Some((run, plan))) => {
                        let lane = driver.clone();
                        active.spawn(async move { lane.work(run, plan).await });
                    }
                    Ok(None) => break,
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
        if active.is_empty() {
            if let Some(e) = failed {
                return Err(e);
            }
            return Ok(Some(
                Instant::now() + Duration::from_secs(if maintenance { 30 } else { 2 }),
            ));
        }
        tokio::select! {
            ()=driver.stop.cancelled()=>break,
            Some(work)=active.join_next()=>if let Err(e)=work.unwrap_or(Err(CoreError::Internal)){failed=Some(e)},
            _=async {
                let topic=if maintenance{MAINTAIN}else{DISPATCH};
                while let Ok(notice)=notices.recv().await{
                    if notice.topic==topic{break}
                }
            },if free>0 && failed.is_none()=>(),
            ()=tokio::time::sleep(Duration::from_secs(2))=>()
        }
    }
    while active.join_next().await.is_some() {}
    Ok(None)
}
enum Preparation {
    Ready(Option<Outbound>),
    Settled,
}

/// Preparation happens before any I/O. A permanent input failure must
/// finish this attempt, including its receipt, rather than expire its claim.
async fn prepare_outbound(
    tx: &mut core_store::postgres::PgWrite,
    attempt: &core_store::postgres::Attempt,
    op: &Operation,
    ports: &Ports,
) -> Result<Preparation> {
    tx.begin_item().await?;
    let prepared = ports.outbound(tx, op).await;
    match tx.end_item(prepared).await? {
        Ok(send) => Ok(Preparation::Ready(send)),
        Err(CoreError::UnknownEffect) => {
            tx.settle_tool_effect(attempt, op, Dispatch::Unknown, ports)
                .await?;
            Ok(Preparation::Settled)
        }
        Err(e)
            if matches!(e.public().status, 400 | 401 | 403 | 404 | 409 | 413 | 422)
                && e != CoreError::Internal =>
        {
            let failure = ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Failed,
                result: json!({"error":"工具参数或授权材料无效，未执行操作","code":e.public().code}),
                media: vec![],
            };
            tx.settle_tool_effect(attempt, op, Dispatch::Delivered(failure), ports)
                .await?;
            Ok(Preparation::Settled)
        }
        Err(e) => Err(e),
    }
}

async fn tools(job: jobs::Run) -> Result<Option<Instant>> {
    let driver = Driver::new(job).await?;
    let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
    tx.lock_workflow().await?;
    tx.recover_effects().await?;
    let attempts = tx.claim_due(TOOLS, 4).await?;
    tx.commit().await?;
    let mut work = JoinSet::new();
    for attempt in attempts {
        let lane = driver.clone();
        work.spawn(async move {
            let begin_ports = ActiveToolPorts::new(
                lane.engine.ports.clone(),
                lane.engine.run_masks.clone(),
                lane.ctx.wid(),
                None,
                lane.vault.clone(),
            );
            let mut tx = lane.store.write(&lane.ctx, &lane.fence).await?;
            let ready = tx.begin_effect(&attempt, &begin_ports).await?;
            let Some(op) = ready else {
                return tx.commit().await.map(|_| ());
            };
            let tool_ports = ActiveToolPorts::new(
                lane.engine.ports.clone(),
                lane.engine.run_masks.clone(),
                lane.ctx.wid(),
                Some(op.task.clone()),
                lane.vault.clone(),
            );
            let Preparation::Ready(outbound) =
                prepare_outbound(&mut tx, &attempt, &op, &tool_ports).await?
            else {
                return tx.commit().await.map(|_| ());
            };
            tx.commit().await?;
            let call = Call {
                cancel: lane.stop.child_token(),
                deadline: Instant::now() + TOOL_TIMEOUT,
            };
            let ports = &*lane.engine.ports;
            let pending = match outbound {
                Some(send) => send(call.clone()),
                None => ports.dispatch(&op, &call),
            };
            let result = timeout(TOOL_TIMEOUT, pending)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(Dispatch::Unknown);
            let receipt = ToolReceipt {
                attempt: &attempt,
                operation: &op,
                result: &result,
                mask: &tool_ports,
            };
            lane.store
                .register_result(&lane.ctx, &lane.fence, &receipt)
                .await
        });
    }
    let mut failure = None;
    while let Some(result) = work.join_next().await {
        match result.unwrap_or(Err(CoreError::Internal)) {
            Ok(()) | Err(CoreError::StaleFence) => (),
            Err(e) => failure = Some(e),
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(Some(Instant::now() + Duration::from_secs(1)))
}
/// Full pages continue without relying on a broadcast. A budget spent
/// waiting for locks or deferring every item must not spin on the writer.
fn batch_delay(batches: &[BatchProgress], idle: Duration) -> Duration {
    if !batches.iter().any(|batch| batch.more) {
        idle
    } else if batches
        .iter()
        .any(|batch| batch.more && batch.completed > 0)
    {
        Duration::ZERO
    } else {
        Duration::from_secs(1)
    }
}

pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: DISPATCH,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[DISPATCH],
        run: |job| Box::pin(dispatch(job, false)),
    },
    jobs::Job {
        name: MAINTAIN,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[MAINTAIN],
        run: |job| Box::pin(dispatch(job, true)),
    },
    jobs::Job {
        name: TOOLS,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[TOOLS, core_store::postgres::topics::OUTBOX],
        run: |job| Box::pin(tools(job)),
    },
    jobs::Job {
        name: "runtime.stop",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["runtime.stop"],
        run: |job| {
            Box::pin(async move {
                let driver = Driver::new(job).await?;
                let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
                let expired = tx.reap_expired_runs(&*driver.engine.ports).await?;
                // A backlog of blocked leases must not consume every stop tick.
                if tx.batch_full() {
                    tx.commit().await?;
                    tx = driver.store.write(&driver.ctx, &driver.fence).await?;
                }
                let stopped = tx.drain_stops(&*driver.engine.ports).await?;
                tx.commit().await?;
                let delay = batch_delay(&[expired, stopped], Duration::from_secs(1));
                Ok(Some(Instant::now() + delay))
            })
        },
    },
    jobs::Job {
        name: "runtime.prune",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["runtime.prune"],
        run: |job| {
            Box::pin(async move {
                let driver = Driver::new(job).await?;
                let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
                let batch = tx.prune_calls(&*driver.engine.ports, now()).await?;
                tx.commit().await?;
                let delay = batch_delay(&[batch], Duration::from_secs(60));
                Ok(Some(Instant::now() + delay))
            })
        },
    },
    jobs::Job {
        name: "queue.prune",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(3600)),
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |job| {
            Box::pin(async move {
                if matches!(job.phase, jobs::Phase::Recover) {
                    return Ok(None);
                }
                let store = job.state.store()?;
                let cutoff_ms = now() - core_store::postgres::DEFAULT_QUEUE_RETENTION_MS;
                for _ in 0..8 {
                    if job.stop.is_cancelled() {
                        break;
                    }
                    let mut tx = store.write(&job.context, &job.fence).await?;
                    let pruned = tx
                        .prune_terminal_queue_rows(
                            cutoff_ms,
                            core_store::postgres::DEFAULT_QUEUE_PRUNE_BATCH,
                        )
                        .await?;
                    tx.commit().await?;
                    if !pruned.more {
                        break;
                    }
                }
                Ok(None)
            })
        },
    },
];

#[cfg(test)]
mod tests;
