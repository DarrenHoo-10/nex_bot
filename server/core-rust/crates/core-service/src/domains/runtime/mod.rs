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
#[cfg(test)]
use core_runner::Runner;
use core_runner::supervisor::{Reservation, Supervisor};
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

mod active;
mod completion;
mod dispatch;
mod events;
mod tool_job;
use dispatch::dispatch;
use tool_job::tools;
#[cfg(test)]
use tool_job::{Preparation, prepare_outbound};
mod run_mask;
mod streaming;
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
    let task = text(&body.value.task_id, 100)?;
    let resume = uri.path() == "/api/resume";
    // Capture exactly the observed generation. A delayed HTTP completion
    // must never cancel a replacement runner registered after COMMIT.
    let observed = if resume {
        None
    } else {
        state
            .service::<Engine>()
            .ok()
            .and_then(|engine| engine.run_masks.for_task(ctx.wid(), task))
    };
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    tx.control_task(task, resume, &*state.service::<Links>()?.0)
        .await?;
    tx.commit().await?;
    if let Some(active) = observed {
        active.cancelled.cancel();
    }
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}

type Startup = Mutex<HashMap<(WorkspaceId, u64), Arc<completion::Scope>>>;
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
    memory: Option<Arc<crate::domains::memory::Config>>,
    sync: Option<Arc<crate::domains::sync_push::Sync>>,
    vault: Option<Arc<core_domain::domains::vault::VaultKey>>,
    job_concurrency: Option<Arc<jobs::JobConcurrency>>,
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
    async fn db_permit(&self, name: &str) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let Some(limit) = &self.job_concurrency else {
            return Ok(None);
        };
        limit
            .acquire_permit(name, &self.store.revoked(), &self.stop)
            .await
    }

    async fn new(job: jobs::Run) -> Result<Self> {
        let driver = Self {
            engine: job.state.service::<Engine>()?,
            memory: job.state.service::<crate::domains::memory::Config>().ok(),
            sync: job.state.service::<crate::domains::sync_push::Sync>().ok(),
            // A production runner must never stream without a masker.
            vault: Some(
                job.state
                    .service::<core_domain::domains::vault::VaultKey>()?,
            ),
            job_concurrency: job.state.optional_service::<jobs::JobConcurrency>(),
            store: job.state.store()?.clone(),
            ctx: job.context,
            fence: job.fence,
            stop: job.stop,
        };
        driver
            .scope()
            .await
            .ready
            .get_or_try_init(|| async {
                // No caller holds a DB permit while waiting for this OnceCell.
                let _permit = driver.db_permit(DISPATCH).await?;
                if driver.stop.is_cancelled() {
                    return Ok(());
                }
                let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
                tx.recover_runs(&*driver.engine.ports).await?;
                tx.commit().await?;
                Ok::<(), CoreError>(())
            })
            .await?;
        Ok(driver)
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
        let mut stream = self.new_stream(Arc::new(RunMasks::new()));
        self.process_with_state(run, event, call, media_cache, &mut stream)
            .await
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
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[TOOLS, core_store::postgres::topics::OUTBOX],
        run: |job| Box::pin(tools(job)),
    },
    jobs::Job {
        name: "runtime.completion",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongLived(Duration::from_secs(1)),
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |job| Box::pin(completion::retry_dropped(job)),
    },
    jobs::Job {
        name: "runtime.stop",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Cancel,
        wake_topics: &["runtime.stop"],
        run: |job| {
            Box::pin(async move {
                let driver = Driver::new(job).await?;
                let _permit = driver.db_permit("runtime.stop").await?;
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
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Cancel,
        wake_topics: &["runtime.prune"],
        run: |job| {
            Box::pin(async move {
                let driver = Driver::new(job).await?;
                let _permit = driver.db_permit("runtime.prune").await?;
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
