//! Edge-only generation-fenced and idempotent WeCom bridge operations for
//! legacy-zone (N) accounts.
use super::*;
use crate::postgres::PgRead;
use core_domain::access::WriteFence;
use core_domain::domains::wecom::{
    AckError, AckPayload, AckResult, BRIDGE_WIRE_LIMIT, BridgeAction, BridgeOp, MAX_VERIFIED_ITEMS,
    WINDOW, fit_verified_ack, now,
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(super) struct FenceRow {
    pub(super) wecom_bot_id: String,
    pub(super) provisional_expires_at: Option<i64>,
    pub(super) max_generation: i64,
    pub(super) released_generation: i64,
    pub(super) active_claim_op_id: Option<Uuid>,
}

impl FenceRow {
    pub(super) fn has_bridge_gen(&self) -> bool {
        self.max_generation > 0
    }
}

#[derive(Clone, Debug)]
pub(super) struct RegistryRow {
    pub(super) wecom_bot_id: String,
    pub(super) target_wid: Uuid,
    pub(super) connector_id: String,
    pub(super) expires_at: Option<i64>,
    pub(super) generation: i64,
}

#[derive(Clone, Copy, Debug)]
struct BridgeScope {
    cut: Uuid,
    epoch: i64,
    target: Uuid,
    at: i64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FenceUpdate<'a> {
    pub(super) wecom_bot_id: &'a str,
    pub(super) provisional_expires_at: Option<i64>,
    pub(super) max_generation: i64,
    pub(super) released_generation: i64,
    pub(super) active_claim_op_id: Option<Uuid>,
}

type RawReceiptRow = (String, bool, Option<String>, Option<bool>, Option<i64>);
type RawFenceRow = (String, Option<i64>, i64, i64, Option<Uuid>);

#[derive(Clone, Debug)]
struct ReceiptRow {
    request_hash: String,
    ok: bool,
    error_code: Option<String>,
    verified: Option<bool>,
    expires_at: Option<i64>,
}

fn map_account_error(err: CoreError) -> Result<AckError> {
    match err {
        CoreError::Forbidden => Ok(AckError::Denied),
        CoreError::Busy | CoreError::Timeout => Ok(AckError::Busy),
        other => Err(other),
    }
}

impl<M: Send> PgTx<M> {
    pub(super) async fn load_connector_fence(
        &mut self,
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        connector_id: &str,
        for_update: bool,
    ) -> Result<Option<FenceRow>> {
        let sql = if for_update {
            "SELECT wecom_bot_id, provisional_expires_at, max_generation, released_generation, active_claim_op_id
             FROM control.wecom_connector_fence
             WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4 AND connector_id=$5
             FOR UPDATE"
        } else {
            "SELECT wecom_bot_id, provisional_expires_at, max_generation, released_generation, active_claim_op_id
             FROM control.wecom_connector_fence
             WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4 AND connector_id=$5"
        };
        let row: Option<RawFenceRow> = sqlx::query_as(sql)
            .bind(self.context().wid())
            .bind(cut)
            .bind(epoch)
            .bind(target)
            .bind(connector_id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(
            |(
                wecom_bot_id,
                provisional_expires_at,
                max_generation,
                released_generation,
                active_claim_op_id,
            )| FenceRow {
                wecom_bot_id,
                provisional_expires_at,
                max_generation,
                released_generation,
                active_claim_op_id,
            },
        ))
    }

    pub(super) async fn load_registry_row(
        &mut self,
        bot_id: &str,
        for_update: bool,
    ) -> Result<Option<RegistryRow>> {
        let sql = if for_update {
            "SELECT wecom_bot_id, target_wid, connector_id, expires_at, generation
             FROM control.wecom_registry
             WHERE wid=$1 AND wecom_bot_id=$2
             FOR UPDATE"
        } else {
            "SELECT wecom_bot_id, target_wid, connector_id, expires_at, generation
             FROM control.wecom_registry
             WHERE wid=$1 AND wecom_bot_id=$2"
        };
        let row: Option<(String, Uuid, String, Option<i64>, i64)> = sqlx::query_as(sql)
            .bind(self.context().wid())
            .bind(bot_id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(
            |(wecom_bot_id, target_wid, connector_id, expires_at, generation)| RegistryRow {
                wecom_bot_id,
                target_wid,
                connector_id,
                expires_at,
                generation,
            },
        ))
    }

    pub(super) async fn load_connector_registry_row(
        &mut self,
        target: Uuid,
        connector_id: &str,
        for_update: bool,
    ) -> Result<Option<RegistryRow>> {
        let sql = if for_update {
            "SELECT wecom_bot_id, target_wid, connector_id, expires_at, generation
             FROM control.wecom_registry
             WHERE wid=$1 AND target_wid=$2 AND connector_id=$3
             FOR UPDATE"
        } else {
            "SELECT wecom_bot_id, target_wid, connector_id, expires_at, generation
             FROM control.wecom_registry
             WHERE wid=$1 AND target_wid=$2 AND connector_id=$3"
        };
        let row: Option<(String, Uuid, String, Option<i64>, i64)> = sqlx::query_as(sql)
            .bind(self.context().wid())
            .bind(target)
            .bind(connector_id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(
            |(wecom_bot_id, target_wid, connector_id, expires_at, generation)| RegistryRow {
                wecom_bot_id,
                target_wid,
                connector_id,
                expires_at,
                generation,
            },
        ))
    }
}

impl PgRead {
    /// Execute a read-only legacy WeCom bridge op (`verified | available | held | dial`)
    /// against current live PG state. Never relies on cached receipts.
    pub async fn wecom_bridge_read(&mut self, target: Uuid, op: BridgeOp) -> Result<AckResult> {
        if op.action.is_write() {
            return Err(CoreError::Invalid);
        }
        if op.validate_semantics().is_err() {
            return Ok(AckResult::err(op, AckError::Invalid));
        }
        if let Err(err) = self.wecom_require_participant(target).await {
            return Ok(AckResult::err(op, map_account_error(err)?));
        }
        let cut = self.cut_id();
        let epoch = self.context().cut_epoch() as i64;
        if op.action == BridgeAction::Verified {
            let after = op.after.as_deref().unwrap_or("");
            let mut rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT r.wecom_bot_id, r.connector_id
                 FROM control.wecom_registry r
                 JOIN control.wecom_participant p
                   ON p.wid=r.wid AND p.target_wid=r.target_wid
                 WHERE r.wid=$1 AND p.cut_id=$2 AND p.cut_epoch=$3
                   AND r.target_wid=$4 AND r.expires_at IS NULL
                   AND r.wecom_bot_id>$5
                 ORDER BY r.wecom_bot_id
                 LIMIT 65",
            )
            .bind(self.context().wid())
            .bind(cut)
            .bind(epoch)
            .bind(target)
            .bind(after)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let db_has_more = rows.len() > MAX_VERIFIED_ITEMS;
            rows.truncate(MAX_VERIFIED_ITEMS);
            return fit_verified_ack(op, rows, db_has_more, BRIDGE_WIRE_LIMIT);
        }
        let db_now: i64 = sqlx::query_scalar(
            "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let at = db_now.max(now());
        let fence = self
            .load_connector_fence(cut, epoch, target, &op.connector_id, false)
            .await?;
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, false)
            .await?;
        if fence.as_ref().is_some_and(|f| f.wecom_bot_id != op.bot_id)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
        {
            return Ok(AckResult::err(op, AckError::Mismatch));
        }
        if let Some(f) = &fence
            && f.has_bridge_gen()
            && (op.generation < f.max_generation || op.generation <= f.released_generation)
        {
            return Ok(AckResult::err(op, AckError::Stale));
        }
        let row = if conn_row.is_some() {
            conn_row
        } else {
            self.load_registry_row(&op.bot_id, false).await?
        };
        let same_live_verified = row.as_ref().is_some_and(|r| {
            r.target_wid == target && r.connector_id == op.connector_id && r.expires_at.is_none()
        });
        match op.action {
            BridgeAction::Available => {
                if !same_live_verified && let Some(f) = &fence {
                    match f.provisional_expires_at {
                        None => return Ok(AckResult::err(op, AckError::Stale)),
                        Some(pinned) => {
                            let eff = match &row {
                                Some(r)
                                    if r.target_wid == target
                                        && r.connector_id == op.connector_id
                                        && r.expires_at.is_some() =>
                                {
                                    pinned.min(r.expires_at.unwrap_or(pinned))
                                }
                                _ => pinned,
                            };
                            if eff <= at {
                                return Ok(AckResult::err(op, AckError::Expired));
                            }
                        }
                    }
                }
                let Some(r) = row else {
                    return Ok(AckResult::ok_empty(op));
                };
                if r.expires_at.is_some_and(|e| e <= at) {
                    if r.target_wid == target && r.connector_id == op.connector_id {
                        return Ok(AckResult::err(op, AckError::Expired));
                    }
                    return Ok(AckResult::ok_empty(op));
                }
                if r.target_wid != target || r.connector_id != op.connector_id {
                    return Ok(AckResult::err(op, AckError::Conflict));
                }
                if (r.generation > 0 && r.generation != op.generation)
                    || (r.generation == 0 && fence.as_ref().is_some_and(FenceRow::has_bridge_gen))
                {
                    return Ok(AckResult::err(op, AckError::Stale));
                }
                Ok(AckResult::ok_empty(op))
            }
            BridgeAction::Held | BridgeAction::Dial => {
                let Some(r) = row else {
                    let err = if fence
                        .as_ref()
                        .and_then(|f| f.provisional_expires_at)
                        .is_some_and(|e| e <= at)
                        || (op.created_at > 0 && op.created_at.saturating_add(WINDOW) <= at)
                    {
                        AckError::Expired
                    } else {
                        AckError::Mismatch
                    };
                    return Ok(AckResult::err(op, err));
                };
                if r.target_wid == target && r.connector_id == op.connector_id {
                    if let Some(r_exp) = r.expires_at {
                        let eff = fence
                            .as_ref()
                            .and_then(|f| f.provisional_expires_at)
                            .map_or(r_exp, |p| p.min(r_exp));
                        if eff <= at {
                            return Ok(AckResult::err(op, AckError::Expired));
                        }
                        if (r.generation > 0 && r.generation != op.generation)
                            || (r.generation == 0
                                && fence.as_ref().is_some_and(FenceRow::has_bridge_gen))
                        {
                            return Ok(AckResult::err(op, AckError::Stale));
                        }
                        if op.action == BridgeAction::Held || eff <= at + 30_000 {
                            return Ok(AckResult::err(op, AckError::Busy));
                        }
                        return Ok(AckResult::ok_lease(op, false, Some(eff)));
                    }
                    if (r.generation > 0 && r.generation != op.generation)
                        || (r.generation == 0
                            && fence.as_ref().is_some_and(FenceRow::has_bridge_gen))
                    {
                        return Ok(AckResult::err(op, AckError::Stale));
                    }
                    return Ok(AckResult::ok_lease(op, true, None));
                }
                if r.expires_at.is_some_and(|e| e <= at) {
                    let err = if fence
                        .as_ref()
                        .and_then(|f| f.provisional_expires_at)
                        .is_some_and(|e| e <= at)
                        || (op.created_at > 0 && op.created_at.saturating_add(WINDOW) <= at)
                    {
                        AckError::Expired
                    } else {
                        AckError::Mismatch
                    };
                    return Ok(AckResult::err(op, err));
                }
                Ok(AckResult::err(op, AckError::Conflict))
            }
            _ => Err(CoreError::Invalid),
        }
    }

    /// Re-validate a batch/chunk of bridge ACK results against the active edge
    /// write fence, live account participant/deletion status, and current
    /// owner/generation/expiry in one atomic read snapshot before sending ACK
    /// (outside any PG transaction during the HTTP call).
    ///
    /// Distinguishes:
    /// - Immutable non-permit write receipts (`cancel`, `release`, and errors):
    ///   preserved verbatim.
    /// - Live read/permit checks (`dial`, `held`, `available`, `verified`):
    ///   re-evaluated against live PG state so intra-batch `release` or
    ///   concurrent rotation/expiry/takeover never leaks a stale `ok: true`.
    /// - Lease-bearing write commits (`claim`, `verify`): preserve the original
    ///   committed receipt (including legitimate `claim -> verify` historical
    ///   facts) ONLY while the exact `(target, connector_id, generation)` lease
    ///   remains live and un-superseded; otherwise downgrade to `stale`,
    ///   `expired`, or `conflict`.
    pub async fn wecom_revalidate_ack_chunk(
        &mut self,
        target: Uuid,
        fence: &WriteFence,
        results: Vec<AckResult>,
    ) -> Result<Vec<AckResult>> {
        if fence.wid() != self.context().wid()
            || fence.cut_id() != self.cut_id()
            || fence.cut_epoch() != self.context().cut_epoch()
        {
            return Err(CoreError::StaleFence);
        }
        let cut_epoch = i64::try_from(fence.cut_epoch()).map_err(|_| CoreError::StaleFence)?;
        let epoch = i64::try_from(fence.epoch()).map_err(|_| CoreError::StaleFence)?;
        sqlx::query("SELECT control.validate($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(cut_epoch)
            .bind(fence.owner_boot())
            .bind(epoch)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.wecom_require_participant(target).await?;

        let cut = self.cut_id();
        let at = now();
        let mut out = Vec::with_capacity(results.len());
        for res in results {
            if !res.is_ok() {
                out.push(res);
                continue;
            }
            match res.op.action {
                BridgeAction::Cancel | BridgeAction::Release => {
                    out.push(res);
                }
                BridgeAction::Available
                | BridgeAction::Held
                | BridgeAction::Dial
                | BridgeAction::Verified => {
                    out.push(self.wecom_bridge_read(target, res.op).await?);
                }
                BridgeAction::Claim | BridgeAction::Verify => {
                    out.push(
                        self.revalidate_lease_commit(cut, cut_epoch, target, at, res)
                            .await?,
                    );
                }
            }
        }
        Ok(out)
    }

    async fn revalidate_lease_commit(
        &mut self,
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        at: i64,
        res: AckResult,
    ) -> Result<AckResult> {
        let AckPayload::Lease {
            verified: orig_verified,
            expires_at: orig_expires_at,
        } = res.payload
        else {
            return Ok(res);
        };
        let op = res.op;
        let conn_fence = self
            .load_connector_fence(cut, epoch, target, &op.connector_id, false)
            .await?;
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, false)
            .await?;
        if conn_fence
            .as_ref()
            .is_some_and(|f| f.wecom_bot_id != op.bot_id)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
        {
            return Ok(AckResult::err(op, AckError::Mismatch));
        }
        if let Some(f) = &conn_fence
            && f.has_bridge_gen()
            && (f.max_generation > op.generation || f.released_generation >= op.generation)
        {
            return Ok(AckResult::err(op, AckError::Stale));
        }
        let row = if conn_row.is_some() {
            conn_row
        } else {
            self.load_registry_row(&op.bot_id, false).await?
        };
        let Some(r) = row else {
            let err = if !orig_verified && orig_expires_at.is_some_and(|e| e <= at) {
                AckError::Expired
            } else {
                AckError::Stale
            };
            return Ok(AckResult::err(op, err));
        };
        if r.target_wid != target || r.connector_id != op.connector_id {
            let err = if !orig_verified && orig_expires_at.is_some_and(|e| e <= at) {
                AckError::Expired
            } else if r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > at) {
                AckError::Conflict
            } else {
                AckError::Stale
            };
            return Ok(AckResult::err(op, err));
        }
        if r.generation != op.generation {
            return Ok(AckResult::err(op, AckError::Stale));
        }
        if let Some(r_exp) = r.expires_at {
            let eff = conn_fence
                .as_ref()
                .and_then(|f| f.provisional_expires_at)
                .map_or(r_exp, |p| p.min(r_exp));
            if eff <= at {
                return Ok(AckResult::err(op, AckError::Expired));
            }
        }
        if op.action == BridgeAction::Verify && r.expires_at.is_some() {
            return Ok(AckResult::err(op, AckError::Stale));
        }
        // Lease is still live on the exact (target, connector_id, generation).
        // Preserve the original committed receipt (keeping legitimate
        // `claim -> verify` historical facts intact), upgrading only if a
        // provisional `claim`'s original deadline passed after `verify` already
        // made the live row permanently verified (`r.expires_at.is_none()`).
        if !orig_verified
            && r.expires_at.is_none()
            && orig_expires_at.is_some_and(|e| e <= at)
        {
            return Ok(AckResult::ok_lease(op, true, None));
        }
        Ok(AckResult {
            op,
            payload: AckPayload::Lease {
                verified: orig_verified,
                expires_at: orig_expires_at,
            },
        })
    }
}

