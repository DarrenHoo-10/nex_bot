use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey, EffectState},
    postgres::{Attempt, Decision, Outcome},
};
use core_wire::domains::devices::Outstanding;
use std::{collections::HashSet, time::Duration};

pub fn operation_key(kind: &str, op: &str, device: &str) -> Result<EffectKey> {
    EffectKey::new(kind, op, device, 0)
}
impl PgWrite {
    pub async fn device_intent(&mut self, kind: &str, op: &str, device: &str) -> Result<EffectKey> {
        let key = operation_key(kind, op, device)?;
        self.enqueue(Effect {
            wid: self.context().wid(),
            kind: kind.into(),
            key,
            payload_ref: op.into(),
            due_ms: now_ms(),
        })
        .await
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
    async fn save_proof(&mut self, link: &Link, op: &Operation) -> Result<()> {
        let f = self.fence().clone();
        sqlx::query("INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,operation,argument_hash,read_only)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
 .bind(f.wid()).bind(&op.id).bind(&link.device).bind(&link.credential).bind(link.socket).bind(f.cut_id()).bind(f.cut_epoch() as i64).bind(f.epoch() as i64)
 .bind(&op.task).bind(&op.conversation).bind(&op.tool).bind(op.operation()).bind(&op.digest).bind(op.read_only()).execute(self.connection()).await.map_err(db_error)?;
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
            (Some("unknown"), _) => "，需先在设备上核对它的执行结果",
            (None, None | Some("paused" | "awaiting_approval")) => return Ok(None),
            (None, Some("needs_reconciliation")) => "，需先核对它的执行结果",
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
        reconciled: &HashSet<String>,
    ) -> Result<i64> {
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
        let busy=sqlx::query_as::<_,(String,String)>("SELECT id,status FROM app.device_calls WHERE wid=$1 AND device_id=$2 AND status IN ('delivered','running','unknown') ORDER BY created_at")
 .bind(w).bind(&op.device).fetch_all(self.connection()).await.map_err(db_error)?;
        for (id, status) in busy {
            if id == op.id {
                return Err(bad("设备执行结果未知，禁止重放"));
            }
            if status != "unknown" {
                return Err(bad("设备仍在执行上一项调用，请稍后重试"));
            }
            if !op.read_only() || !reconciled.contains(&id) {
                return Err(bad(
                    "设备上有一次结果未知的调用，需在设备上核实后才能继续执行",
                ));
            }
        }
        if !op.read_only() {
            // Fence potentially conflicting writes even when the target was changed.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,403))")
                .bind(format!("{w}:{}", op.conversation))
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            let conflict:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.device_calls c LEFT JOIN app.device_dispatch d USING(wid,id) WHERE c.wid=$1 AND c.device_id<>$2 AND c.status='unknown' AND (d.id IS NULL OR (d.conversation_id=$3 AND NOT d.read_only)))")
 .bind(w).bind(&op.device).bind(&op.conversation).fetch_one(self.connection()).await.map_err(db_error)?;
            if conflict {
                return Err(bad(
                    "原设备上的操作可能已经生效。请先核实其结果，再在另一台设备上执行更改。",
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
        self.save_proof(link, op).await?;
        if op.tool == "device.computer" {
            self.notify_on_commit("device.steps")
        }
        self.sending_for(attempt, Duration::from_secs(125)).await?;
        Ok(at)
    }
    pub async fn device_disconnect(&mut self, link: &Link) -> Result<bool> {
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
        if let Some((attempt_id,epoch))=sqlx::query_as::<_,(Uuid,i64)>("SELECT attempt_id,claim_epoch FROM app.outbox WHERE wid=$1 AND effect_key=$2 AND state='sending' FOR UPDATE")
 .bind(w).bind(key.as_str()).fetch_optional(self.connection()).await.map_err(db_error)?&&epoch==self.fence().epoch() as i64{
 let a=Attempt{key,attempt_id,kind:kind.into(),payload_ref:call.into()};
 self.finish(&a,receipt.map_or(Outcome::Unknown,Outcome::Sent)).await?;
 }else if let Some(hash)=receipt&&let Some(attempt)=self.unknown_attempt(&key).await?{
 self.reconcile(&key,attempt,"dcp-receipt",hash,Decision::ConfirmedSent(hash)).await?
 }
        Ok(())
    }
    pub async fn mark_interrupted(
        &mut self,
        device: Option<&str>,
        call: Option<&str>,
        recover: bool,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Vec<String>> {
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
            runtime.unknown(self, &ids).await?
        }
        Ok(ids)
    }
    pub async fn device_reconcile(
        &mut self,
        link: &Link,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Vec<Outstanding>> {
        self.guard_connection(link).await?;
        let w = self.context().wid();
        let missing:Vec<String>=sqlx::query_scalar("SELECT c.id FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id) WHERE c.wid=$1 AND c.device_id=$2 AND c.status='unknown' AND p.id IS NULL")
 .bind(w).bind(&link.device).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in missing {
            let op = runtime.prepare(self, &id).await?;
            if op.device != link.device || op.id != id {
                return Err(CoreError::Forbidden);
            }
            self.save_proof(link, &op).await?
        }
        let f = self.fence().clone();
        let rows=sqlx::query_as::<_,(String,String,String,Option<String>)>("SELECT c.id,p.argument_hash,coalesce(t.status,'unknown'),p.operation FROM app.device_calls c JOIN app.device_dispatch p USING(wid,id)
 LEFT JOIN app.tasks t ON t.wid=c.wid AND t.id=p.task_id WHERE c.wid=$1 AND c.device_id=$2 AND c.status='unknown' AND p.credential_id=$3 AND p.cut_id=$4 AND p.cut_epoch=$5 ORDER BY c.created_at,c.id")
 .bind(w).bind(&link.device).bind(&link.credential).bind(f.cut_id()).bind(f.cut_epoch() as i64).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, argument_hash, task_status, operation)| Outstanding {
                id,
                argument_hash,
                task_status,
                operation,
            })
            .collect())
    }
    pub async fn accept_device_result(
        &mut self,
        link: &Link,
        proof: &ReceiptProof<'_>,
        result: Value,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        self.guard_connection(link).await?;
        let f = self.fence().clone();
        if link.device != proof.device {
            return Err(CoreError::Forbidden);
        }
        let row=sqlx::query("SELECT c.status,c.received_at,c.result_hash,c.wire_hash,p.argument_hash,p.credential_id,p.cut_id,p.cut_epoch,p.owner_epoch,p.connection FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
 WHERE c.wid=$1 AND c.device_id=$2 AND c.id=$3 FOR UPDATE OF c")
 .bind(f.wid()).bind(proof.device).bind(proof.id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = row else {
            return if runtime.retired(self, proof).await? {
                Ok(())
            } else {
                Err(CoreError::Forbidden)
            };
        };
        let origin: Option<Uuid> = row.try_get("cut_id").map_err(db_error)?;
        if let Some(cut) = origin {
            let generation: i64 = row.try_get("owner_epoch").map_err(db_error)?;
            let connection: Uuid = row.try_get("connection").map_err(db_error)?;
            let status: String = row.try_get("status").map_err(db_error)?;
            if cut != f.cut_id()
                || row.try_get::<i64, _>("cut_epoch").map_err(db_error)? != f.cut_epoch() as i64
                || generation > f.epoch() as i64
                || (connection != link.socket || generation != f.epoch() as i64)
                    && matches!(status.as_str(), "delivered" | "running")
                || row
                    .try_get::<String, _>("credential_id")
                    .map_err(db_error)?
                    != link.credential
                || row
                    .try_get::<String, _>("argument_hash")
                    .map_err(db_error)?
                    != proof.digest
            {
                return Err(CoreError::Forbidden);
            }
        } else {
            let original = runtime.prepare(self, proof.id).await?;
            if original.device != link.device || original.digest != proof.digest {
                return Err(CoreError::Forbidden);
            }
        }
        let old: Option<String> = row.try_get("wire_hash").map_err(db_error)?;
        if let Some(old) = old {
            return if old == proof.wire_hash {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        let masked = runtime.masked(self, proof.id, result).await?;
        let encoded = masked.to_string();
        let stored = hash(&encoded);
        if row
            .try_get::<Option<i64>, _>("received_at")
            .map_err(db_error)?
            .is_some()
        {
            let digest: String = row.try_get("result_hash").map_err(db_error)?;
            if digest != stored && digest != proof.wire_hash {
                return Err(CoreError::Conflict);
            }
            sqlx::query("UPDATE app.device_calls SET wire_hash=$3 WHERE wid=$1 AND id=$2")
                .bind(f.wid())
                .bind(proof.id)
                .bind(proof.wire_hash)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            return Ok(());
        }
        let shared = runtime.settle(self, proof, &masked).await?;
        self.notify_on_commit("device.steps");
        sqlx::query("UPDATE app.device_calls SET status=$3,result_json=$4,result_in_tool=$5,result_hash=$6,wire_hash=$7,received_at=$8,version=version+1 WHERE wid=$1 AND id=$2")
 .bind(f.wid()).bind(proof.id).bind(if proof.failed{"failed"}else{"succeeded"}).bind(if shared{"null"}else{&encoded}).bind(shared).bind(stored).bind(proof.wire_hash).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        self.device_outcome("device.call", proof.device, proof.id, Some(proof.wire_hash))
            .await?;
        self.device_outcome(
            "device.cancel",
            proof.device,
            proof.id,
            Some(proof.wire_hash),
        )
        .await
    }
    pub async fn upgrade_ack(&mut self, device: &str, id: &str) -> Result<()> {
        self.device_outcome("device.upgrade", device, id, Some("device-status"))
            .await
    }
    pub async fn cancel_device_task(
        &mut self,
        task: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Vec<(String, String, String, EffectKey)>> {
        let wid = self.context().wid();
        let mut out = vec![];
        let rows=sqlx::query_as::<_,(String,String,String)>("SELECT c.device_id,c.id,p.argument_hash FROM app.device_calls c JOIN app.device_dispatch p USING(wid,id)
 WHERE c.wid=$1 AND p.task_id=$2 AND c.received_at IS NULL AND c.status IN ('delivered','running','unknown') FOR UPDATE OF c")
 .bind(wid).bind(task).fetch_all(self.connection()).await.map_err(db_error)?;
        for (device, id, digest) in rows {
            self.mark_interrupted(Some(&device), Some(&id), true, runtime)
                .await?;
            let key = operation_key("device.cancel", &id, &device)?;
            if self.effect_state(&key).await?.is_none() {
                self.device_intent("device.cancel", &id, &device).await?;
                out.push((device, id, digest, key))
            }
        }
        Ok(out)
    }
    pub async fn sweep_devices(
        &mut self,
        recover: bool,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<()> {
        let w = self.context().wid();
        self.recover_effects().await?;
        self.mark_interrupted(None, None, recover, runtime).await?;
        sqlx::query("DELETE FROM app.device_pair_codes WHERE wid=$1 AND expires_at<=$2")
            .bind(w)
            .bind(now_ms())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM app.device_resource_leases l WHERE l.wid=$1 AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.wid=l.wid AND t.id=l.task_id AND t.ended_at IS NULL AND t.status NOT IN ('paused','awaiting_approval')) AND NOT EXISTS(SELECT FROM app.device_dispatch p JOIN app.device_calls c USING(wid,id) WHERE p.wid=l.wid AND p.device_id=l.device_id AND p.task_id=l.task_id AND c.status IN ('delivered','running','unknown'))")
 .bind(w).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn device_effect(&mut self, device: &str, call: &str) -> Result<Option<EffectState>> {
        self.effect_state(&operation_key("device.call", call, device)?)
            .await
    }
}
