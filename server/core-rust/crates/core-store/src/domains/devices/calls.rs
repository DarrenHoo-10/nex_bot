use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey, EffectState},
    postgres::{Attempt, Decision, Outcome},
};
use core_wire::domains::devices::Outstanding;
use std::time::Duration;

const DEVICE_WRITE_CONFLICTS:&str = "SELECT d.read_only,t.tool_name,t.arguments_json::jsonb->>'operation'
 FROM app.device_calls c LEFT JOIN app.device_dispatch d USING(wid,id)
 LEFT JOIN app.tool_calls t ON d.id IS NULL AND t.wid=c.wid AND t.id=c.id AND t.target_kind='device' AND t.target_id=c.device_id
 WHERE c.wid=$1 AND c.device_id<>$2 AND c.status='unknown' AND NOT c.legacy_unknown
 AND coalesce(d.conversation_id,t.conversation_id)=$3 AND d.read_only IS NOT TRUE";

pub type CancelTarget = (String, String, String, EffectKey);
pub struct CancelPage {
    pub targets: Vec<CancelTarget>,
    pub next: Option<(String, String)>,
    pub error: Option<CoreError>,
}

pub fn operation_key(kind: &str, op: &str, device: &str) -> Result<EffectKey> {
    EffectKey::new(kind, op, device, 0)
}

impl<M: Send> PgTx<M> {
    /// Verifies that a GUI write has a fresh succeeded observation on the same
    /// workspace, conversation, device, live socket generation, and local
    /// policy version within `OBSERVATION_TTL_MS`.
    pub async fn verify_computer_observation(
        &mut self,
        conversation_id: &str,
        device_id: &str,
        connection: Uuid,
        local_policy_version: i64,
        need: &core_domain::domains::devices::computer::ObservationNeed,
    ) -> Result<()> {
        use core_domain::domains::devices::computer::{
            OBSERVATION_TTL_MS, ObservationNeed, observation_satisfies,
        };
        if matches!(need, ObservationNeed::None) {
            return Ok(());
        }
        let cutoff = now_ms() - OBSERVATION_TTL_MS;
        let records: Vec<(Option<String>, String, Option<String>)> = sqlx::query_as(
            "SELECT d.operation, t.arguments_json, t.result_json
             FROM app.device_dispatch d
             JOIN app.device_calls c ON (c.wid, c.id) = (d.wid, d.id)
             JOIN app.tool_calls t ON (t.wid, t.id) = (d.wid, d.id)
             WHERE d.wid = $1
               AND d.conversation_id = $2
               AND d.device_id = $3
               AND d.tool = 'device.computer'
               AND d.connection = $4
               AND c.local_policy_version = $5
               AND c.status = 'succeeded'
               AND c.received_at IS NOT NULL
               AND c.received_at >= $6
               AND t.status = 'succeeded'
               AND t.retention_stage = 0
             ORDER BY c.received_at DESC, d.id DESC
             LIMIT 32",
        )
        .bind(self.context().wid())
        .bind(conversation_id)
        .bind(device_id)
        .bind(connection)
        .bind(local_policy_version)
        .bind(cutoff)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        observation_satisfies(&records, need)
    }
}

