//! Internal only. The verified service principal names the target workspace.
mod bridge;
pub use bridge::NodeWecomBridge;
use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{extract::State, response::Response, routing::post};
#[cfg(test)]
use core_domain::access::Principal;
use core_domain::{
    CoreError,
    access::WorkspaceContext,
    domains::wecom::{Inventory, text},
    ports::Call,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Mutex, task::JoinSet, time::Instant};
use uuid::Uuid;
/// Supplied by the trusted cutover coordinator, never by an HTTP caller.
/// expected comes from the directory, independently of the snapshot files.
#[derive(Debug, Eq, PartialEq)]
pub struct Cutover {
    pub expected: std::collections::BTreeSet<uuid::Uuid>,
    pub inventory: Inventory,
}

const READINESS_DISABLED: u8 = 0;
const READINESS_PENDING: u8 = 1;
const READINESS_READY: u8 = 2;
const READINESS_FAILED: u8 = 3;

const DELETED_PAGE_LIMIT: i64 = 32;
const DELETED_CONCURRENCY: usize = 4;
const DELETED_ROUND_BUDGET: Duration = Duration::from_secs(6);
const DELETED_MAX_PAGES_PER_ROUND: usize = 8;
const DELETED_MAX_BACKOFF_SECS: u64 = 60;
const DELETED_MAX_BACKOFF_ENTRIES: usize = 4096;

#[derive(Debug, Default)]
struct DeletionCursor {
    after: Uuid,
    backoff: HashMap<Uuid, (u32, Instant)>,
}

impl DeletionCursor {
    fn is_due(&self, target: Uuid, now: Instant) -> bool {
        self.backoff
            .get(&target)
            .is_none_or(|&(_, due)| due <= now)
    }

    fn clear(&mut self, target: Uuid) {
        self.backoff.remove(&target);
    }

    fn record_failure(&mut self, target: Uuid, now: Instant) {
        if self.backoff.len() >= DELETED_MAX_BACKOFF_ENTRIES && !self.backoff.contains_key(&target)
        {
            self.backoff.retain(|_, &mut (_, due)| due > now);
            if self.backoff.len() >= DELETED_MAX_BACKOFF_ENTRIES
                && let Some(evict) = self
                    .backoff
                    .iter()
                    .min_by_key(|(_, (_, due))| *due)
                    .map(|(k, _)| *k)
            {
                self.backoff.remove(&evict);
            }
        }
        let failures = self
            .backoff
            .get(&target)
            .map_or(0, |&(count, _)| count)
            .saturating_add(1)
            .min(6);
        let delay = Duration::from_secs((1_u64 << failures).min(DELETED_MAX_BACKOFF_SECS));
        self.backoff.insert(target, (failures, now + delay));
    }
}

/// Process-local startup readiness barrier for WeCom cutover recovery.
///
/// When WeCom cutover is enabled, every boot starts `Pending` and blocks
/// `/internal/wecom/registry`, new legacy account enrollment, and
/// `wecom.legacy_bridge` with `CoreError::Busy` (HTTP 503, never 403) until
/// `wecom.registry` `Phase::Recover` installs or fingerprint-verifies the
/// manifest after acquiring the edge write lease. Permanent mismatch/invalid
/// errors latch `Failed` (staying fail-closed without stopping lease renewal).
const RECEIPT_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
const RECEIPT_PRUNE_BATCHES: usize = 16;

#[derive(Clone, Debug)]
pub struct WecomReadiness {
    state: Arc<AtomicU8>,
    cleanup: Arc<Mutex<DeletionCursor>>,
    bridge: Arc<Mutex<bridge::BridgeScheduler>>,
}

impl Default for WecomReadiness {
    fn default() -> Self {
        Self::disabled()
    }
}