impl PgWrite {
    /// Level 1 transaction-scoped advisory lock per `(wid, cut, epoch, target, op_id)`.
    /// Bit 63 is forced to 0 so it can never collide with Level 2 connector keys.
    /// Respects the connection's default `lock_timeout='200ms'`.
    pub(super) async fn lock_wecom_op(
        &mut self,
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        op_id: Uuid,
    ) -> Result<()> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(
                 (hashtextextended(
                     jsonb_build_array('wecom:op',$1::uuid,$2::uuid,$3::bigint,$4::uuid,$5::uuid)::text,
                     0
                 ) & $6::bigint)
             )",
        )
        .bind(self.context().wid())
        .bind(cut)
        .bind(epoch)
        .bind(target)
        .bind(op_id)
        .bind(i64::MAX)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Level 2 transaction-scoped advisory lock per `(wid, cut, epoch, target, connector_id)`.
    /// Shared by N bridge writes and W `gen=0` writes. Bit 63 is forced to 1 so
    /// it can never collide with Level 1 `opId` keys. Respects `lock_timeout='200ms'`.
    pub(super) async fn lock_wecom_conn(
        &mut self,
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        connector_id: &str,
    ) -> Result<()> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(
                 (hashtextextended(
                     jsonb_build_array('wecom:conn',$1::uuid,$2::uuid,$3::bigint,$4::uuid,$5::text)::text,
                     0
                 ) | $6::bigint)
             )",
        )
        .bind(self.context().wid())
        .bind(cut)
        .bind(epoch)
        .bind(target)
        .bind(connector_id)
        .bind(i64::MIN)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Post-lock fresh SQL validation of the active write fence plus real PG
    /// `clock_timestamp()` (not frozen transaction start time), ensuring a tx
    /// that waited on a lock cannot commit under a lost lease or stale clock.
    pub(super) async fn validate_wecom_write_and_clock(&mut self) -> Result<i64> {
        let cut = self.fence().cut_id();
        let cut_epoch =
            i64::try_from(self.fence().cut_epoch()).map_err(|_| CoreError::StaleFence)?;
        let boot = self.fence().owner_boot();
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::StaleFence)?;
        sqlx::query("SELECT control.validate($1,$2,$3,$4)")
            .bind(cut)
            .bind(cut_epoch)
            .bind(boot)
            .bind(epoch)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let db_now: i64 = sqlx::query_scalar(
            "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(db_now.max(now()))
    }

    async fn load_op_receipt(
        &mut self,
        scope: BridgeScope,
        op_id: Uuid,
    ) -> Result<Option<ReceiptRow>> {
        let row: Option<RawReceiptRow> = sqlx::query_as(
            "SELECT request_hash, ok, error_code, verified, expires_at
             FROM control.wecom_op_receipt
             WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4 AND op_id=$5",
        )
        .bind(self.context().wid())
        .bind(scope.cut)
        .bind(scope.epoch)
        .bind(scope.target)
        .bind(op_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(
            |(request_hash, ok, error_code, verified, expires_at)| ReceiptRow {
                request_hash,
                ok,
                error_code,
                verified,
                expires_at,
            },
        ))
    }

    async fn record_op_receipt(
        &mut self,
        scope: BridgeScope,
        op: &BridgeOp,
        req_hash: &str,
        result: &AckResult,
    ) -> Result<()> {
        let (ok, error_code, verified, expires_at) = match &result.payload {
            AckPayload::Empty => (true, None, None, None),
            AckPayload::Lease {
                verified,
                expires_at,
            } => (true, None, Some(*verified), *expires_at),
            AckPayload::Error(AckError::Busy) => return Ok(()),
            AckPayload::Error(err) => (false, Some(err.as_str()), None, None),
            AckPayload::Verified { .. } => return Err(CoreError::Invalid),
        };
        run!(
            self,
            "INSERT INTO control.wecom_op_receipt
                (wid, cut_id, cut_epoch, target_wid, op_id, request_hash, action,
                 wecom_bot_id, connector_id, generation, created_at_op,
                 ok, error_code, verified, expires_at, recorded_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
            scope.cut,
            scope.epoch,
            scope.target,
            op.op_id,
            req_hash,
            op.action.as_str(),
            &op.bot_id,
            &op.connector_id,
            op.generation,
            op.created_at,
            ok,
            error_code,
            verified,
            expires_at,
            scope.at
        );
        Ok(())
    }

    pub(super) async fn upsert_connector_fence(
        &mut self,
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        connector_id: &str,
        updated_at: i64,
        update: FenceUpdate<'_>,
    ) -> Result<()> {
        run!(
            self,
            "INSERT INTO control.wecom_connector_fence
                (wid, cut_id, cut_epoch, target_wid, connector_id,
                 wecom_bot_id, provisional_expires_at,
                 max_generation, released_generation, active_claim_op_id, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             ON CONFLICT (wid, cut_id, cut_epoch, target_wid, connector_id) DO UPDATE
             SET max_generation = GREATEST(control.wecom_connector_fence.max_generation, excluded.max_generation),
                 released_generation = GREATEST(control.wecom_connector_fence.released_generation, excluded.released_generation),
                 active_claim_op_id = excluded.active_claim_op_id,
                 updated_at = excluded.updated_at",
            cut,
            epoch,
            target,
            connector_id,
            update.wecom_bot_id,
            update.provisional_expires_at,
            update.max_generation,
            update.released_generation,
            update.active_claim_op_id,
            updated_at
        );
        Ok(())
    }

    /// Execute a write legacy WeCom bridge op (`claim | verify | cancel | release`)
    /// with generation fencing and single-transaction receipt persistence.
    ///
    /// Guarantees:
    /// - Tiered pre-read transaction advisory locks: Level 1 (`opId`) before
    ///   receipt read, then Level 2 (`connector_id`) before fence/registry reads,
    ///   with post-lock fresh SQL re-checks of write authority, clock, account
    ///   admission, and entity binding.
    /// - Same `opId` with different params -> `conflict` without touching any
    ///   connector lock or state.
    /// - Same `opId` replay for `claim`/`verify` re-validates live liveness & fence
    ///   under Level 2 lock with a fresh clock.
    /// - Two different `claim` `opId`s on the same generation -> `conflict`.
    /// - Late `claim` after `release`/`cancel`, or old `verify`/`cancel`/`release`
    ///   against a newer generation -> `stale`.
    /// - Cutover-imported `generation=0` row transitions strictly on same
    ///   `(target_wid, connector_id, wecom_bot_id)` while preserving verified/expiry.
    /// - Runtime `claim` clamps `createdAt` to `<= now()` and never refreshes an
    ///   expired 15-minute window.
    pub async fn wecom_bridge_write(&mut self, target: Uuid, op: BridgeOp) -> Result<AckResult> {
        if !op.action.is_write() {
            return Err(CoreError::Invalid);
        }
        if op.validate_semantics().is_err() {
            return Ok(AckResult::err(op, AckError::Invalid));
        }
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        let req_hash = op.request_hash();

        // 1) Level 1 (`opId`) lock BEFORE reading receipts, then post-lock fresh
        // SQL re-check of write authority, clock, and account status.
        self.lock_wecom_op(cut, epoch, target, op.op_id).await?;
        let at_l1 = self.validate_wecom_write_and_clock().await?;
        if let Err(err) = self.require_wecom_account(target).await {
            return Ok(AckResult::err(op, map_account_error(err)?));
        }
        let mut scope = BridgeScope {
            cut,
            epoch,
            target,
            at: at_l1,
        };

        // 2) Replay check on durable receipt ledger (never trusts stale `ok` for live leases).
        if let Some(receipt) = self.load_op_receipt(scope, op.op_id).await? {
            if receipt.request_hash != req_hash {
                return Ok(AckResult::err(op, AckError::Conflict));
            }
            if !receipt.ok {
                let err = receipt
                    .error_code
                    .as_deref()
                    .and_then(AckError::parse)
                    .unwrap_or(AckError::Conflict);
                return Ok(AckResult::err(op, err));
            }
            match op.action {
                BridgeAction::Cancel | BridgeAction::Release => {
                    return Ok(AckResult::ok_empty(op));
                }
                BridgeAction::Claim | BridgeAction::Verify => {
                    // Live status check requires Level 2 (`conn`) serialization + fresh clock.
                    self.lock_wecom_conn(cut, epoch, target, &op.connector_id)
                        .await?;
                    scope.at = self.validate_wecom_write_and_clock().await?;
                    if let Err(err) = self.require_wecom_account(target).await {
                        return Ok(AckResult::err(op, map_account_error(err)?));
                    }
                    let fence = self
                        .load_connector_fence(
                            scope.cut,
                            scope.epoch,
                            scope.target,
                            &op.connector_id,
                            false,
                        )
                        .await?;
                    let conn_row = self
                        .load_connector_registry_row(scope.target, &op.connector_id, false)
                        .await?;
                    if fence.as_ref().is_some_and(|f| f.wecom_bot_id != op.bot_id)
                        || conn_row
                            .as_ref()
                            .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
                    {
                        return Ok(AckResult::err(op, AckError::Mismatch));
                    }
                    if let Some(f) = &fence
                        && f.has_bridge_gen()
                        && (f.max_generation > op.generation
                            || f.released_generation >= op.generation)
                    {
                        return Ok(AckResult::err(op, AckError::Stale));
                    }
                    let row = if conn_row.is_some() {
                        conn_row
                    } else {
                        self.load_registry_row(&op.bot_id, false).await?
                    };
                    if let Some(r) = row
                        && r.target_wid == scope.target
                        && r.connector_id == op.connector_id
                        && r.generation == op.generation
                    {
                        if let Some(r_exp) = r.expires_at {
                            let eff = fence
                                .as_ref()
                                .and_then(|f| f.provisional_expires_at)
                                .map_or(r_exp, |p| p.min(r_exp));
                            if eff <= scope.at {
                                return Ok(AckResult::err(op, AckError::Expired));
                            }
                            if op.action == BridgeAction::Verify {
                                return Ok(AckResult::err(op, AckError::Stale));
                            }
                            return Ok(AckResult::ok_lease(op, false, Some(eff)));
                        }
                        return Ok(AckResult::ok_lease(op, true, None));
                    }
                    if receipt.verified == Some(false)
                        && receipt.expires_at.is_some_and(|e| e <= scope.at)
                    {
                        return Ok(AckResult::err(op, AckError::Expired));
                    }
                    return Ok(AckResult::err(op, AckError::Stale));
                }
                _ => return Err(CoreError::Invalid),
            }
        }

        // 3) Level 2 (`conn`) lock BEFORE reading connector fence or registry rows,
        // followed by post-lock fresh SQL re-check of write authority, clock, and account.
        self.lock_wecom_conn(cut, epoch, target, &op.connector_id)
            .await?;
        scope.at = self.validate_wecom_write_and_clock().await?;
        if let Err(err) = self.require_wecom_account(target).await {
            return Ok(AckResult::err(op, map_account_error(err)?));
        }
        let fence = self
            .load_connector_fence(scope.cut, scope.epoch, scope.target, &op.connector_id, true)
            .await?;

        let result = match op.action {
            BridgeAction::Claim => self.exec_bridge_claim(scope, &op, fence.as_ref()).await?,
            BridgeAction::Verify => self.exec_bridge_verify(scope, &op, fence.as_ref()).await?,
            BridgeAction::Cancel => self.exec_bridge_cancel(scope, &op, fence.as_ref()).await?,
            BridgeAction::Release => self.exec_bridge_release(scope, &op, fence.as_ref()).await?,
            _ => return Err(CoreError::Invalid),
        };

        // 4) Persist receipt atomically in the same fenced transaction.
        self.record_op_receipt(scope, &op, &req_hash, &result)
            .await?;
        Ok(result)
    }

    async fn exec_bridge_claim(
        &mut self,
        scope: BridgeScope,
        op: &BridgeOp,
        fence: Option<&FenceRow>,
    ) -> Result<AckResult> {
        let BridgeScope { target, at, .. } = scope;
        if op.created_at <= 0 {
            return Ok(AckResult::err(op.clone(), AckError::Invalid));
        }
        if let Some(f) = fence {
            if f.wecom_bot_id != op.bot_id {
                return Ok(AckResult::err(op.clone(), AckError::Mismatch));
            }
            if f.has_bridge_gen() {
                if op.generation < f.max_generation || op.generation <= f.released_generation {
                    return Ok(AckResult::err(op.clone(), AckError::Stale));
                }
                if op.generation == f.max_generation {
                    // Another opId already touched/claimed this exact generation.
                    return Ok(AckResult::err(op.clone(), AckError::Conflict));
                }
            }
        }
        // Under Level 2 connector lock, inspect any existing registry row held by this connector.
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, true)
            .await?;
        if let Some(cr) = &conn_row
            && cr.wecom_bot_id != op.bot_id
        {
            return Ok(AckResult::err(op.clone(), AckError::Mismatch));
        }

        let prior_released = fence.map_or(0, |f| f.released_generation);
        let mut row = if conn_row.is_some() {
            conn_row
        } else {
            self.load_registry_row(&op.bot_id, true).await?
        };

        // 1) Live verified same-entity row stays permanently verified on generation transition.
        if let Some(r) = &row
            && r.target_wid == target
            && r.connector_id == op.connector_id
            && r.expires_at.is_none()
        {
            if r.generation > op.generation
                || (r.generation == 0 && fence.is_some_and(FenceRow::has_bridge_gen))
            {
                return Ok(AckResult::err(op.clone(), AckError::Stale));
            }
            run!(
                self,
                "UPDATE control.wecom_registry
                 SET generation=$3, claim_op_id=$4
                 WHERE wid=$1 AND wecom_bot_id=$2",
                &op.bot_id,
                op.generation,
                op.op_id
            );
            self.upsert_connector_fence(
                scope.cut,
                scope.epoch,
                scope.target,
                &op.connector_id,
                scope.at,
                FenceUpdate {
                    wecom_bot_id: &op.bot_id,
                    provisional_expires_at: fence.and_then(|f| f.provisional_expires_at),
                    max_generation: op.generation,
                    released_generation: prior_released,
                    active_claim_op_id: Some(op.op_id),
                },
            )
            .await?;
            return Ok(AckResult::ok_lease(op.clone(), true, None));
        }

        // 2) Cutover-imported verified entity (`provisional_expires_at IS NULL`) whose
        // live verified row is gone MUST NEVER be treated as a new provisional lease or
        // permanent verified proof.
        if let Some(f) = fence
            && f.provisional_expires_at.is_none()
        {
            if let Some(r) = &row
                && (r.target_wid != target || r.connector_id != op.connector_id)
                && (r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > at))
            {
                return Ok(AckResult::err(op.clone(), AckError::Conflict));
            }
            return Ok(AckResult::err(op.clone(), AckError::Stale));
        }

        // 3) Permanently pin original `created_at + WINDOW` per real entity.
        // Only a genuinely new N entity (`fence.is_none()`) initializes from
        // `min(createdAt, at) + WINDOW`; existing entities take the stricter of
        // the pinned fence deadline and any live/expired same-entity row.
        let mut pinned_exp = match fence {
            Some(f) => f.provisional_expires_at.unwrap_or(0),
            None => op.created_at.min(at).saturating_add(WINDOW),
        };
        if let Some(r) = &row
            && r.target_wid == target
            && r.connector_id == op.connector_id
        {
            if r.generation > op.generation
                || (r.generation == 0 && fence.is_some_and(FenceRow::has_bridge_gen))
            {
                return Ok(AckResult::err(op.clone(), AckError::Stale));
            }
            if let Some(old_exp) = r.expires_at {
                pinned_exp = pinned_exp.min(old_exp);
            }
        }
        // Equality is expired (`<= at`). A valid first N claim that arrives already
        // expired MUST still persist its pinned deadline fact on the fence so later
        // retries with a newer createdAt or higher generation cannot revive it.
        if pinned_exp <= at {
            if fence.is_none() {
                self.upsert_connector_fence(
                    scope.cut,
                    scope.epoch,
                    scope.target,
                    &op.connector_id,
                    scope.at,
                    FenceUpdate {
                        wecom_bot_id: &op.bot_id,
                        provisional_expires_at: Some(pinned_exp),
                        max_generation: op.generation,
                        released_generation: op.generation,
                        active_claim_op_id: None,
                    },
                )
                .await?;
            }
            return Ok(AckResult::err(op.clone(), AckError::Expired));
        }

        let mut cur_at = at;
        loop {
            match row {
                Some(r) if r.target_wid == target && r.connector_id == op.connector_id => {
                    if r.generation > op.generation
                        || (r.generation == 0 && fence.is_some_and(FenceRow::has_bridge_gen))
                    {
                        return Ok(AckResult::err(op.clone(), AckError::Stale));
                    }
                    let next_exp = r.expires_at.map_or(pinned_exp, |old| old.min(pinned_exp));
                    if next_exp <= cur_at {
                        return Ok(AckResult::err(op.clone(), AckError::Expired));
                    }
                    run!(
                        self,
                        "UPDATE control.wecom_registry
                         SET expires_at=$3, generation=$4, claim_op_id=$5
                         WHERE wid=$1 AND wecom_bot_id=$2",
                        &op.bot_id,
                        next_exp,
                        op.generation,
                        op.op_id
                    );
                    self.upsert_connector_fence(
                        scope.cut,
                        scope.epoch,
                        scope.target,
                        &op.connector_id,
                        cur_at,
                        FenceUpdate {
                            wecom_bot_id: &op.bot_id,
                            provisional_expires_at: Some(pinned_exp),
                            max_generation: op.generation,
                            released_generation: prior_released,
                            active_claim_op_id: Some(op.op_id),
                        },
                    )
                    .await?;
                    return Ok(AckResult::ok_lease(op.clone(), false, Some(next_exp)));
                }
                Some(r) => {
                    // Row belongs to a different account or connector.
                    if r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > cur_at) {
                        return Ok(AckResult::err(op.clone(), AckError::Conflict));
                    }
                    if pinned_exp <= cur_at {
                        return Ok(AckResult::err(op.clone(), AckError::Expired));
                    }
                    run!(
                        self,
                        "UPDATE control.wecom_registry
                         SET target_wid=$3, connector_id=$4, expires_at=$5, generation=$6, claim_op_id=$7
                         WHERE wid=$1 AND wecom_bot_id=$2",
                        &op.bot_id,
                        target,
                        &op.connector_id,
                        pinned_exp,
                        op.generation,
                        op.op_id
                    );
                    self.upsert_connector_fence(
                        scope.cut,
                        scope.epoch,
                        scope.target,
                        &op.connector_id,
                        cur_at,
                        FenceUpdate {
                            wecom_bot_id: &op.bot_id,
                            provisional_expires_at: Some(pinned_exp),
                            max_generation: op.generation,
                            released_generation: prior_released,
                            active_claim_op_id: Some(op.op_id),
                        },
                    )
                    .await?;
                    return Ok(AckResult::ok_lease(op.clone(), false, Some(pinned_exp)));
                }
                None => {
                    if pinned_exp <= cur_at {
                        return Ok(AckResult::err(op.clone(), AckError::Expired));
                    }
                    let inserted = run!(
                        self,
                        "INSERT INTO control.wecom_registry
                            (wid, wecom_bot_id, target_wid, connector_id, expires_at, generation, claim_op_id)
                         VALUES ($1,$2,$3,$4,$5,$6,$7)
                         ON CONFLICT (wid, wecom_bot_id) DO NOTHING",
                        &op.bot_id,
                        target,
                        &op.connector_id,
                        pinned_exp,
                        op.generation,
                        op.op_id
                    );
                    if inserted == 0 {
                        // A concurrent connector just inserted `wecom_bot_id`; re-read under FOR UPDATE.
                        cur_at = self.validate_wecom_write_and_clock().await?;
                        row = self.load_registry_row(&op.bot_id, true).await?;
                        if row.is_none() {
                            return Ok(AckResult::err(op.clone(), AckError::Conflict));
                        }
                        continue;
                    }
                    self.upsert_connector_fence(
                        scope.cut,
                        scope.epoch,
                        scope.target,
                        &op.connector_id,
                        cur_at,
                        FenceUpdate {
                            wecom_bot_id: &op.bot_id,
                            provisional_expires_at: Some(pinned_exp),
                            max_generation: op.generation,
                            released_generation: prior_released,
                            active_claim_op_id: Some(op.op_id),
                        },
                    )
                    .await?;
                    return Ok(AckResult::ok_lease(op.clone(), false, Some(pinned_exp)));
                }
            }
        }
    }

    async fn exec_bridge_verify(
        &mut self,
        scope: BridgeScope,
        op: &BridgeOp,
        fence: Option<&FenceRow>,
    ) -> Result<AckResult> {
        let BridgeScope { target, at, .. } = scope;
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, true)
            .await?;
        if fence.is_some_and(|f| f.wecom_bot_id != op.bot_id)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
        {
            return Ok(AckResult::err(op.clone(), AckError::Mismatch));
        }
        if let Some(f) = fence
            && f.has_bridge_gen()
            && (op.generation < f.max_generation || op.generation <= f.released_generation)
        {
            return Ok(AckResult::err(op.clone(), AckError::Stale));
        }
        let row = if conn_row.is_some() {
            conn_row
        } else {
            self.load_registry_row(&op.bot_id, true).await?
        };
        let Some(r) = row else {
            let err = if op.created_at > 0 && op.created_at.saturating_add(WINDOW) <= at {
                AckError::Expired
            } else {
                AckError::Mismatch
            };
            return Ok(AckResult::err(op.clone(), err));
        };
        if r.target_wid != target || r.connector_id != op.connector_id {
            if r.expires_at.is_some_and(|e| e <= at) {
                return Ok(AckResult::err(op.clone(), AckError::Mismatch));
            }
            return Ok(AckResult::err(op.clone(), AckError::Conflict));
        }
        if r.generation > 0 {
            if op.generation < r.generation {
                return Ok(AckResult::err(op.clone(), AckError::Stale));
            }
            if op.generation > r.generation {
                return Ok(AckResult::err(op.clone(), AckError::Mismatch));
            }
        } else if fence.is_some_and(FenceRow::has_bridge_gen) {
            return Ok(AckResult::err(op.clone(), AckError::Stale));
        }
        if let Some(r_exp) = r.expires_at {
            let eff = fence
                .and_then(|f| f.provisional_expires_at)
                .map_or(r_exp, |p| p.min(r_exp));
            if eff <= at {
                return Ok(AckResult::err(op.clone(), AckError::Expired));
            }
        }
        run!(
            self,
            "UPDATE control.wecom_registry
             SET expires_at=NULL, generation=$3
             WHERE wid=$1 AND wecom_bot_id=$2",
            &op.bot_id,
            op.generation
        );
        let prior_released = fence.map_or(0, |f| f.released_generation);
        let active_claim = fence.and_then(|f| {
            (f.max_generation == op.generation)
                .then_some(f.active_claim_op_id)
                .flatten()
        });
        let prov_exp = fence
            .and_then(|f| f.provisional_expires_at)
            .or(r.expires_at)
            .or_else(|| {
                (op.created_at > 0).then_some(op.created_at.min(at).saturating_add(WINDOW))
            });
        self.upsert_connector_fence(
            scope.cut,
            scope.epoch,
            scope.target,
            &op.connector_id,
            scope.at,
            FenceUpdate {
                wecom_bot_id: &op.bot_id,
                provisional_expires_at: prov_exp,
                max_generation: op.generation,
                released_generation: prior_released,
                active_claim_op_id: active_claim,
            },
        )
        .await?;
        Ok(AckResult::ok_lease(op.clone(), true, None))
    }

    async fn exec_bridge_cancel(
        &mut self,
        scope: BridgeScope,
        op: &BridgeOp,
        fence: Option<&FenceRow>,
    ) -> Result<AckResult> {
        let BridgeScope { target, at, .. } = scope;
        // Inspect the actual entity currently occupying (target, connector_id).
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, true)
            .await?;
        if fence.is_some_and(|f| f.wecom_bot_id != op.bot_id)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
        {
            return Ok(AckResult::err(op.clone(), AckError::Mismatch));
        }
        if let Some(r) = conn_row {
            if r.generation > 0 {
                if op.generation < r.generation
                    || fence.is_some_and(|f| f.has_bridge_gen() && op.generation < f.max_generation)
                {
                    return Ok(AckResult::err(op.clone(), AckError::Stale));
                }
                if op.generation > r.generation {
                    return Ok(AckResult::err(op.clone(), AckError::Mismatch));
                }
            } else {
                // Cutover gen=0 row: first cleanup must use fixed wire generation 1.
                if fence.is_some_and(|f| f.has_bridge_gen() || f.released_generation > 0) {
                    return Ok(AckResult::err(op.clone(), AckError::Stale));
                }
                if op.generation != 1 {
                    return Ok(AckResult::err(op.clone(), AckError::Mismatch));
                }
            }
            if r.expires_at.is_none() {
                // Same-entity matching-generation cancel on a verified row is a
                // strict no-op: keep row, generations, and active_claim_op_id intact.
                return Ok(AckResult::ok_empty(op.clone()));
            }
            run!(
                self,
                "DELETE FROM control.wecom_registry
                 WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3
                   AND connector_id=$4 AND generation=$5 AND expires_at IS NOT NULL",
                &op.bot_id,
                target,
                &op.connector_id,
                r.generation
            );
            let prov_exp = fence
                .and_then(|f| f.provisional_expires_at)
                .or(r.expires_at)
                .or_else(|| {
                    (op.created_at > 0).then_some(op.created_at.min(at).saturating_add(WINDOW))
                });
            self.upsert_connector_fence(
                scope.cut,
                scope.epoch,
                scope.target,
                &op.connector_id,
                scope.at,
                FenceUpdate {
                    wecom_bot_id: &op.bot_id,
                    provisional_expires_at: prov_exp,
                    max_generation: op.generation,
                    released_generation: op.generation,
                    active_claim_op_id: None,
                },
            )
            .await?;
            return Ok(AckResult::ok_empty(op.clone()));
        }

        // Path N3: no registry row for this entity; fence out delayed claims
        // without touching any other entity that may now own `op.bot_id`.
        if fence.is_some_and(|f| f.has_bridge_gen() && op.generation < f.max_generation) {
            return Ok(AckResult::err(op.clone(), AckError::Stale));
        }
        let prov_exp = fence.and_then(|f| f.provisional_expires_at).or_else(|| {
            (fence.is_none() && op.created_at > 0)
                .then_some(op.created_at.min(at).saturating_add(WINDOW))
        });
        self.upsert_connector_fence(
            scope.cut,
            scope.epoch,
            scope.target,
            &op.connector_id,
            scope.at,
            FenceUpdate {
                wecom_bot_id: &op.bot_id,
                provisional_expires_at: prov_exp,
                max_generation: op.generation,
                released_generation: op.generation,
                active_claim_op_id: None,
            },
        )
        .await?;
        Ok(AckResult::ok_empty(op.clone()))
    }

    async fn exec_bridge_release(
        &mut self,
        scope: BridgeScope,
        op: &BridgeOp,
        fence: Option<&FenceRow>,
    ) -> Result<AckResult> {
        let BridgeScope { target, at, .. } = scope;
        // Inspect the actual entity currently occupying (target, connector_id).
        let conn_row = self
            .load_connector_registry_row(target, &op.connector_id, true)
            .await?;
        if fence.is_some_and(|f| f.wecom_bot_id != op.bot_id)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != op.bot_id)
        {
            return Ok(AckResult::err(op.clone(), AckError::Mismatch));
        }
        if let Some(r) = conn_row {
            if r.generation > 0 {
                if op.generation < r.generation
                    || fence.is_some_and(|f| f.has_bridge_gen() && op.generation < f.max_generation)
                {
                    return Ok(AckResult::err(op.clone(), AckError::Stale));
                }
                if op.generation > r.generation {
                    return Ok(AckResult::err(op.clone(), AckError::Mismatch));
                }
            } else {
                // Cutover gen=0 row: first cleanup must use fixed wire generation 1.
                if fence.is_some_and(|f| f.has_bridge_gen() || f.released_generation > 0) {
                    return Ok(AckResult::err(op.clone(), AckError::Stale));
                }
                if op.generation != 1 {
                    return Ok(AckResult::err(op.clone(), AckError::Mismatch));
                }
            }
            run!(
                self,
                "DELETE FROM control.wecom_registry
                 WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3
                   AND connector_id=$4 AND generation=$5",
                &op.bot_id,
                target,
                &op.connector_id,
                r.generation
            );
            let prov_exp = fence
                .and_then(|f| f.provisional_expires_at)
                .or(r.expires_at)
                .or_else(|| {
                    (fence.is_none() && op.created_at > 0)
                        .then_some(op.created_at.min(at).saturating_add(WINDOW))
                });
            self.upsert_connector_fence(
                scope.cut,
                scope.epoch,
                scope.target,
                &op.connector_id,
                scope.at,
                FenceUpdate {
                    wecom_bot_id: &op.bot_id,
                    provisional_expires_at: prov_exp,
                    max_generation: op.generation,
                    released_generation: op.generation,
                    active_claim_op_id: None,
                },
            )
            .await?;
            return Ok(AckResult::ok_empty(op.clone()));
        }

        // Path N3: no registry row for this entity; record released_generation
        // to block delayed claims (e.g., release(5) before claim(5)) without
        // disturbing another account/connector that may hold `op.bot_id`.
        if fence.is_some_and(|f| f.has_bridge_gen() && op.generation < f.max_generation) {
            return Ok(AckResult::err(op.clone(), AckError::Stale));
        }
        let prov_exp = fence.and_then(|f| f.provisional_expires_at).or_else(|| {
            (fence.is_none() && op.created_at > 0)
                .then_some(op.created_at.min(at).saturating_add(WINDOW))
        });
        self.upsert_connector_fence(
            scope.cut,
            scope.epoch,
            scope.target,
            &op.connector_id,
            scope.at,
            FenceUpdate {
                wecom_bot_id: &op.bot_id,
                provisional_expires_at: prov_exp,
                max_generation: op.generation,
                released_generation: op.generation,
                active_claim_op_id: None,
            },
        )
        .await?;
        Ok(AckResult::ok_empty(op.clone()))
    }

    /// Bounded GC for old `control.wecom_op_receipt` rows. Never prunes any
    /// receipt still referenced by a live `control.wecom_registry.claim_op_id`
    /// or `control.wecom_connector_fence.active_claim_op_id`, and never deletes
    /// `control.wecom_connector_fence` rows.
    pub async fn wecom_prune_receipts(&mut self, cutoff_ms: i64) -> Result<bool> {
        // Receipts are immutable. Only DELETE may lock them: SELECT FOR UPDATE
        // would require an UPDATE grant even when the queue is empty.
        Ok(run!(
            self,
            "DELETE FROM control.wecom_op_receipt r
             WHERE r.wid=$1
               AND r.ctid = ANY(ARRAY(
                   SELECT o.ctid FROM control.wecom_op_receipt o
                   WHERE o.wid=$1 AND o.recorded_at<=$2
                     AND NOT EXISTS (
                         SELECT FROM control.wecom_registry reg
                         WHERE reg.wid=o.wid AND reg.claim_op_id=o.op_id
                     )
                     AND NOT EXISTS (
                         SELECT FROM control.wecom_connector_fence f
                         WHERE f.wid=o.wid AND f.cut_id=o.cut_id AND f.cut_epoch=o.cut_epoch
                           AND f.target_wid=o.target_wid AND f.active_claim_op_id=o.op_id
                     )
                   ORDER BY o.recorded_at
                   LIMIT 200
               ))",
            cutoff_ms
        ) == 200)
    }
}