impl PgWrite {
    pub async fn device_intent(&mut self, kind: &str, op: &str, device: &str) -> Result<EffectKey> {
        let key = operation_key(kind, op, device)?;
        if kind == "device.call" && self.recorded_device_effect(op).await?.is_some() {
            return Err(CoreError::Conflict);
        }
        self.enqueue(Effect {
            wid: self.context().wid(),
            kind: kind.into(),
            key,
            payload_ref: if matches!(kind, "device.call" | "device.cancel") {
                op.into()
            } else {
                hash(device)
            },
            due_ms: now_ms(),
        })
        .await
    }
    /// A new explicit operation supersedes only earlier unresolved attempts
    /// of the same kind and target. The old key is permanently non-sendable.
    pub async fn retire_device_effects(
        &mut self,
        kind: &str,
        target: &str,
        except: &EffectKey,
    ) -> Result<()> {
        if !matches!(
            kind,
            "device.wake"
                | "device.upgrade"
                | "device.rename"
                | "device.logout"
                | "device.node"
                | "device.collector"
        ) {
            return Err(CoreError::Invalid);
        }
        let wid = self.context().wid();
        let scope = hash(target);
        let evidence = hash(except.as_str());
        sqlx::query("SELECT control.reconcile_effect(effect_key,attempt_id,'device-superseded',$5,'cancelled',NULL)
          FROM (SELECT effect_key,attempt_id FROM app.outbox WHERE wid=$1 AND kind=$2 AND payload_ref=$3
          AND state='unknown' AND effect_key<>$4 AND kind IN ('device.wake','device.upgrade','device.logout','device.rename','device.node','device.collector')
          ORDER BY effect_key LIMIT 32 FOR UPDATE SKIP LOCKED) previous")
          .bind(wid).bind(kind).bind(scope).bind(except.as_str()).bind(evidence).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn release_device_claim(&mut self, attempt: &Attempt) -> Result<()> {
        let wid = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        sqlx::query("UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL
          WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND kind LIKE 'device.%' AND state='claimed'")
          .bind(wid).bind(attempt.key.as_str()).bind(attempt.attempt_id).bind(epoch)
          .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn device_claim(&mut self, key: &EffectKey) -> Result<Attempt> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        let (attempt_id,kind,payload_ref)=sqlx::query_as::<_,(Uuid,String,String)>("UPDATE app.outbox SET state='claimed',claim_epoch=$3,attempt_id=gen_random_uuid(),claim_until=clock_timestamp()+interval '15 seconds'
 WHERE wid=$1 AND effect_key=$2 AND state='ready' AND kind LIKE 'device.%' AND due_at<=clock_timestamp() RETURNING attempt_id,kind,payload_ref")
 .bind(w).bind(key.as_str()).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
        Ok(Attempt {
            key: key.clone(),
            attempt_id,
            kind,
            payload_ref,
        })
    }
    async fn save_proof(&mut self, link: &Link, op: &Operation, legacy: bool) -> Result<()> {
        let f = self.fence().clone();
        // A reconstructed journal entry cannot tell us what was originally
        // injected. Only a fresh dispatch can prove that there was no secret.
        let refs = (!legacy).then(|| {
            if op.secret.is_some() {
                json!([])
            } else {
                Value::Bool(false)
            }
        });
        sqlx::query("INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,operation,argument_hash,read_only,mask_refs)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
 .bind(f.wid()).bind(&op.id).bind(&link.device).bind(&link.credential).bind(link.socket).bind(f.cut_id()).bind(f.cut_epoch() as i64).bind(f.epoch() as i64)
 .bind(&op.task).bind(&op.conversation).bind(&op.tool).bind(op.operation()).bind(&op.digest).bind(op.read_only()).bind(refs).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn screen_conflict(
        &mut self,
        op: &Operation,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Option<Value>> {
        if op.tool != "device.phone" && (op.tool != "device.computer" || op.read_only()) {
            return Ok(None);
        }
        let w = self.context().wid();
        let row=sqlx::query_as::<_,(String,Option<String>,Option<String>)>("SELECT l.task_id,t.status,
 (SELECT c.status FROM app.device_dispatch p JOIN app.device_calls c USING(wid,id)
 WHERE p.wid=l.wid AND p.device_id=l.device_id AND p.task_id=l.task_id AND c.status IN ('unknown','running','delivered') LIMIT 1)
 FROM app.device_resource_leases l LEFT JOIN app.tasks t ON t.wid=l.wid AND t.id=l.task_id AND t.ended_at IS NULL
 WHERE l.wid=$1 AND l.device_id=$2 AND l.resource='screen' AND l.task_id<>$3 FOR UPDATE OF l")
 .bind(w).bind(&op.device).bind(&op.task).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((task, status, pending)) = row else {
            return Ok(None);
        };
        let reason = match (pending.as_deref(), status.as_deref()) {
            (Some("unknown"), _) => "。请重连原设备，或在设备页移除它。",
            (None, None | Some("paused" | "awaiting_approval")) => return Ok(None),
            (None, Some("needs_reconciliation")) => "。请重连原设备，或在设备页移除它。",
            _ => "",
        };
        let label = runtime.task_label(self, &task).await?;
        Ok(Some(
            json!({"error":format!("屏幕正被「{label}」使用{reason}"),"waitingFor":format!("resource:{}:screen",op.device)}),
        ))
    }
    pub async fn begin_device_call(
        &mut self,
        link: &Link,
        attempt: &Attempt,
        op: &Operation,
    ) -> Result<i64> {
        self.lock_workflow().await?;
        if op.device != link.device
            || attempt.kind != "device.call"
            || attempt.key != operation_key("device.call", &op.id, &op.device)?
        {
            return Err(CoreError::Forbidden);
        }
        self.guard_connection(link).await?;
        let w = self.context().wid();
        let (policy,scope)=sqlx::query_as::<_,(i64,Value)>("SELECT policy_version,scope_json::jsonb FROM app.device_local_grants WHERE wid=$1 AND device_id=$2 AND local_grant_id='shared' AND status='active'")
 .bind(w).bind(&link.device).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(bad("设备没有本地授权，请在设备上开启本机控制"))?;
        if op.policy != policy {
            return Err(bad("设备本地权限版本已变化，旧批准无效"));
        }
        if link.phone || op.tool == "device.phone" {
            if !link.phone || scope["phone"] != true {
                return Err(bad("手机未授权或登录已失效"));
            }
            if !matches!(op.tool.as_str(), "device.info" | "device.phone") {
                return Err(bad("手机不支持电脑操作"));
            }
            if op.tool == "device.phone" && !op.phone_allowed {
                return Err(bad("仅允许从本人登录的 NexBot 私聊操作手机"));
            }
            if !op.running {
                return Err(bad("手机任务已停止"));
            }
        }
        match op.tool.as_str() {
            "device.info" if scope["info"] != true => {
                return Err(bad("此设备 Node 版本尚不支持系统信息，请更新客户端"));
            }
            "device.list" | "device.read" if scope["read"] != true => {
                return Err(CoreError::Forbidden);
            }
            "device.computer" if scope["computer"] != true => {
                return Err(bad("设备未启用屏幕控制"));
            }
            "device.computer" if !op.running => return Err(bad("电脑任务已停止")),
            "device.exec" if scope["exec"] != true => return Err(CoreError::Forbidden),
            "device.exec" | "device.computer" | "device.phone" | "device.info" | "device.list"
            | "device.read" => {}
            _ => return Err(CoreError::Forbidden),
        }
        if op.secret.is_some()
            && !scope["identity"]["supported"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "secret-material"))
        {
            return Err(bad("请更新客户端后再使用密钥"));
        }
        // A fresh read cannot repeat an earlier write, and imported history
        // never fences new work. Split the check into a PK point lookup for
        // the exact call id plus partial-index scans so legacy_unknown rows
        // are never visited.
        let replay: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.device_calls
            WHERE wid=$1 AND id=$2 AND device_id=$3
              AND status IN ('delivered','running','unknown'))",
        )
        .bind(w)
        .bind(&op.id)
        .bind(&op.device)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if replay {
            return Err(bad(
                "设备执行结果未知，不会自动重试。请重连原设备，或在设备页移除它。",
            ));
        }
        let in_flight: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.device_calls
            WHERE wid=$1 AND device_id=$2 AND status IN ('delivered','running'))",
        )
        .bind(w)
        .bind(&op.device)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if in_flight {
            return Err(bad("设备仍在执行上一项调用，请稍后重试"));
        }
        if !op.read_only() {
            let unknown: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.device_calls
                WHERE wid=$1 AND device_id=$2 AND status='unknown' AND NOT legacy_unknown)",
            )
            .bind(w)
            .bind(&op.device)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if unknown {
                return Err(bad("有一次操作结果未知。请重连原设备，或在设备页移除它。"));
            }
        }
        if !op.read_only() {
            // The workspace workflow lock also serializes changes of target.
            // Imported history is excluded by NOT c.legacy_unknown. Native calls
            // lacking a dispatch row fall back to their original conversation and
            // read classification instead of fencing all users.
            let conflicts = sqlx::query_as::<_, (Option<bool>, Option<String>, Option<String>)>(
                DEVICE_WRITE_CONFLICTS,
            )
            .bind(w)
            .bind(&op.device)
            .bind(&op.conversation)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            if conflicts.into_iter().any(|(read, tool, operation)| {
                !read.unwrap_or_else(|| {
                    device_read(tool.as_deref().unwrap_or_default(), operation.as_deref())
                })
            }) {
                return Err(bad(
                    "原设备上的操作可能已经生效。请重连原设备，或在设备页移除它，再更换设备操作。",
                ));
            }
        }
        let at = now_ms();
        if op.tool == "device.phone" || op.tool == "device.computer" && !op.read_only() {
            let count=sqlx::query("INSERT INTO app.device_resource_leases AS l VALUES($1,$2,'screen',$3,$4)
 ON CONFLICT(wid,device_id,resource) DO UPDATE SET task_id=$3,acquired_at=$4 WHERE l.task_id=$3 OR
 (NOT EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND id=l.task_id AND ended_at IS NULL AND status NOT IN ('awaiting_approval','paused'))
 AND NOT EXISTS(SELECT FROM app.device_dispatch p JOIN app.device_calls c USING(wid,id) WHERE p.wid=$1 AND p.device_id=$2 AND p.task_id=l.task_id AND c.status IN ('delivered','running','unknown')))")
 .bind(w).bind(&op.device).bind(&op.task).bind(at).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if count != 1 {
                return Err(bad("屏幕正被其他任务使用"));
            }
        }
        let grant = id();
        sqlx::query("INSERT INTO app.device_grants SELECT wid,$3,workspace_id,owner_user_id,$4,id,'shared',$5,$6,'active',$7,$8,1 FROM app.devices WHERE wid=$1 AND id=$2")
 .bind(w).bind(&op.device).bind(&grant).bind(&op.bot).bind(policy).bind(scope.to_string()).bind(at).bind(at+120000).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,lease_issued_at,lease_expires_at,deadline_at,created_at,version,result_in_tool)
 SELECT wid,$3,workspace_id,owner_user_id,$4,'device',id,$5,'shared',1,$6,'delivered',1,1,$7,$8,$9,$10,1,false FROM app.devices WHERE wid=$1 AND id=$2")
 .bind(w).bind(&op.device).bind(&op.id).bind(&op.bot).bind(&grant).bind(policy).bind(at).bind(at+30000).bind(at+120000).bind(at-1).execute(self.connection()).await.map_err(db_error)?;
        self.save_proof(link, op, false).await?;
        if op.tool == "device.computer" {
            self.notify_on_commit("device.steps")
        }
        self.sending_for(attempt, Duration::from_secs(125)).await?;
        Ok(at)
    }
    pub async fn device_disconnect(&mut self, link: &Link) -> Result<bool> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let n = sqlx::query(
            "UPDATE app.devices SET connection=NULL WHERE wid=$1 AND id=$2 AND connection=$3",
        )
        .bind(w)
        .bind(&link.device)
        .bind(link.socket)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        Ok(n == 1)
    }
    async fn device_outcome(
        &mut self,
        kind: &str,
        device: &str,
        call: &str,
        receipt: Option<&str>,
    ) -> Result<()> {
        let w = self.context().wid();
        let key = operation_key(kind, call, device)?;
        let epoch = self.fence().epoch() as i64;
        // Most calls have no pending cancellation. Lock a live attempt once,
        // avoiding an unconditional UPDATE and another lookup for each key.
        let attempt = sqlx::query_as::<_, (Uuid, bool, i64)>(
            "SELECT attempt_id,state='sending',claim_epoch FROM app.outbox
             WHERE wid=$1 AND effect_key=$2 AND state IN ('sending','unknown') FOR UPDATE",
        )
        .bind(w)
        .bind(key.as_str())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((attempt_id, sending, owner)) = attempt else {
            return Ok(());
        };
        if sending && owner == epoch {
            let a = Attempt {
                key,
                attempt_id,
                kind: kind.into(),
                payload_ref: call.into(),
            };
            return self
                .finish(&a, receipt.map_or(Outcome::Unknown, Outcome::Sent))
                .await;
        }
        if sending {
            // Reconnect can beat devices.recover. Fence the old sender before
            // reconciling the exact attempt locked above.
            sqlx::query(
                "UPDATE app.outbox SET state='unknown',claim_until=NULL
                WHERE wid=$1 AND effect_key=$2 AND state='sending' AND attempt_id=$3",
            )
            .bind(w)
            .bind(key.as_str())
            .bind(attempt_id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if let Some(hash) = receipt {
            self.reconcile(
                &key,
                attempt_id,
                "dcp-receipt",
                hash,
                Decision::ConfirmedSent(hash),
            )
            .await?;
        }
        Ok(())
    }
    pub(super) async fn defer_device_interrupt(&mut self, device: &str) -> Result<()> {
        sqlx::query(
            "UPDATE app.device_calls SET recovery_after=$2 WHERE wid=app.current_wid()
                AND device_id=$1 AND status IN ('delivered','running')",
        )
        .bind(device)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("devices.recover");
        Ok(())
    }

    /// Isolate task recovery from the socket generation change. Leave the
    /// original attempt intact for devices.recover if D08 cannot settle it.
    pub async fn interrupt_previous_calls(
        &mut self,
        device: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        self.begin_item().await?;
        let interrupted = self
            .mark_interrupted(Some(device), None, true, runtime)
            .await;
        if self.end_item(interrupted).await?.is_err() {
            self.defer_device_interrupt(device).await?;
        }
        Ok(())
    }
    /// Check under the same workflow lock as attach/revoke/pair. No live
    /// device should be made to retry a hello awaiting a missing runtime.
    pub async fn require_device_settlement(
        &mut self,
        device: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        let Err(unavailable) = runtime.settlement_available() else {
            return Ok(());
        };
        self.lock_workflow().await?;
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.device_calls WHERE wid=$1 AND device_id=$2
             AND status IN ('queued','running','delivered','unknown'))
             OR EXISTS(SELECT FROM app.device_receipt_reviews WHERE wid=$1 AND device_id=$2 AND decision IS NULL)")
            .bind(self.context().wid()).bind(device)
            .fetch_one(self.connection()).await.map_err(db_error)?;
        if pending { Err(unavailable) } else { Ok(()) }
    }
    pub async fn mark_interrupted(
        &mut self,
        device: Option<&str>,
        call: Option<&str>,
        recover: bool,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let rows = sqlx::query_as::<_, (String, String)>(
            "UPDATE app.device_calls SET status='unknown',version=version+1
 WHERE wid=$1 AND ($2::text IS NULL OR device_id=$2) AND ($3::text IS NULL OR id=$3)
 AND status IN ('delivered','running') AND ($4 OR deadline_at<=$5) RETURNING id,device_id",
        )
        .bind(w)
        .bind(device)
        .bind(call)
        .bind(recover)
        .bind(now_ms() - 5000)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut ids = vec![];
        for (id, device) in rows {
            self.device_outcome("device.call", &device, &id, None)
                .await?;
            ids.push(id)
        }
        if !ids.is_empty() {
            self.notify_on_commit("device.steps");
            runtime.unknown(self, &ids).await?;
            self.register_device_reviews(device, call, 32).await?;
        }
        Ok(ids)
    }
    /// Backfill even for disconnected or already revoked devices. A zero cut
    /// identifies an imported call whose evidence came from the original tool.
    async fn register_device_reviews(
        &mut self,
        device: Option<&str>,
        call: Option<&str>,
        limit: i64,
    ) -> Result<u64> {
        let w = self.context().wid();
        let count=sqlx::query("INSERT INTO app.device_receipt_reviews(wid,call_id,device_id,argument_hash,source_cut,source_epoch,recorded_at)
         SELECT c.wid,c.id,c.device_id,coalesce(p.argument_hash,t.argument_hash),coalesce(p.cut_id,$5),coalesce(p.cut_epoch,0),$4
         FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
         LEFT JOIN app.tool_calls t ON p.id IS NULL AND t.wid=c.wid AND t.id=c.id AND t.target_kind='device' AND t.target_id=c.device_id
         WHERE c.wid=$1 AND c.status='unknown' AND c.received_at IS NULL AND ($2::text IS NULL OR c.device_id=$2)
         AND ($3::text IS NULL OR c.id=$3) AND (p.device_id=c.device_id OR t.id IS NOT NULL)
         AND NOT EXISTS(SELECT FROM app.device_receipt_reviews r WHERE r.wid=c.wid AND r.call_id=c.id)
         ORDER BY c.device_id,c.created_at,c.id LIMIT $6 ON CONFLICT DO NOTHING")
          .bind(w).bind(device).bind(call).bind(now_ms()).bind(Uuid::nil()).bind(limit)
          .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(count)
    }
    pub async fn device_reconcile(
        &mut self,
        link: &Link,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Vec<Outstanding>> {
        self.lock_workflow().await?;
        self.guard_connection(link).await?;
        let w = self.context().wid();
        // Round::observe waits for every requested id before admitting new
        // work. Do not require an old receipt in this handshake or synthesize
        // a proof in the current cut. Late results still use accept_device_result.
        let missing:Vec<String>=sqlx::query_scalar("SELECT c.id FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id) WHERE c.wid=$1 AND c.device_id=$2 AND c.status='unknown' AND NOT c.legacy_unknown AND p.id IS NULL")
 .bind(w).bind(&link.device).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in missing {
            // Without the original policy port there is no proof to send.
            // Keep the call unknown for review, never invent a dispatch or
            // make the next hello fail on the same historical call.
            self.begin_item().await?;
            let prepared = runtime.prepare(self, &id).await;
            let op = match self.end_item(prepared).await? {
                Err(CoreError::MissingService) => continue,
                result => result?,
            };
            if op.device != link.device || op.id != id {
                return Err(CoreError::Forbidden);
            }
            self.save_proof(link, &op, true).await?
        }
        self.register_device_reviews(Some(&link.device), None, 32)
            .await?;
        // Reconcile is a read of the original device journal, never a call.
        let rows=sqlx::query_as::<_,(String,String,String,Option<String>)>("SELECT c.id,p.argument_hash,coalesce(t.status,'unknown'),p.operation FROM app.device_calls c JOIN app.device_dispatch p USING(wid,id)
 LEFT JOIN app.tasks t ON t.wid=c.wid AND t.id=p.task_id WHERE c.wid=$1 AND c.device_id=$2 AND p.device_id=c.device_id AND c.status='unknown' AND NOT c.legacy_unknown ORDER BY c.created_at,c.id")
 .bind(w).bind(&link.device).fetch_all(self.connection()).await.map_err(db_error)?;
        // The task may already be in review or retired. A committed stop
        // still applies to this exact unresolved call. Look up the outbox
        // primary keys together, even if the original socket is gone.
        let keys = rows
            .iter()
            .map(|(id, ..)| {
                operation_key("device.cancel", id, &link.device).map(|key| key.as_str().to_owned())
            })
            .collect::<Result<Vec<_>>>()?;
        let cancelled = sqlx::query_scalar::<_, String>(
            "SELECT effect_key FROM app.outbox
             WHERE wid=$1 AND kind='device.cancel' AND effect_key=ANY($2)",
        )
        .bind(w)
        .bind(&keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
        Ok(rows
            .into_iter()
            .zip(keys)
            .map(
                |((id, argument_hash, task_status, operation), key)| Outstanding {
                    id,
                    argument_hash,
                    task_status: if task_status != "cancelled" && cancelled.contains(&key) {
                        "cancelling".into()
                    } else {
                        task_status
                    },
                    operation,
                },
            )
            .collect())
    }
    pub async fn accept_device_result(
        &mut self,
        link: &Link,
        proof: &ReceiptProof<'_>,
        result: &PreparedDeviceResult,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<ReceiptStatus> {
        result.verify(self, proof).await?;
        self.guard_connection(link).await?;
        let f = self.fence().clone();
        if link.device != proof.device {
            return Err(CoreError::Forbidden);
        }
        let row=sqlx::query("SELECT c.status,c.received_at,c.result_hash,c.wire_hash,p.argument_hash,p.cut_id,p.cut_epoch,p.owner_epoch,p.connection FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
 WHERE c.wid=$1 AND c.device_id=$2 AND c.id=$3 FOR UPDATE OF c")
 .bind(f.wid()).bind(proof.device).bind(proof.id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = row else {
            return if runtime.retired(self, proof).await? {
                Ok(ReceiptStatus::Duplicate)
            } else {
                Err(CoreError::Forbidden)
            };
        };
        let status: String = row.try_get("status").map_err(db_error)?;
        let origin: Option<Uuid> = row.try_get("cut_id").map_err(db_error)?;
        if matches!(status.as_str(), "queued" | "cancelled") {
            // A pre-import call can lack both a dispatch and a review. Verify
            // its original arguments before acknowledging any late evidence.
            let stored = sqlx::query_scalar::<_, String>(
                "SELECT argument_hash FROM app.device_receipt_reviews
                WHERE wid=$1 AND call_id=$2 AND device_id=$3",
            )
            .bind(f.wid())
            .bind(proof.id)
            .bind(proof.device)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let mut digest = row
                .try_get::<Option<String>, _>("argument_hash")
                .map_err(db_error)?;
            if stored.is_none() && digest.is_none() {
                digest = sqlx::query_scalar(
                    "SELECT argument_hash FROM app.tool_calls
                    WHERE wid=$1 AND id=$2 AND target_kind='device' AND target_id=$3",
                )
                .bind(f.wid())
                .bind(proof.id)
                .bind(proof.device)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
            }
            if stored.as_deref().is_some_and(|v| v != proof.digest)
                || digest.as_deref().is_some_and(|v| v != proof.digest)
            {
                return Err(CoreError::Forbidden);
            }
            if stored.is_none() {
                if digest.is_none() && !runtime.retired(self, proof).await? {
                    let op = runtime.prepare(self, proof.id).await?;
                    if op.id != proof.id || op.device != link.device || op.digest != proof.digest {
                        return Err(CoreError::Forbidden);
                    }
                }
                // The late-receipt FK requires a parent. Store provenance
                // only, without fabricating an owner decision. Only unknown
                // calls are listed for review.
                sqlx::query("INSERT INTO app.device_receipt_reviews(wid,call_id,device_id,argument_hash,source_cut,source_epoch,recorded_at)
                    VALUES ($1,$2,$3,$4,$5,$6,$7)")
                    .bind(f.wid()).bind(proof.id).bind(proof.device).bind(proof.digest)
                    .bind(origin.unwrap_or_default()).bind(row.try_get::<Option<i64>,_>("cut_epoch").map_err(db_error)?.unwrap_or_default())
                    .bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            }
            sqlx::query(
                "INSERT INTO app.device_late_receipts(wid,call_id,wire_hash,received_at)
                 VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            )
            .bind(f.wid())
            .bind(proof.id)
            .bind(proof.wire_hash)
            .bind(now_ms())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(ReceiptStatus::Duplicate);
        }
        if origin.is_some() {
            if row
                .try_get::<String, _>("argument_hash")
                .map_err(db_error)?
                != proof.digest
            {
                return Err(CoreError::Forbidden);
            }
        } else {
            // A retired proof can be verified after D08 has pruned a task.
            if runtime.retired(self, proof).await? {
                return Ok(ReceiptStatus::Duplicate);
            }
            let original = runtime.prepare(self, proof.id).await?;
            if original.device != link.device
                || original.id != proof.id
                || original.digest != proof.digest
            {
                return Err(CoreError::Forbidden);
            }
        }
        if row
            .try_get::<Option<i64>, _>("received_at")
            .map_err(db_error)?
            .is_some()
        {
            // ACK of a committed result is independent of credential rotation
            // and writer cut. Never rewrite wire_hash, task or outbox here.
            if let Some(old) = row
                .try_get::<Option<String>, _>("wire_hash")
                .map_err(db_error)?
            {
                return if old == proof.wire_hash {
                    Ok(ReceiptStatus::Duplicate)
                } else {
                    Err(CoreError::Conflict)
                };
            }
            let stored: String = row.try_get("result_hash").map_err(db_error)?;
            if stored != proof.wire_hash
                && stored != result.digest
                && result.legacy_digest.as_ref() != Some(&stored)
            {
                return Err(CoreError::Conflict);
            }
            return Ok(ReceiptStatus::Duplicate);
        }
        if !matches!(status.as_str(), "unknown" | "running" | "delivered") {
            return Err(CoreError::Forbidden);
        }
        if origin.is_some() {
            let generation: i64 = row.try_get("owner_epoch").map_err(db_error)?;
            let connection: Uuid = row.try_get("connection").map_err(db_error)?;
            // Only an interrupted operation may cross credentials, boots or
            // cuts. The current device, argument and wire hashes were checked.
            if status != "unknown"
                && (connection != link.socket
                    || generation != f.epoch() as i64
                    || origin != Some(f.cut_id())
                    || row.try_get::<i64, _>("cut_epoch").map_err(db_error)?
                        != f.cut_epoch() as i64)
            {
                return Err(CoreError::Forbidden);
            }
        }
        let pending = sqlx::query_scalar::<_, Option<String>>(
            "SELECT wire_hash FROM app.device_receipt_reviews
          WHERE wid=$1 AND call_id=$2 AND resolved_at IS NULL FOR UPDATE",
        )
        .bind(f.wid())
        .bind(proof.id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let has_review = pending.is_some();
        if pending
            .flatten()
            .is_some_and(|wire| wire != proof.wire_hash)
        {
            return Err(CoreError::Conflict);
        }
        let finalized = if let Some(media) = result.read_media() {
            let published_id = if !proof.failed {
                self.publish_device_read_media(link, proof, media).await?
            } else {
                None
            };
            finalize_device_read_json(media, published_id.as_deref())?
        } else {
            None
        };
        let (final_json, final_digest) = match finalized {
            Some((ref json, ref digest)) => (json.as_str(), digest.as_str()),
            None => (result.encoded.as_str(), result.digest.as_str()),
        };
        let masked = MaskedResult {
            json: final_json,
            digest: final_digest,
        };
        let Settled::InTool = runtime.settle(self, proof, masked).await?;
        if has_review {
            sqlx::query("UPDATE app.device_receipt_reviews SET decision='matched_receipt',resolved_at=$4,wire_hash=$3,evidence_hash=$3
          WHERE wid=$1 AND call_id=$2 AND resolved_at IS NULL")
          .bind(f.wid()).bind(proof.id).bind(proof.wire_hash).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        self.notify_on_commit("device.steps");
        // The tool owns the only body. Publish the proof in the same write.
        sqlx::query(
            "UPDATE app.device_calls SET status=$3,result_in_tool=true,
            result_hash=$4,wire_hash=$5,received_at=$6,version=version+1 WHERE wid=$1 AND id=$2",
        )
        .bind(f.wid())
        .bind(proof.id)
        .bind(if proof.failed { "failed" } else { "succeeded" })
        .bind(final_digest)
        .bind(proof.wire_hash)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.device_outcome("device.call", proof.device, proof.id, Some(proof.wire_hash))
            .await?;
        self.device_outcome(
            "device.cancel",
            proof.device,
            proof.id,
            Some(proof.wire_hash),
        )
        .await?;
        Ok(ReceiptStatus::Settled)
    }
    pub async fn upgrade_ack(&mut self, device: &str, id: &str) -> Result<()> {
        self.lock_workflow().await?;
        self.device_outcome("device.upgrade", device, id, Some("device-status"))
            .await
    }
    /// No transport claimed this cancellation. The interrupted operation
    /// still needs its own receipt and reconnect will read the task status.
    pub async fn drop_unsent_cancel(&mut self, key: &EffectKey) -> Result<()> {
        let w = self.context().wid();
        sqlx::query(
            "UPDATE app.outbox SET state='cancelled' WHERE wid=$1 AND effect_key=$2
            AND kind='device.cancel' AND state='ready'",
        )
        .bind(w)
        .bind(key.as_str())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    async fn stop_intent(&mut self, id: &str, device: &str) -> Result<Option<EffectKey>> {
        let key = operation_key("device.cancel", id, device)?;
        match self.effect_state(&key).await? {
            None => {
                self.device_intent("device.cancel", id, device).await?;
            }
            Some(EffectState::Sent) => return Ok(None),
            // An explicit stop may repeat. Never re-issue the call itself.
            Some(_) => {}
        }
        Ok(Some(key))
    }

    /// Resume by dispatch identity, under the same workflow lock as results.
    /// Do not lock the entire task up front: each status update acquires its
    /// own call row inside the item and may have to wait for another writer.
    pub async fn cancel_device_task(
        &mut self,
        task: &str,
        runtime: &dyn Runtime<PgWrite>,
        after: Option<(String, String)>,
    ) -> Result<CancelPage> {
        self.lock_workflow().await?;
        let (mut device_cursor, mut id_cursor) = after.unwrap_or_default();
        let rows = sqlx::query_as::<_, (String, String, String)>(
            "SELECT p.device_id,p.id,p.argument_hash
            FROM app.device_dispatch p JOIN app.device_calls c USING(wid,id)
            WHERE p.wid=$1 AND p.task_id=$2 AND p.device_id=c.device_id
              AND NOT c.legacy_unknown
              AND (p.device_id,p.id)>($3,$4) AND c.received_at IS NULL
              AND c.status IN ('delivered','running','unknown')
            ORDER BY p.device_id,p.id LIMIT 32",
        )
        .bind(self.context().wid())
        .bind(task)
        .bind(&device_cursor)
        .bind(&id_cursor)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut more = rows.len() == 32;
        let mut error = None;
        let mut targets = vec![];
        for (index, (device, id, digest)) in rows.into_iter().enumerate() {
            // Waiting for the workflow lock can already spend the page budget.
            // Always attempt one stop so the next transaction advances.
            if index > 0 && self.batch_full() {
                more = true;
                break;
            }
            self.begin_item().await?;
            let intent = self.stop_intent(&id, &device).await;
            let intent = self.end_item(intent).await?;
            device_cursor.clone_from(&device);
            id_cursor.clone_from(&id);
            let key = match intent {
                Ok(Some(key)) => key,
                Ok(None) => continue,
                Err(e) => {
                    // Finish healthy pages, but do not acknowledge an intent
                    // that could not be made durable.
                    error.get_or_insert(e);
                    continue;
                }
            };
            // Keep the stop even if the status callback has to wait for
            // recovery. The in-flight call retains its original deadline.
            if self.batch_full() {
                targets.push((device, id, digest, key));
                more = true;
                break;
            }
            self.begin_item().await?;
            let interrupted = self
                .mark_interrupted(Some(&device), Some(&id), true, runtime)
                .await;
            if self.end_item(interrupted).await?.is_err() {
                eprintln!("WARN: device status update deferred to recovery");
            }
            targets.push((device, id, digest, key));
        }
        Ok(CancelPage {
            targets,
            next: more.then_some((device_cursor, id_cursor)),
            error,
        })
    }
    /// Recheck after the intent commit. A receipt or owner removal may
    /// have closed this call before the caller found its live connection.
    pub async fn begin_device_cancel(
        &mut self,
        link: &Link,
        id: &str,
        digest: &str,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        self.guard_connection(link).await?;
        let w = self.context().wid();
        let active=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.device_calls c
            JOIN app.device_dispatch p USING(wid,id)
            WHERE c.wid=$1 AND c.id=$2 AND c.device_id=$3 AND p.device_id=c.device_id AND p.argument_hash=$4 AND p.connection=$5
             AND c.received_at IS NULL AND c.status IN ('unknown','running','delivered'))")
             .bind(w).bind(id).bind(&link.device).bind(digest).bind(link.socket).fetch_one(self.connection()).await.map_err(db_error)?;
        let key = operation_key("device.cancel", id, &link.device)?;
        if !active {
            self.drop_unsent_cancel(&key).await?;
            return Ok(false);
        }
        match self.effect_state(&key).await? {
            Some(EffectState::Ready) => {
                let attempt = self.device_claim(&key).await?;
                self.sending(&attempt).await?;
            }
            // The original attempt remains the only one settled by a receipt.
            // Offline stops can also have a retired, never-claimed queue row.
            Some(
                EffectState::Sending
                | EffectState::Unknown
                | EffectState::Cancelled
                | EffectState::Failed,
            ) => {}
            _ => return Ok(false),
        }
        Ok(true)
    }
    pub async fn interrupt_device_cancel(&mut self, device: &str, id: &str) -> Result<()> {
        self.lock_workflow().await?;
        self.device_outcome("device.cancel", device, id, None).await
    }
    pub async fn sweep_devices(
        &mut self,
        recover: bool,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let at = now_ms();
        let epoch = self.fence().epoch() as i64;
        let full = self
            .recover_delivery_page(crate::domains::sync_push::DeliveryQueue::Devices)
            .await?;
        // A crash between committing task cancellation and finding a live
        // socket must not leave an orphan ready item. Never re-send it.
        let retired=sqlx::query("UPDATE app.outbox SET state='cancelled' WHERE wid=$1 AND effect_key IN (
            SELECT effect_key FROM app.outbox WHERE wid=$1 AND kind='device.cancel' AND state='ready'
             AND due_at<clock_timestamp()-interval '2 minutes' ORDER BY due_at,effect_key LIMIT 32 FOR UPDATE SKIP LOCKED)")
             .bind(w).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        let calls = sqlx::query_scalar::<_, String>(
            "SELECT c.id FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
           WHERE c.wid=$1 AND c.status IN ('delivered','running') AND c.recovery_after<=$2
           AND ($3 OR c.recovery_after>0 OR c.deadline_at<=$2-5000 OR p.owner_epoch IS DISTINCT FROM $4)
           ORDER BY c.recovery_after,c.deadline_at,c.id LIMIT 32 FOR UPDATE OF c SKIP LOCKED",
        )
        .bind(w)
        .bind(at)
        .bind(recover)
        .bind(epoch)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let more = full || calls.len() == 32;
        for id in calls {
            if self.batch_full() {
                return Ok(true);
            }
            self.begin_item().await?;
            let result = self.mark_interrupted(None, Some(&id), true, runtime).await;
            if self.end_item(result).await?.is_err() {
                // The outer scan already owns this row; back off the failed
                // item only. Unvisited rows retain their previous due time.
                sqlx::query("UPDATE app.device_calls SET recovery_after=$3 WHERE wid=$1 AND id=$2")
                    .bind(w)
                    .bind(&id)
                    .bind(at + 15000)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                eprintln!("device recovery deferred one interrupted call (settlement failed)");
            }
        }
        if self.batch_full() {
            return Ok(true);
        }
        let inserted = self.register_device_reviews(None, None, 32).await?;
        let expired=sqlx::query("DELETE FROM app.device_pair_codes WHERE wid=$1 AND digest IN
            (SELECT digest FROM app.device_pair_codes WHERE wid=$1 AND expires_at<=$2 ORDER BY expires_at,digest LIMIT 128 FOR UPDATE SKIP LOCKED)")
            .bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        let leases=sqlx::query("DELETE FROM app.device_resource_leases WHERE wid=$1 AND (device_id,resource) IN (
          SELECT l.device_id,l.resource FROM app.device_resource_leases l WHERE l.wid=$1 AND NOT EXISTS(
            SELECT FROM app.tasks t WHERE t.wid=l.wid AND t.id=l.task_id AND t.ended_at IS NULL AND t.status NOT IN ('paused','awaiting_approval'))
          AND NOT EXISTS(SELECT FROM app.device_dispatch p JOIN app.device_calls c USING(wid,id)
            WHERE p.wid=l.wid AND p.device_id=l.device_id AND p.task_id=l.task_id AND c.status IN ('delivered','running','unknown'))
          ORDER BY l.device_id,l.resource LIMIT 128 FOR UPDATE SKIP LOCKED)")
          .bind(w).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(more || retired == 32 || inserted == 32 || expired == 128 || leases == 128)
    }
}
impl<M: Send> PgTx<M> {
    // Imported calls have no Rust outbox row regardless of terminal status.
    // Check native outbox state first, then fall back to device_calls by
    // workspace and call id, including when a caller changes the destination.
    async fn recorded_device_effect(&mut self, call: &str) -> Result<Option<EffectState>> {
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM app.device_calls WHERE wid=$1 AND id=$2",
        )
        .bind(self.context().wid())
        .bind(call)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(status.map(|s| match s.as_str() {
            "succeeded" | "failed" => EffectState::Sent,
            "cancelled" => EffectState::Cancelled,
            _ => EffectState::Unknown,
        }))
    }

    pub async fn device_effect(&mut self, device: &str, call: &str) -> Result<Option<EffectState>> {
        if let Some(state) = self
            .effect_state(&operation_key("device.call", call, device)?)
            .await?
        {
            return Ok(Some(state));
        }
        self.recorded_device_effect(call).await
    }
}

impl<M: Send> PgTx<M> {
    pub async fn pending_device_reviews(&mut self, owner: &Owner) -> Result<Vec<ReceiptReview>> {
        self.device_reviews_page(owner, None, None).await
    }
    pub async fn device_reviews_page(
        &mut self,
        owner: &Owner,
        device: Option<&str>,
        after: Option<(i64, &str)>,
    ) -> Result<Vec<ReceiptReview>> {
        let w = self.context().wid();
        let rows=sqlx::query("SELECT r.* FROM app.device_receipt_reviews r JOIN app.device_calls c ON c.wid=r.wid AND c.id=r.call_id AND c.device_id=r.device_id
            WHERE r.wid=$1 AND c.workspace_id=$2 AND c.owner_user_id=$3 AND c.status='unknown' AND r.decision IS NULL
            AND ($4::text IS NULL OR r.device_id=$4) AND ($5::bigint IS NULL OR (r.recorded_at,r.call_id)>($5,$6))
            ORDER BY r.recorded_at,r.call_id LIMIT 100")
            .bind(w).bind(&owner.workspace).bind(&owner.user).bind(device).bind(after.map(|a|a.0)).bind(after.map(|a|a.1)).fetch_all(self.connection()).await.map_err(db_error)?;
        rows.into_iter().map(receipt_review).collect()
    }
}
fn receipt_review(row: PgRow) -> Result<ReceiptReview> {
    Ok(ReceiptReview {
        device: row.try_get("device_id").map_err(db_error)?,
        call: row.try_get("call_id").map_err(db_error)?,
        argument_hash: row.try_get("argument_hash").map_err(db_error)?,
        wire_hash: row.try_get("wire_hash").map_err(db_error)?,
        source_cut: row.try_get("source_cut").map_err(db_error)?,
        source_epoch: row.try_get("source_epoch").map_err(db_error)?,
        recorded_at: row.try_get("recorded_at").map_err(db_error)?,
    })
}
impl PgWrite {
    pub async fn close_unsent_device_call(
        &mut self,
        owner: &Owner,
        device: &str,
        id: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let wid = self.context().wid();
        let review=sqlx::query("SELECT * FROM app.device_receipt_reviews WHERE wid=$1 AND call_id=$2 AND device_id=$3 AND decision IS NULL AND wire_hash IS NULL")
            .bind(wid).bind(id).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = review else { return Ok(()) };
        let review = receipt_review(row)?;
        self.resolve_device_review(
            owner,
            &review,
            Resolution::NotExecuted,
            "control frame not submitted",
            runtime,
        )
        .await
    }
    /// Called after owner-initiated revoke, under the same workflow lock.
    /// Unsolicited disconnects and device-initiated revocation never count as evidence.
    pub async fn close_removed_device(
        &mut self,
        owner: &Owner,
        device: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        core_domain::domains::sync_push::session(self.context())?;
        let w = self.context().wid();
        if !self
            .devices(owner, Some(device))
            .await?
            .iter()
            .any(|d| d.status == "revoked")
        {
            return Err(CoreError::Forbidden);
        }
        self.mark_interrupted(Some(device), None, true, runtime)
            .await?;
        let evidence = operation_key(
            "device.remove",
            &self.context().request_id().to_string(),
            device,
        )?;
        for kind in ["device.wake", "device.upgrade", "device.collector"] {
            self.retire_device_effects(kind, device, &evidence).await?;
        }
        loop {
            self.register_device_reviews(Some(device), None, 100)
                .await?;
            let batch = self.device_reviews_page(owner, Some(device), None).await?;
            if batch.is_empty() {
                break;
            }
            for review in batch {
                self.resolve_device_review(
                    owner,
                    &review,
                    Resolution::ClosedUnknown,
                    "owner removed device",
                    runtime,
                )
                .await?;
            }
        }
        sqlx::query("DELETE FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen'")
            .bind(w).bind(device).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// CAS the exact evidence presented to the owner. A later offline result
    /// invalidates a previously reviewed empty receipt. Closing never requeues.
    pub async fn resolve_device_review(
        &mut self,
        owner: &Owner,
        review: &ReceiptReview,
        resolution: Resolution,
        evidence: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if evidence.trim().is_empty() || evidence.len() > 4096 {
            return Err(CoreError::Invalid);
        }
        self.resolve_device_review_hash(owner, review, resolution, &hash(evidence), runtime)
            .await
    }
    pub async fn resolve_device_review_hash(
        &mut self,
        owner: &Owner,
        review: &ReceiptReview,
        resolution: Resolution,
        evidence: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let fence = self.fence().clone();
        let reviewer = match self.context().principal() {
            core_domain::access::Principal::Job(name) => hash(&format!("device-admin:{name}")),
            _ => hash(core_domain::domains::sync_push::session(self.context())?),
        };
        if evidence.len() != 64
            || !evidence.bytes().all(|b| b.is_ascii_hexdigit())
            || evidence == hash("")
        {
            return Err(CoreError::Invalid);
        }
        let label = match resolution {
            Resolution::NotExecuted => "confirmed_not_executed",
            Resolution::Stopped => "confirmed_stopped",
            Resolution::ClosedUnknown => "closed_unknown",
        };
        let n=sqlx::query("UPDATE app.device_receipt_reviews r SET decision=$10,reviewer_hash=$11,evidence_hash=$12,resolved_at=$13
            FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
            LEFT JOIN app.tool_calls t ON t.wid=c.wid AND t.id=c.id AND t.target_kind='device' AND t.target_id=c.device_id
            WHERE r.wid=$1 AND r.call_id=$2 AND r.device_id=$3 AND r.source_cut=$4 AND r.source_epoch=$5 AND r.argument_hash=$6
              AND r.wire_hash IS NOT DISTINCT FROM $7 AND r.resolved_at IS NULL AND c.wid=r.wid AND c.id=r.call_id
              AND c.device_id=r.device_id AND c.status='unknown' AND c.received_at IS NULL AND c.workspace_id=$8 AND c.owner_user_id=$9
              AND r.recorded_at=$14 AND ((p.device_id=c.device_id AND p.argument_hash=r.argument_hash AND p.cut_id=r.source_cut AND p.cut_epoch=r.source_epoch)
                 OR (r.source_epoch=0 AND t.argument_hash=r.argument_hash AND (p.id IS NULL OR p.argument_hash=r.argument_hash)))")
           .bind(fence.wid()).bind(&review.call).bind(&review.device).bind(review.source_cut).bind(review.source_epoch)
           .bind(&review.argument_hash).bind(&review.wire_hash).bind(&owner.workspace).bind(&owner.user)
           .bind(label).bind(reviewer).bind(evidence).bind(now_ms()).bind(review.recorded_at).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        runtime.reviewed(self, review, resolution).await?;
        for kind in ["device.call", "device.cancel"] {
            self.device_outcome(kind, &review.device, &review.call, None)
                .await?;
            let key = operation_key(kind, &review.call, &review.device)?;
            if let Some(attempt) = self.unknown_attempt(&key).await? {
                match (kind, resolution) {
                    ("device.call", Resolution::NotExecuted) => {
                        self.reconcile(
                            &key,
                            attempt,
                            "device-owner-review",
                            evidence,
                            Decision::ConfirmedNotExecuted { retry: false },
                        )
                        .await?
                    }
                    ("device.call", Resolution::Stopped) => {
                        self.reconcile(
                            &key,
                            attempt,
                            "device-owner-review",
                            evidence,
                            Decision::ConfirmedSent("confirmed-stopped"),
                        )
                        .await?
                    }
                    _ => {
                        sqlx::query("SELECT control.reconcile_effect($1,$2,'device-closed-unknown',$3,'cancelled',NULL)")
                            .bind(key.as_str()).bind(attempt).bind(evidence).execute(self.connection()).await.map_err(db_error)?;
                    }
                }
            } else {
                sqlx::query("UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=$1 AND effect_key=$2 AND state IN ('ready','claimed')")
                    .bind(fence.wid()).bind(key.as_str()).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        sqlx::query("UPDATE app.device_calls SET status='cancelled',version=version+1 WHERE wid=$1 AND id=$2 AND status='unknown'")
           .bind(fence.wid()).bind(&review.call).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.device_resource_leases l WHERE wid=$1 AND device_id=$2 AND resource='screen'
            AND (EXISTS(SELECT FROM app.device_dispatch p WHERE p.wid=l.wid AND p.id=$3 AND p.task_id=l.task_id)
              OR EXISTS(SELECT FROM app.tool_calls t WHERE t.wid=l.wid AND t.id=$3 AND t.task_id=l.task_id))
            AND NOT EXISTS(SELECT FROM app.device_calls c WHERE c.wid=l.wid AND c.device_id=l.device_id AND c.status IN ('delivered','running','unknown'))")
            .bind(fence.wid()).bind(&review.device).bind(&review.call).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("device.steps");
        Ok(())
    }
}

#[cfg(feature = "test-support")]
impl PgWrite {
    /// Execute both production plans under the same RLS and writer guards.
    /// The fixture must roll back this transaction.
    pub async fn explain_device_guards(&mut self, device: &str) -> Result<(String, String)> {
        self.lock_workflow().await?;
        let wid = self.context().wid();
        let explain = |sql: &str| format!("EXPLAIN (ANALYZE,COSTS OFF) {sql}");
        let grant = sqlx::query_scalar::<_, String>(&explain(DEVICE_STALE_GRANTS))
            .bind(wid)
            .bind(device)
            .bind(2_i64)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .join("\n");
        let calls = sqlx::query_scalar::<_, String>(&explain(DEVICE_WRITE_CONFLICTS))
            .bind(wid)
            .bind("another")
            .bind("c")
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .join("\n");
        Ok((grant, calls))
    }
}