impl WecomReadiness {
    pub fn disabled() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(READINESS_DISABLED)),
            cleanup: Default::default(),
            bridge: Default::default(),
        }
    }

    pub fn pending() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(READINESS_PENDING)),
            cleanup: Default::default(),
            bridge: Default::default(),
        }
    }

    pub(crate) fn bridge_scheduler(&self) -> Arc<Mutex<bridge::BridgeScheduler>> {
        self.bridge.clone()
    }

    pub fn is_required(&self) -> bool {
        self.state.load(Ordering::SeqCst) != READINESS_DISABLED
    }

    pub fn is_ready(&self) -> bool {
        self.state.load(Ordering::SeqCst) == READINESS_READY
    }

    pub fn is_failed(&self) -> bool {
        self.state.load(Ordering::SeqCst) == READINESS_FAILED
    }

    pub fn check(&self) -> core_domain::Result<()> {
        match self.state.load(Ordering::SeqCst) {
            READINESS_DISABLED | READINESS_READY => Ok(()),
            _ => Err(CoreError::Busy),
        }
    }

    pub(crate) fn mark_ready(&self) -> bool {
        self.state
            .compare_exchange(
                READINESS_PENDING,
                READINESS_READY,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
            || self.state.load(Ordering::SeqCst) == READINESS_READY
    }

    pub(crate) fn mark_failed(&self) {
        self.state.store(READINESS_FAILED, Ordering::SeqCst);
    }
}

pub const ROUTES: &[Route] = &[];
pub(crate) const REGISTRY: &str = "/internal/wecom/registry";
pub const INTERNAL_ROUTES: &[Route] =
    &[Route::new(REGISTRY, Timeout::Normal, || post(registry)).authenticate_only()];
