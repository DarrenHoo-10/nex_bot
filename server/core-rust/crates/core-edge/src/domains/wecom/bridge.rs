//! G-side legacy WeCom bridge client (`POST /internal/legacy/wecom/{events,pull,ack}`)
//! and fair per-workspace scheduler.
//!
//! Uses two independent `Backend` pools (`wake` limit 1, `sync` limit 4) separate
//! from general proxy and health traffic, verifies `legacy-wecom-reply` `{proof,body}`
//! replies against the original request envelope before parsing, enforces 64,000-byte
//! wire limits with chunked ACKs, never holds PG transactions across network awaits,
//! and preserves pending work across restarts, sequence rollbacks, and 64-wid page caps.
use crate::{
    domains::{
        identity::{Backend, Gateway},
        wecom::WecomReadiness,
    },
    http::jobs,
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        identity::{envelope, hex, sha},
        wecom::{
            ACK_PATH, AckError, AckResult, BRIDGE_WIRE_LIMIT, EVENTS_PATH, EventsResponse,
            MAX_EVENTS_WAIT_MS, MAX_EVENTS_WIDS, MAX_PULL_OPS, PULL_PATH, PullResponse,
            chunk_ack_results, now, parse_ack_ok_strict, verify_legacy_reply,
        },
    },
};
use core_store::{Store, WriteTx, postgres::PgStore};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const WAKE_TOTAL_BUDGET: Duration = Duration::from_secs(6);
const SYNC_CALL_BUDGET: Duration = Duration::from_secs(3);
const SYNC_CONCURRENCY: usize = 4;
const MAX_BACKOFF_SECS: u64 = 30;
const MAX_BACKOFF_ENTRIES: usize = 4096;
const EVENTS_REFRESH_WAVES: u32 = 4;
const EVENTS_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_EVENTS_BACKOFF_SECS: u64 = 8;
const OVERFLOW_IDLE_BACKOFF: Duration = Duration::from_secs(1);
const IDLE_BREATHER: Duration = Duration::from_millis(100);
const PENDING_WAIT: Duration = Duration::from_millis(250);
const FAILED_WAIT: Duration = Duration::from_secs(5);
const DISABLED_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct NodeWecomBridge {
    edge_wid: Uuid,
    epoch: u64,
    wake: Backend,
    sync: Backend,
}