async fn registry(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    super::identity::check_service_body(&ctx, &input.raw)?;
    let target = super::identity::service_target(&ctx, "wecom")?;
    if let Ok(readiness) = state.service::<WecomReadiness>() {
        readiness.check()?;
        if !readiness.is_required()
            && state
                .service::<Arc<super::identity::Gateway>>()?
                .is_unified()
        {
            let db = state.store()?;
            let fence = ctx.claim(db, &call).await?;
            let mut tx = db.write(&ctx, &fence).await?;
            tx.ensure_native_wecom_participant(target).await?;
            tx.commit().await?;
        }
    } else if state.service::<Cutover>().is_ok() {
        return Err(CoreError::Busy.into());
    }
    let v = &input.value;
    let op = text(&v["action"], 12)?;
    if op == "verified" {
        let after = core_domain::domains::wecom::optional(&v["after"], 128)?;
        let mut read = state.store()?.read(&ctx).await?;
        read.wecom_require_participant(target).await?;
        let rows = read.wecom_verified(target, after).await?;
        return Ok(legacy(LegacyResponse {
            status: 200,
            body: json!({"items":rows}),
        }));
    }
    let bot = text(&v["botId"], 128)?;
    let connector = text(&v["connectorId"], 100)?;
    let db = state.store()?;
    if matches!(op, "held" | "dial" | "available") {
        db.read(&ctx)
            .await?
            .wecom_check_registry(target, op, bot, connector)
            .await
            .map_err(|err| match err {
                CoreError::NotFound => core_domain::domains::wecom::missing_registration(),
                other => other,
            })?;
    } else if matches!(op, "claim" | "verify" | "cancel" | "release") {
        let fence = ctx.claim(db, &call).await?;
        let mut tx = db.write(&ctx, &fence).await?;
        tx.wecom_registry(target, op, bot, connector).await?;
        tx.commit().await?;
    } else {
        return Err(CoreError::Invalid.into());
    }
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "wecom.registry",
    owner: jobs::Owner::Edge,
    schedule: jobs::Schedule::Every(std::time::Duration::from_secs(15)),
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| {
        Box::pin(async move {
            let store = run.state.store()?;
            let readiness = run.state.service::<WecomReadiness>().ok();
            if matches!(run.phase, jobs::Phase::Recover) {
                if let Some(bootstrap) = run.state.optional_service::<Cutover>() {
                    if readiness.as_ref().is_some_and(|r| r.is_failed()) {
                        return Err(CoreError::InputMismatch);
                    }
                    let res = store
                        .write(&run.context, &run.fence)
                        .await?
                        .install_wecom_inventory(&bootstrap.expected, &bootstrap.inventory)
                        .await;
                    match res {
                        Ok(()) => {
                            if let Some(r) = readiness.as_ref() {
                                r.mark_ready();
                            }
                        }
                        Err(err) => {
                            if matches!(
                                err,
                                CoreError::InputMismatch
                                    | CoreError::Forbidden
                                    | CoreError::Invalid
                                    | CoreError::Legacy { status: 400, .. }
                            ) && let Some(r) = readiness.as_ref()
                            {
                                r.mark_failed();
                            }
                            // Never cancel shutdown here: keep write-lease
                            // renewal alive while readiness remains fail-closed.
                            return Err(err);
                        }
                    }
                } else if let Some(r) = readiness.as_ref()
                    && r.is_required()
                {
                    r.mark_failed();
                    return Err(CoreError::MissingService);
                }
            }
            if let Some(r) = readiness.as_ref() {
                r.check()?;
            }
            for _ in 0..64 {
                if store.revoked().is_cancelled() {
                    return Err(CoreError::StaleFence);
                }
                if run.stop.is_cancelled() {
                    break;
                }
                let mut tx = store.write(&run.context, &run.fence).await?;
                let more = tx.wecom_expire().await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            let receipt_cutoff = core_domain::domains::wecom::now() - RECEIPT_RETENTION_MS;
            for _ in 0..RECEIPT_PRUNE_BATCHES {
                if store.revoked().is_cancelled() {
                    return Err(CoreError::StaleFence);
                }
                if run.stop.is_cancelled() {
                    break;
                }
                let mut tx = store.write(&run.context, &run.fence).await?;
                let more = tx.wecom_prune_receipts(receipt_cutoff).await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            if let Ok(gateway) = run
                .state
                .service::<std::sync::Arc<super::identity::Gateway>>()
            {
                let cursor_state = readiness
                    .as_ref()
                    .map(|r| r.cleanup.clone())
                    .unwrap_or_default();
                drain_deleted_pending(
                    store,
                    &run.context,
                    &run.fence,
                    &run.stop,
                    &gateway,
                    readiness.as_ref().map(|r| r.as_ref()),
                    &cursor_state,
                )
                .await?;
            }
            if store.revoked().is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            Ok(None)
        })
    },
},
jobs::Job {
    name: "wecom.legacy_bridge",
    owner: jobs::Owner::Edge,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    wake_topics: &["wecom.legacy_bridge", core_store::postgres::topics::WECOM],
    run: |run| Box::pin(bridge::run_bridge_tick(run)),
}];

async fn drain_deleted_pending(
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    stop: &tokio_util::sync::CancellationToken,
    gateway: &Arc<super::identity::Gateway>,
    readiness: Option<&WecomReadiness>,
    cursor_state: &Arc<Mutex<DeletionCursor>>,
) -> core_domain::Result<()> {
    let revoked = store.revoked();
    let round_deadline = Instant::now() + DELETED_ROUND_BUDGET;
    let mut wrapped = false;
    for _ in 0..DELETED_MAX_PAGES_PER_ROUND {
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if let Some(r) = readiness {
            r.check()?;
        }
        if stop.is_cancelled() || Instant::now() >= round_deadline {
            break;
        }
        let after = cursor_state.lock().await.after;
        let page = store
            .read(ctx)
            .await?
            .wecom_deleted_pending(after, DELETED_PAGE_LIMIT)
            .await?;
        let full_page = page.len() == DELETED_PAGE_LIMIT as usize;
        let next_after = if full_page {
            page.last().map_or(Uuid::nil(), |&(wid, _)| wid)
        } else {
            Uuid::nil()
        };
        let now_inst = Instant::now();
        let ready: Vec<(Uuid, Uuid)> = {
            let mut guard = cursor_state.lock().await;
            guard.after = next_after;
            page.into_iter()
                .filter(|&(target, _)| guard.is_due(target, now_inst))
                .collect()
        };
        if !ready.is_empty() {
            let round_cancel = stop.child_token();
            let mut in_flight: JoinSet<(Uuid, Uuid, core_domain::Result<()>)> = JoinSet::new();
            let mut iter = ready.into_iter().peekable();
            let abort_stale = |round_cancel: &tokio_util::sync::CancellationToken,
                               in_flight: &mut JoinSet<(Uuid, Uuid, core_domain::Result<()>)>| {
                round_cancel.cancel();
                store.revoke();
                in_flight.abort_all();
            };

            while iter.peek().is_some() || !in_flight.is_empty() {
                while in_flight.len() < DELETED_CONCURRENCY && iter.peek().is_some() {
                    if revoked.is_cancelled() {
                        abort_stale(&round_cancel, &mut in_flight);
                        while in_flight.join_next().await.is_some() {}
                        return Err(CoreError::StaleFence);
                    }
                    if let Some(r) = readiness
                        && let Err(err) = r.check()
                    {
                        round_cancel.cancel();
                        in_flight.abort_all();
                        while in_flight.join_next().await.is_some() {}
                        return Err(err);
                    }
                    if stop.is_cancelled() || Instant::now() >= round_deadline {
                        break;
                    }
                    if let Err(err) = store.validate(ctx, fence).await {
                        round_cancel.cancel();
                        if err == CoreError::StaleFence {
                            store.revoke();
                        }
                        in_flight.abort_all();
                        while in_flight.join_next().await.is_some() {}
                        return Err(err);
                    }
                    let (target, deletion_id) = iter.next().unwrap();
                    let gateway = gateway.clone();
                    let task_cancel = round_cancel.child_token();
                    let task_revoked = revoked.clone();
                    in_flight.spawn(async move {
                        if task_revoked.is_cancelled() {
                            return (target, deletion_id, Err(CoreError::StaleFence));
                        }
                        let call = Call {
                            cancel: task_cancel.clone(),
                            deadline: (Instant::now() + Duration::from_secs(3)).min(round_deadline),
                        };
                        let res = tokio::select! {
                            biased;
                            () = task_revoked.cancelled() => {
                                task_cancel.cancel();
                                Err(CoreError::StaleFence)
                            }
                            r = gateway.confirm_legacy_stop(target, deletion_id, &call) => r,
                        };
                        (target, deletion_id, res)
                    });
                }

                if in_flight.is_empty() {
                    if revoked.is_cancelled() {
                        return Err(CoreError::StaleFence);
                    }
                    break;
                }

                let joined = tokio::select! {
                    biased;
                    () = revoked.cancelled() => {
                        abort_stale(&round_cancel, &mut in_flight);
                        while in_flight.join_next().await.is_some() {}
                        return Err(CoreError::StaleFence);
                    }
                    next = in_flight.join_next() => next,
                };
                let Some(outcome) = joined else {
                    break;
                };
                let (target, deletion_id, res) = match outcome {
                    Ok(v) => v,
                    Err(_) => {
                        if revoked.is_cancelled() {
                            abort_stale(&round_cancel, &mut in_flight);
                            while in_flight.join_next().await.is_some() {}
                            return Err(CoreError::StaleFence);
                        }
                        continue;
                    }
                };
                if revoked.is_cancelled() || matches!(res, Err(CoreError::StaleFence)) {
                    abort_stale(&round_cancel, &mut in_flight);
                    while in_flight.join_next().await.is_some() {}
                    return Err(CoreError::StaleFence);
                }
                match res {
                    Ok(()) => {
                        if let Some(r) = readiness
                            && let Err(err) = r.check()
                        {
                            round_cancel.cancel();
                            in_flight.abort_all();
                            while in_flight.join_next().await.is_some() {}
                            return Err(err);
                        }
                        if stop.is_cancelled() {
                            round_cancel.cancel();
                            in_flight.abort_all();
                            while in_flight.join_next().await.is_some() {}
                            break;
                        }
                        let mut tx = match store.write(ctx, fence).await {
                            Ok(tx) => tx,
                            Err(err) => {
                                round_cancel.cancel();
                                if err == CoreError::StaleFence {
                                    store.revoke();
                                }
                                in_flight.abort_all();
                                while in_flight.join_next().await.is_some() {}
                                return Err(err);
                            }
                        };
                        if let Err(err) = tx.wecom_release_deleted_account(target, deletion_id).await
                        {
                            round_cancel.cancel();
                            if err == CoreError::StaleFence {
                                store.revoke();
                            }
                            in_flight.abort_all();
                            while in_flight.join_next().await.is_some() {}
                            return Err(err);
                        }
                        if let Err(err) = tx.commit().await {
                            round_cancel.cancel();
                            if err == CoreError::StaleFence {
                                store.revoke();
                            }
                            in_flight.abort_all();
                            while in_flight.join_next().await.is_some() {}
                            return Err(err);
                        }
                        cursor_state.lock().await.clear(target);
                    }
                    Err(_) => {
                        if !stop.is_cancelled() && Instant::now() < round_deadline {
                            cursor_state
                                .lock()
                                .await
                                .record_failure(target, Instant::now());
                        }
                    }
                }
            }
        }
        if !full_page {
            if after.is_nil() || wrapped {
                break;
            }
            wrapped = true;
        }
    }
    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