impl NodeWecomBridge {
    pub(crate) fn new(edge_wid: Uuid, epoch: u64, wake: Backend, sync: Backend) -> Self {
        Self {
            edge_wid,
            epoch,
            wake,
            sync,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_signed(
        &self,
        backend: &Backend,
        wid: Uuid,
        path: &'static str,
        payload: Value,
        budget: Duration,
        cancel: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<String> {
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if cancel.is_cancelled() {
            return Err(CoreError::Busy);
        }
        let target = RouteTarget {
            wid,
            target: Target::Legacy,
        };
        let mut env = envelope(
            target,
            self.epoch,
            Uuid::new_v4(),
            None,
            format!("POST {path}"),
            path,
        )?;
        let data = serde_json::to_vec(&payload).map_err(|_| CoreError::Invalid)?;
        if data.len() > BRIDGE_WIRE_LIMIT {
            return Err(CoreError::Invalid);
        }
        let (salt, bound) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
        env.nonce = format!("{salt}~body~{}.{bound}", hex(&sha(&data)));
        let (encoded_env, signature) = backend.key.sign(&env)?.encode();
        let req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, encoded_env)
            .header(SIGNATURE, signature)
            .body(Body::from(data))
            .map_err(|_| CoreError::Internal)?;
        // Never exceed either the per-call budget or the envelope deadline.
        let env_rem_ms = env.deadline.saturating_sub(now()).max(0) as u64;
        let effective_budget = budget.min(Duration::from_millis(env_rem_ms));
        let deadline = Instant::now() + effective_budget;
        let work = async {
            if revoked.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let resp = backend.send(req).await?;
            if revoked.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            if resp.status() != axum::http::StatusCode::OK {
                return Err(CoreError::Busy);
            }
            let bytes = to_bytes(resp.into_body(), BRIDGE_WIRE_LIMIT)
                .await
                .map_err(|_| CoreError::Busy)?;
            if revoked.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            verify_legacy_reply(&backend.key, &env, &bytes, now())
        };
        tokio::select! {
            biased;
            _ = revoked.cancelled() => Err(CoreError::StaleFence),
            _ = cancel.cancelled() => Err(CoreError::Busy),
            res = tokio::time::timeout_at(deadline, work) => res.map_err(|_| CoreError::Busy)?,
        }
    }

    /// Long-poll N for legacy workspaces with pending WeCom operations.
    /// Uses `edgeWid` (`self.edge_wid`) and the dedicated `wake` (limit 1) pool.
    pub async fn events(
        &self,
        after_seq: u64,
        wait_ms: u64,
        cancel: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<EventsResponse> {
        let wait_ms = wait_ms.min(MAX_EVENTS_WAIT_MS);
        let body = self
            .post_signed(
                &self.wake,
                self.edge_wid,
                EVENTS_PATH,
                json!({ "afterSeq": after_seq, "waitMs": wait_ms }),
                WAKE_TOTAL_BUDGET,
                cancel,
                revoked,
            )
            .await?;
        EventsResponse::parse_strict(&body)
    }

    /// Pull up to 32 pending WeCom ops for a trusted legacy workspace.
    /// Uses the dedicated `sync` (limit 4) pool with a 3s call budget.
    pub async fn pull(
        &self,
        target_wid: Uuid,
        limit: usize,
        cancel: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<PullResponse> {
        let limit = limit.clamp(1, MAX_PULL_OPS);
        let body = self
            .post_signed(
                &self.sync,
                target_wid,
                PULL_PATH,
                json!({ "limit": limit }),
                SYNC_CALL_BUDGET,
                cancel,
                revoked,
            )
            .await?;
        PullResponse::parse_strict(&body)
    }

    /// Acknowledge a chunk of WeCom op results (strictly <= 64,000 bytes).
    /// Uses the dedicated `sync` (limit 4) pool with a 3s call budget.
    pub async fn ack(
        &self,
        target_wid: Uuid,
        results: &[AckResult],
        cancel: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<()> {
        let body = self
            .post_signed(
                &self.sync,
                target_wid,
                ACK_PATH,
                json!({ "results": results }),
                SYNC_CALL_BUDGET,
                cancel,
                revoked,
            )
            .await?;
        parse_ack_ok_strict(&body)
    }
}

#[derive(Debug)]
pub(crate) struct BridgeScheduler {
    seq: u64,
    pending: VecDeque<Uuid>,
    pending_set: HashSet<Uuid>,
    backoff: HashMap<Uuid, (u32, Instant)>,
    recheck_immediately: bool,
    page_overflow: bool,
    drained_since_events: bool,
    waves_since_events: u32,
    last_events_poll: Option<Instant>,
    events_backoff: Option<(u32, Instant)>,
}

impl Default for BridgeScheduler {
    fn default() -> Self {
        Self {
            seq: 0,
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            backoff: HashMap::new(),
            recheck_immediately: true,
            page_overflow: false,
            drained_since_events: false,
            waves_since_events: 0,
            last_events_poll: None,
            events_backoff: None,
        }
    }
}

impl BridgeScheduler {
    fn enqueue(&mut self, wid: Uuid) {
        if self.pending_set.insert(wid) {
            self.pending.push_back(wid);
        }
    }

    fn apply_events(&mut self, resp: EventsResponse, now_inst: Instant) {
        let overflow = resp.wids.len() >= MAX_EVENTS_WIDS;
        let rolled_back = resp.seq < self.seq;
        self.events_backoff = None;
        self.waves_since_events = 0;
        self.drained_since_events = false;
        self.last_events_poll = Some(now_inst);
        if overflow {
            // 64-wid page cap reached (including simultaneous rollback + overflow):
            // `resp.seq` is N's global event high-watermark, NOT proof that this
            // full page was read past. Keep `seq=0` so unread wids (#65+) are
            // never skipped by jumping to the high-watermark; N's agreed
            // contract fairly rotates deduplicated dirty wids across calls
            // without resetting on `afterSeq=0` or waiting for drain, while G
            // re-polls periodically during waves and on bounded idle backoff
            // (`OVERFLOW_IDLE_BACKOFF`) if all known wids are backed off.
            self.seq = 0;
            self.page_overflow = true;
            self.recheck_immediately = false;
        } else if rolled_back {
            // N restarted and rolled back its event sequence (`resp.seq < self.seq`):
            // reset seq to 0 (never `resp.seq`) so the immediate follow-up `events(0, 0)`
            // catches all pending workspaces from 1..=resp.seq on N's fresh boot.
            self.seq = 0;
            self.page_overflow = false;
            self.recheck_immediately = true;
        } else {
            self.seq = resp.seq;
            self.page_overflow = false;
            self.recheck_immediately = false;
        }
        for wid in resp.wids {
            self.enqueue(wid);
        }
    }

    fn record_events_failure(&mut self, now_inst: Instant) {
        let failures = self
            .events_backoff
            .map_or(0, |(count, _)| count)
            .saturating_add(1)
            .min(4);
        let delay = Duration::from_secs((1_u64 << (failures - 1)).min(MAX_EVENTS_BACKOFF_SECS));
        self.events_backoff = Some((failures, now_inst + delay));
        self.last_events_poll = Some(now_inst);
    }

    fn due_events_refresh(&self, now_inst: Instant) -> bool {
        self.waves_since_events >= EVENTS_REFRESH_WAVES
            || self
                .last_events_poll
                .is_none_or(|t| now_inst.saturating_duration_since(t) >= EVENTS_REFRESH_INTERVAL)
    }

    fn plan_poll(&self, now_inst: Instant) -> Option<(u64, u64)> {
        if self
            .events_backoff
            .is_some_and(|(_, due_at)| due_at > now_inst)
        {
            return None;
        }
        if self.recheck_immediately {
            return Some((self.seq, 0));
        }
        if self.has_due(now_inst) {
            // Under sustained backlog (`more`), periodically poll `events(seq, 0)`
            // non-blockingly so late-arriving workspaces can enqueue fairly.
            if self.due_events_refresh(now_inst) {
                return Some((self.seq, 0));
            }
            return None;
        }
        if self.page_overflow {
            if self.drained_since_events
                || self
                    .last_events_poll
                    .is_none_or(|t| now_inst.saturating_duration_since(t) >= OVERFLOW_IDLE_BACKOFF)
            {
                return Some((self.seq, 0));
            }
            return None;
        }
        if let Some(earliest) = self.earliest_backoff() {
            let rem = earliest
                .saturating_duration_since(now_inst)
                .as_millis()
                .min(u128::from(MAX_EVENTS_WAIT_MS)) as u64;
            return Some((self.seq, rem));
        }
        Some((self.seq, MAX_EVENTS_WAIT_MS))
    }

    fn take_due(&mut self, max: usize, now_inst: Instant) -> Vec<Uuid> {
        let mut out = Vec::with_capacity(max);
        let initial_len = self.pending.len();
        for _ in 0..initial_len {
            if out.len() >= max {
                break;
            }
            let Some(wid) = self.pending.pop_front() else {
                break;
            };
            let due = self
                .backoff
                .get(&wid)
                .is_none_or(|&(_, due_at)| due_at <= now_inst);
            if due {
                self.pending_set.remove(&wid);
                out.push(wid);
            } else {
                self.pending.push_back(wid);
            }
        }
        out
    }

    fn has_due(&self, now_inst: Instant) -> bool {
        self.pending.iter().any(|wid| {
            self.backoff
                .get(wid)
                .is_none_or(|&(_, due_at)| due_at <= now_inst)
        })
    }

    fn earliest_backoff(&self) -> Option<Instant> {
        self.pending
            .iter()
            .filter_map(|wid| self.backoff.get(wid).map(|&(_, due)| due))
            .min()
    }

    fn clear_backoff(&mut self, wid: Uuid) {
        self.backoff.remove(&wid);
    }

    fn record_failure(&mut self, wid: Uuid, now_inst: Instant) {
        if self.backoff.len() >= MAX_BACKOFF_ENTRIES && !self.backoff.contains_key(&wid) {
            self.backoff.retain(|_, &mut (_, due)| due > now_inst);
            if self.backoff.len() >= MAX_BACKOFF_ENTRIES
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
            .get(&wid)
            .map_or(0, |&(count, _)| count)
            .saturating_add(1)
            .min(5);
        let delay = Duration::from_secs((1_u64 << failures).min(MAX_BACKOFF_SECS));
        self.backoff.insert(wid, (failures, now_inst + delay));
        self.enqueue(wid);
    }

    fn record_outcomes(
        &mut self,
        outcomes: Vec<(Uuid, SyncOutcome)>,
        now_inst: Instant,
    ) -> bool {
        if !outcomes.is_empty() {
            self.waves_since_events = self.waves_since_events.saturating_add(1);
        }
        let mut stale = false;
        for (wid, outcome) in outcomes {
            match outcome {
                SyncOutcome::Done | SyncOutcome::Drop => {
                    self.clear_backoff(wid);
                    self.drained_since_events = true;
                }
                SyncOutcome::More => {
                    self.clear_backoff(wid);
                    self.enqueue(wid);
                }
                SyncOutcome::Busy | SyncOutcome::Retry => {
                    self.record_failure(wid, now_inst);
                }
                SyncOutcome::StaleFence => {
                    self.enqueue(wid);
                    stale = true;
                }
            }
        }
        stale
    }

    fn next_wake(&self, now_inst: Instant) -> Instant {
        if self.has_due(now_inst) {
            return now_inst;
        }
        let events_due = self.events_backoff.map(|(_, due)| due);
        let wid_due = self.earliest_backoff();
        if self.recheck_immediately {
            let target = events_due.unwrap_or(now_inst);
            return wid_due.map_or(target, |w| target.min(w)).max(now_inst);
        }
        if self.page_overflow {
            let overflow_due = if self.drained_since_events {
                now_inst
            } else {
                self.last_events_poll
                    .map_or(now_inst, |t| t + OVERFLOW_IDLE_BACKOFF)
            };
            let target = events_due.map_or(overflow_due, |e| e.max(overflow_due));
            return wid_due.map_or(target, |w| target.min(w)).max(now_inst);
        }
        if let Some(e) = events_due {
            return wid_due.map_or(e, |w| e.min(w)).max(now_inst);
        }
        let idle = now_inst + IDLE_BREATHER;
        wid_due.map_or(idle, |w| idle.min(w)).max(now_inst)
    }
}

enum SyncOutcome {
    Done,
    More,
    Busy,
    Drop,
    Retry,
    StaleFence,
}

fn fail_stale(store: &PgStore) -> SyncOutcome {
    store.revoke();
    SyncOutcome::StaleFence
}

async fn check_bridge_admission(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    gateway: &Gateway,
    target_wid: Uuid,
) -> std::result::Result<(), SyncOutcome> {
    if store.revoked().is_cancelled() {
        return Err(SyncOutcome::StaleFence);
    }
    match store.validate(ctx, fence).await {
        Ok(()) => {}
        Err(CoreError::StaleFence) => return Err(fail_stale(store)),
        Err(_) => return Err(SyncOutcome::Retry),
    }
    match gateway.admit_legacy(target_wid).await {
        Ok(()) => Ok(()),
        Err(CoreError::Forbidden) => Err(SyncOutcome::Drop),
        Err(CoreError::StaleFence) => Err(fail_stale(store)),
        Err(_) => match store.read(ctx).await {
            Ok(mut read) => match read.wecom_require_participant(target_wid).await {
                Err(CoreError::Forbidden) => Err(SyncOutcome::Drop),
                Err(CoreError::StaleFence) => Err(fail_stale(store)),
                _ => Err(SyncOutcome::Retry),
            },
            Err(CoreError::StaleFence) => Err(fail_stale(store)),
            Err(_) => Err(SyncOutcome::Retry),
        },
    }
}

async fn revalidate_chunk_before_ack(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    gateway: &Gateway,
    target_wid: Uuid,
    chunk: Vec<AckResult>,
) -> std::result::Result<Vec<AckResult>, SyncOutcome> {
    check_bridge_admission(store, ctx, fence, gateway, target_wid).await?;
    let mut read = match store.read(ctx).await {
        Ok(r) => r,
        Err(CoreError::StaleFence) => return Err(fail_stale(store)),
        Err(_) => return Err(SyncOutcome::Retry),
    };
    let updated = match read
        .wecom_revalidate_ack_chunk(target_wid, fence, chunk)
        .await
    {
        Ok(u) => u,
        Err(CoreError::StaleFence) => return Err(fail_stale(store)),
        Err(CoreError::Forbidden) => return Err(SyncOutcome::Drop),
        Err(_) => return Err(SyncOutcome::Retry),
    };
    // Release the PG read transaction strictly before re-checking local
    // protection log and performing the ACK network RPC.
    drop(read);
    if store.revoked().is_cancelled() {
        return Err(SyncOutcome::StaleFence);
    }
    match gateway.check_legacy_protection(target_wid) {
        Ok(()) => Ok(updated),
        Err(CoreError::StaleFence) => Err(fail_stale(store)),
        Err(_) => Err(SyncOutcome::Retry),
    }
}

#[allow(clippy::too_many_arguments)]
async fn sync_one_workspace(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    gateway: &Gateway,
    bridge: &NodeWecomBridge,
    target_wid: Uuid,
    stop: &CancellationToken,
    revoked: &CancellationToken,
) -> SyncOutcome {
    if revoked.is_cancelled() {
        return SyncOutcome::StaleFence;
    }
    if stop.is_cancelled() {
        return SyncOutcome::Retry;
    }
    if let Err(outcome) = check_bridge_admission(store, ctx, fence, gateway, target_wid).await {
        return outcome;
    }
    let pulled = match bridge.pull(target_wid, MAX_PULL_OPS, stop, revoked).await {
        Ok(p) => p,
        Err(CoreError::StaleFence) => return fail_stale(store),
        Err(_) => return SyncOutcome::Retry,
    };
    if pulled.ops.is_empty() {
        return if pulled.more {
            SyncOutcome::Busy
        } else {
            SyncOutcome::Done
        };
    }

    let mut results = Vec::with_capacity(pulled.ops.len());
    let mut had_busy = false;
    for op in pulled.ops {
        if revoked.is_cancelled() {
            return SyncOutcome::StaleFence;
        }
        if stop.is_cancelled() {
            return SyncOutcome::Retry;
        }
        match gateway.check_legacy_protection(target_wid) {
            Ok(()) => {}
            Err(CoreError::StaleFence) => return fail_stale(store),
            Err(_) => {
                return match store.read(ctx).await {
                    Ok(mut read) => match read.wecom_require_participant(target_wid).await {
                        Err(CoreError::Forbidden) => SyncOutcome::Drop,
                        Err(CoreError::StaleFence) => fail_stale(store),
                        _ => SyncOutcome::Retry,
                    },
                    Err(CoreError::StaleFence) => fail_stale(store),
                    Err(_) => SyncOutcome::Retry,
                };
            }
        }
        let res = if op.action.is_write() {
            let mut tx = match store.write(ctx, fence).await {
                Ok(tx) => tx,
                Err(CoreError::StaleFence) => return fail_stale(store),
                Err(_) => {
                    had_busy = true;
                    results.push(AckResult::err(op, AckError::Busy));
                    continue;
                }
            };
            match tx.wecom_bridge_write(target_wid, op.clone()).await {
                Ok(ack) => match tx.commit().await {
                    Ok(_) => {
                        if matches!(
                            ack.payload,
                            core_domain::domains::wecom::AckPayload::Error(AckError::Busy)
                        ) {
                            had_busy = true;
                        }
                        ack
                    }
                    Err(CoreError::StaleFence) => return fail_stale(store),
                    Err(_) => {
                        had_busy = true;
                        AckResult::err(op, AckError::Busy)
                    }
                },
                Err(CoreError::StaleFence) => return fail_stale(store),
                Err(_) => {
                    had_busy = true;
                    AckResult::err(op, AckError::Busy)
                }
            }
        } else {
            match store.read(ctx).await {
                Ok(mut read) => match read.wecom_bridge_read(target_wid, op.clone()).await {
                    Ok(ack) => {
                        if matches!(
                            ack.payload,
                            core_domain::domains::wecom::AckPayload::Error(AckError::Busy)
                        ) {
                            had_busy = true;
                        }
                        ack
                    }
                    Err(CoreError::StaleFence) => return fail_stale(store),
                    Err(_) => {
                        had_busy = true;
                        AckResult::err(op, AckError::Busy)
                    }
                },
                Err(CoreError::StaleFence) => return fail_stale(store),
                Err(_) => {
                    had_busy = true;
                    AckResult::err(op, AckError::Busy)
                }
            }
        };
        results.push(res);
    }

    let mut pending_chunks: VecDeque<Vec<AckResult>> =
        match chunk_ack_results(results, BRIDGE_WIRE_LIMIT) {
            Ok(c) => c.into(),
            Err(_) => return SyncOutcome::Retry,
        };
    while let Some(chunk) = pending_chunks.pop_front() {
        if revoked.is_cancelled() {
            return SyncOutcome::StaleFence;
        }
        if stop.is_cancelled() {
            return SyncOutcome::Retry;
        }
        // Re-validate BEFORE the first chunk AND before every subsequent chunk
        // against live admission, active write fence, protection log, and current
        // owner/generation/expiry (catching intra-batch `dial/held + release`,
        // isolation, lease takeover / P7001, rotation, or expiry before sending).
        let updated = match revalidate_chunk_before_ack(
            store, ctx, fence, gateway, target_wid, chunk,
        )
        .await
        {
            Ok(u) => u,
            Err(outcome) => return outcome,
        };
        if updated.iter().any(|r| {
            matches!(
                r.payload,
                core_domain::domains::wecom::AckPayload::Error(AckError::Busy)
            )
        }) {
            had_busy = true;
        }
        let mut split = match chunk_ack_results(updated, BRIDGE_WIRE_LIMIT) {
            Ok(c) => c,
            Err(_) => return SyncOutcome::Retry,
        };
        if split.is_empty() {
            continue;
        }
        let head = if split.len() > 1 {
            let head = split.remove(0);
            for tail in split.into_iter().rev() {
                pending_chunks.push_front(tail);
            }
            head
        } else {
            split.remove(0)
        };
        if revoked.is_cancelled() {
            return SyncOutcome::StaleFence;
        }
        match bridge.ack(target_wid, &head, stop, revoked).await {
            Ok(()) => {}
            Err(CoreError::StaleFence) => return fail_stale(store),
            Err(_) => return SyncOutcome::Retry,
        }
    }

    if had_busy {
        SyncOutcome::Busy
    } else if pulled.more {
        SyncOutcome::More
    } else {
        SyncOutcome::Done
    }
}

pub(super) async fn run_bridge_tick(run: jobs::Run) -> Result<Option<Instant>> {
    let Ok(readiness) = run.state.service::<WecomReadiness>() else {
        return Ok(Some(Instant::now() + DISABLED_WAIT));
    };
    if !readiness.is_required() {
        return Ok(Some(Instant::now() + DISABLED_WAIT));
    }
    if readiness.is_failed() {
        if matches!(run.phase, jobs::Phase::Recover) {
            return Err(CoreError::Busy);
        }
        return Ok(Some(Instant::now() + FAILED_WAIT));
    }
    if !readiness.is_ready() {
        if matches!(run.phase, jobs::Phase::Recover) {
            return Err(CoreError::Busy);
        }
        return Ok(Some(Instant::now() + PENDING_WAIT));
    }

    let Some(bridge) = run.state.optional_service::<NodeWecomBridge>() else {
        return Ok(Some(Instant::now() + DISABLED_WAIT));
    };
    let Ok(gateway) = run.state.service::<Arc<Gateway>>() else {
        return Ok(Some(Instant::now() + DISABLED_WAIT));
    };
    let store = run.state.store()?;
    let revoked = store.revoked();
    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    let scheduler = readiness.bridge_scheduler();

    if matches!(run.phase, jobs::Phase::Recover) {
        // Fresh boot/recover: reset cursor and force immediate non-blocking check.
        *scheduler.lock().await = BridgeScheduler::default();
        return Ok(Some(Instant::now()));
    }

    let poll = scheduler.lock().await.plan_poll(Instant::now());
    if let Some((after_seq, wait_ms)) = poll
        && !run.stop.is_cancelled()
    {
        match store.validate(&run.context, &run.fence).await {
            Ok(()) => match bridge.events(after_seq, wait_ms, &run.stop, &revoked).await {
                Ok(ev) => scheduler.lock().await.apply_events(ev, Instant::now()),
                Err(CoreError::StaleFence) => {
                    store.revoke();
                    return Err(CoreError::StaleFence);
                }
                Err(_) => {
                    // Transient `/events` error backs off independently without
                    // returning early, so already-due targeted retries still run.
                    scheduler
                        .lock()
                        .await
                        .record_events_failure(Instant::now());
                }
            },
            Err(CoreError::StaleFence) => {
                store.revoke();
                return Err(CoreError::StaleFence);
            }
            Err(_) => {
                scheduler
                    .lock()
                    .await
                    .record_events_failure(Instant::now());
            }
        }
    }

    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }

    let wave = scheduler.lock().await.take_due(SYNC_CONCURRENCY, Instant::now());
    if !wave.is_empty() && !run.stop.is_cancelled() {
        let wave_cancel = run.stop.child_token();
        let mut in_flight = tokio::task::JoinSet::new();
        for target_wid in wave {
            let store = store.clone();
            let ctx = run.context.clone();
            let fence = run.fence.clone();
            let gateway = gateway.as_ref().clone();
            let bridge = bridge.as_ref().clone();
            let cancel = wave_cancel.clone();
            let revoked = revoked.clone();
            in_flight.spawn(async move {
                let outcome = sync_one_workspace(
                    &store, &ctx, &fence, &gateway, &bridge, target_wid, &cancel, &revoked,
                )
                .await;
                (target_wid, outcome)
            });
        }

        let mut outcomes = Vec::with_capacity(in_flight.len());
        let mut stale = false;
        while !in_flight.is_empty() {
            tokio::select! {
                biased;
                () = revoked.cancelled() => {
                    stale = true;
                    wave_cancel.cancel();
                    in_flight.abort_all();
                    while in_flight.join_next().await.is_some() {}
                    break;
                }
                joined = in_flight.join_next() => match joined {
                    Some(Ok((wid, SyncOutcome::StaleFence))) => {
                        store.revoke();
                        stale = true;
                        wave_cancel.cancel();
                        in_flight.abort_all();
                        while in_flight.join_next().await.is_some() {}
                        outcomes.push((wid, SyncOutcome::StaleFence));
                        break;
                    }
                    Some(Ok((wid, outcome))) => {
                        outcomes.push((wid, outcome));
                    }
                    Some(Err(_)) => {
                        if revoked.is_cancelled() {
                            stale = true;
                            wave_cancel.cancel();
                            in_flight.abort_all();
                            while in_flight.join_next().await.is_some() {}
                            break;
                        }
                    }
                    None => break,
                },
            }
        }

        if !outcomes.is_empty() {
            stale |= scheduler
                .lock()
                .await
                .record_outcomes(outcomes, Instant::now());
        }
        if stale || revoked.is_cancelled() {
            store.revoke();
            return Err(CoreError::StaleFence);
        }
    }

    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }

    let next_wake = scheduler.lock().await.next_wake(Instant::now());
    Ok(Some(next_wake))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_preserves_work_on_seq_rollback_overflow_and_per_wid_backoff() {
        let mut sched = BridgeScheduler::default();
        assert!(sched.recheck_immediately);
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let now_inst = Instant::now();

        // Normal advance clears recheck_immediately.
        sched.apply_events(
            EventsResponse {
                seq: 10,
                wids: vec![a, b],
            },
            now_inst,
        );
        assert_eq!(sched.seq, 10);
        assert!(!sched.recheck_immediately);

        // `Busy` applies bounded per-wid backoff (never clearing backoff or starving `b`).
        let wave = sched.take_due(1, now_inst);
        assert_eq!(wave, vec![a]);
        assert!(!sched.record_outcomes(vec![(a, SyncOutcome::Busy)], now_inst));
        assert!(!sched.has_due(now_inst) || sched.take_due(4, now_inst) == vec![b]);
        assert!(sched.backoff.get(&a).is_some_and(|&(n, due)| n == 1 && due > now_inst));
        // Repeated `Busy` stays bounded at MAX_BACKOFF_SECS.
        let mut t = now_inst;
        for _ in 0..8 {
            t += Duration::from_secs(MAX_BACKOFF_SECS);
            let _ = sched.take_due(4, t);
            let _ = sched.record_outcomes(vec![(a, SyncOutcome::Busy)], t);
        }
        let &(count, due) = sched.backoff.get(&a).unwrap();
        assert_eq!(count, 5);
        assert_eq!(due.saturating_duration_since(t), Duration::from_secs(MAX_BACKOFF_SECS));

        // Sequence rollback (N restart: 10 -> 2) MUST reset seq to 0 (NOT 2!)
        // so the immediate `events(0, 0)` catches all events 1..=2, and must not loop on 0.
        sched.apply_events(
            EventsResponse {
                seq: 2,
                wids: vec![],
            },
            t,
        );
        assert_eq!(sched.seq, 0);
        assert!(sched.recheck_immediately);
        assert_eq!(sched.plan_poll(t), Some((0, 0)));
        sched.apply_events(
            EventsResponse {
                seq: 2,
                wids: vec![b],
            },
            t,
        );
        assert_eq!(sched.seq, 2);
        assert!(!sched.recheck_immediately);

        // 64-wid page cap (including simultaneous rollback + overflow) resets seq to 0,
        // avoids 0ms hot-spin when all 64 are backed off, and re-polls immediately once
        // draining frees slots.
        sched.seq = 200;
        let full_page: Vec<Uuid> = (0..MAX_EVENTS_WIDS).map(|_| Uuid::new_v4()).collect();
        sched.apply_events(
            EventsResponse {
                seq: 99,
                wids: full_page.clone(),
            },
            t,
        );
        assert_eq!(sched.seq, 0);
        assert!(sched.page_overflow);
        // If all 64 fail into backoff without draining, next_wake MUST NOT hot-spin at 0ms.
        let mut drained = Vec::new();
        while sched.has_due(t) {
            let w = sched.take_due(SYNC_CONCURRENCY, t);
            drained.extend(w.iter().copied());
            let outcomes = w.into_iter().map(|id| (id, SyncOutcome::Busy)).collect();
            let _ = sched.record_outcomes(outcomes, t);
        }
        assert!(!sched.has_due(t));
        assert_eq!(sched.plan_poll(t), None);
        assert!(sched.next_wake(t) > t);
        // Once a workspace drains (`Done`), page_overflow re-polls immediately at seq=0.
        let _ = sched.record_outcomes(vec![(full_page[0], SyncOutcome::Done)], t);
        assert_eq!(sched.plan_poll(t), Some((0, 0)));
    }

    #[test]
    fn scheduler_refreshes_events_under_sustained_more_backlog_and_tolerates_events_failure() {
        let mut sched = BridgeScheduler::default();
        let a = Uuid::new_v4();
        let late = Uuid::new_v4();
        let t0 = Instant::now();

        sched.apply_events(
            EventsResponse {
                seq: 1,
                wids: vec![a],
            },
            t0,
        );

        // Continuous `More` backlog on `a`: first EVENTS_REFRESH_WAVES-1 waves skip events,
        // then wave EVENTS_REFRESH_WAVES triggers a non-blocking `events(seq, 0)` refresh
        // so `late` enters the queue without waiting for `a` to finish.
        for wave_idx in 0..EVENTS_REFRESH_WAVES {
            assert_eq!(sched.plan_poll(t0), None, "wave {wave_idx} should drain backlog first");
            let w = sched.take_due(SYNC_CONCURRENCY, t0);
            assert_eq!(w, vec![a]);
            assert!(!sched.record_outcomes(vec![(a, SyncOutcome::More)], t0));
        }
        assert_eq!(sched.plan_poll(t0), Some((1, 0)));
        sched.apply_events(
            EventsResponse {
                seq: 2,
                wids: vec![late],
            },
            t0,
        );
        let next_wave = sched.take_due(SYNC_CONCURRENCY, t0);
        assert_eq!(next_wave, vec![a, late]);

        // Transient `/events` failure sets bounded events_backoff without blocking
        // already-due targeted retries or delaying an earlier per-wid backoff.
        assert!(!sched.record_outcomes(vec![(a, SyncOutcome::More)], t0));
        sched.waves_since_events = EVENTS_REFRESH_WAVES;
        assert_eq!(sched.plan_poll(t0), Some((2, 0)));
        sched.record_events_failure(t0);
        // While `/events` is backed off, plan_poll skips `/events` but `a` stays due
        // immediately (`next_wake == t0`) and can still be taken and retried!
        assert_eq!(sched.plan_poll(t0), None);
        assert_eq!(sched.next_wake(t0), t0);
        assert_eq!(sched.take_due(SYNC_CONCURRENCY, t0), vec![a]);

        // Even with a longer events_backoff (4s) vs a shorter wid backoff (2s),
        // next_wake wakes at the earlier wid backoff so targeted retries are never stalled.
        let t1 = t0 + Duration::from_secs(1);
        sched.record_events_failure(t1); // 2s -> t1 + 2s
        sched.record_events_failure(t1); // 4s -> t1 + 4s
        let _ = sched.record_outcomes(vec![(late, SyncOutcome::Retry)], t1); // 2s -> t1 + 2s
        assert_eq!(sched.next_wake(t1), t1 + Duration::from_secs(2));
        // At t1 + 2s, `/events` is still backed off until t1 + 4s, yet `late` is due now!
        let t2 = t1 + Duration::from_secs(2);
        assert_eq!(sched.plan_poll(t2), None);
        assert_eq!(sched.take_due(SYNC_CONCURRENCY, t2), vec![late]);
    }

    #[test]
    fn scheduler_overflow_fair_rotation_reaches_tail_129_without_clearing_busy_head() {
        let mut sched = BridgeScheduler::default();
        let mut dirty: Vec<Uuid> = (0..129).map(|_| Uuid::new_v4()).collect();
        let head_busy: HashSet<Uuid> = dirty[..MAX_EVENTS_WIDS].iter().copied().collect();
        let mut healthy_done: HashSet<Uuid> = HashSet::new();
        let mut cursor: usize = 0;
        let mut seq: u64 = 129;
        let mut t = Instant::now();

        let next_page = |dirty: &[Uuid], cursor: &mut usize, seq: u64| -> EventsResponse {
            let n = dirty.len().min(MAX_EVENTS_WIDS);
            let start = *cursor % dirty.len();
            let mut wids = Vec::with_capacity(n);
            for i in 0..n {
                wids.push(dirty[(start + i) % dirty.len()]);
            }
            *cursor = (start + n) % dirty.len();
            EventsResponse { seq, wids }
        };

        // 129 dirty wids: head 64 permanently Busy/Retry (ZERO Done), tail 65 healthy.
        for step in 0..120 {
            if let Some((after_seq, _)) = sched.plan_poll(t) {
                assert_eq!(
                    after_seq, 0,
                    "overflow must keep afterSeq=0 and never jump to global high-watermark"
                );
                let resp = next_page(&dirty, &mut cursor, seq);
                sched.apply_events(resp, t);
            }
            let wave = sched.take_due(SYNC_CONCURRENCY, t);
            if !wave.is_empty() {
                let mut outcomes = Vec::with_capacity(wave.len());
                for wid in wave {
                    if head_busy.contains(&wid) {
                        outcomes.push((
                            wid,
                            if step % 2 == 0 {
                                SyncOutcome::Busy
                            } else {
                                SyncOutcome::Retry
                            },
                        ));
                    } else {
                        healthy_done.insert(wid);
                        if let Some(pos) = dirty.iter().position(|&w| w == wid) {
                            dirty.remove(pos);
                            if pos < cursor {
                                cursor -= 1;
                            } else if !dirty.is_empty() {
                                cursor %= dirty.len();
                            }
                        }
                        outcomes.push((wid, SyncOutcome::Done));
                    }
                }
                assert!(!sched.record_outcomes(outcomes, t));
            } else {
                let wake = sched.next_wake(t);
                assert!(wake > t, "idle overflow must stay throttled");
                t = wake;
            }
            if healthy_done.len() == 65 {
                break;
            }
        }
        assert_eq!(healthy_done.len(), 65, "all 65 tail wids (#65..#129) must sync Done");
        assert_eq!(dirty.len(), MAX_EVENTS_WIDS, "none of the 64 busy head wids were cleared");

        // Late-arriving #130 arrives while all 64 busy head wids are in backoff -> must be
        // discovered via throttled overflow polling and synced without clearing head 64.
        while sched.has_due(t) {
            let w = sched.take_due(SYNC_CONCURRENCY, t);
            let outs = w.into_iter().map(|id| (id, SyncOutcome::Busy)).collect();
            assert!(!sched.record_outcomes(outs, t));
        }
        let late = Uuid::new_v4();
        seq += 1;
        dirty.push(late);
        let mut late_done = false;
        for _ in 0..10 {
            if let Some((after_seq, _)) = sched.plan_poll(t) {
                assert_eq!(after_seq, 0);
                let resp = next_page(&dirty, &mut cursor, seq);
                sched.apply_events(resp, t);
            }
            let wave = sched.take_due(SYNC_CONCURRENCY, t);
            if !wave.is_empty() {
                let mut outs = Vec::new();
                for wid in wave {
                    if wid == late {
                        late_done = true;
                        outs.push((wid, SyncOutcome::Done));
                    } else {
                        outs.push((wid, SyncOutcome::Busy));
                    }
                }
                assert!(!sched.record_outcomes(outs, t));
            } else {
                let wake = sched.next_wake(t);
                assert!(wake > t);
                t = wake;
            }
            if late_done {
                break;
            }
        }
        assert!(late_done, "late #130 must be discovered while head 64 remain backed off");
    }
}
