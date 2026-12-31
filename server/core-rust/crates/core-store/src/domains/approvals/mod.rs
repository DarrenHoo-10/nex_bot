pub mod frozen;
use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{approvals::*, vault::VaultKey},
};
use serde_json::{Value, json};
use uuid::Uuid;
mod candidates;
pub mod legacy;
mod review;
mod state;
pub use review::*;

impl<M: Send> PgTx<M> {
    /// Read-only previews are not authority. The dispatch path uses approval_rule under row lock.
    pub async fn approval_rule_preview(&mut self, call: &Call) -> Result<Option<String>> {
        self.match_rule(call, false).await
    }
    async fn match_rule(&mut self, call: &Call, lock: bool) -> Result<Option<String>> {
        if !call.live
            || (call.device
                && !call.tool.starts_with("cli.")
                && (call.local_active.is_none() || call.local_active != call.local_snapshot))
            || call.remember_disabled
            || rememberable(&call.tool, call.mismatch).is_err()
            || call.args["action"] != call.tool
        {
            return Ok(None);
        }
        let s = scope(&call.args)?;
        let query =
            "SELECT id FROM app.agent_approval_rules WHERE wid=$1 AND bot_id=$2 AND action=$3
            AND target_id=$4 AND operation=$5 AND policy_version=$6 AND resource_version=$7";
        let query = if lock {
            format!("{query} FOR SHARE")
        } else {
            query.to_string()
        };
        sqlx::query_scalar(&query)
            .bind(self.context().wid())
            .bind(&call.bot)
            .bind(s.action)
            .bind(s.target)
            .bind(s.operation)
            .bind(call.policy)
            .bind(call.resource)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn approval_rules(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(r)-'wid' FROM app.agent_approval_rules r JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
            WHERE r.wid=$1 AND b.owner_user_id='local-owner' AND b.status='active' ORDER BY r.created_at,r.id")
            .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn approval_mode(&mut self, bot: &str) -> Result<Option<(String, i64)>> {
        sqlx::query_as(
            "SELECT mode,version FROM app.agent_approval_settings WHERE wid=$1 AND bot_id=$2",
        )
        .bind(self.context().wid())
        .bind(bot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn pending_approvals(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(a)-'wid'-'legacy_seq' FROM app.approvals a WHERE a.wid=$1 AND a.status='pending'
            AND NOT EXISTS(SELECT FROM app.legacy_approval_proof l WHERE (l.wid,l.approval_id)=(a.wid,a.id) AND l.disposition<>'resume')
            AND a.expires_at>extract(epoch FROM clock_timestamp())*1000 AND NOT EXISTS
            (SELECT FROM app.approval_reviews r WHERE r.wid=a.wid AND r.source='NexBot' AND r.request_id=a.id
              AND r.deadline>extract(epoch FROM clock_timestamp())*1000)
            ORDER BY a.created_at,a.legacy_seq").bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn approval_rule(&mut self, call: &Call) -> Result<Option<String>> {
        self.match_rule(call, true).await
    }
    async fn approval_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn set_approval_mode(&mut self, bot: &str, mode: &str, version: i64) -> Result<()> {
        if !matches!(mode, "standard" | "full") {
            return Err(invalid("权限模式无效"));
        }
        let n=if version==0{
            sqlx::query("INSERT INTO app.agent_approval_settings VALUES($1,$2,$3,1) ON CONFLICT DO NOTHING")
                .bind(self.context().wid()).bind(bot).bind(mode).execute(self.connection()).await
        }else{
            sqlx::query("UPDATE app.agent_approval_settings SET mode=$3,version=version+1 WHERE wid=$1 AND bot_id=$2 AND version=$4")
                .bind(self.context().wid()).bind(bot).bind(mode).bind(version).execute(self.connection()).await
        }.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(invalid("权限模式已变化，请刷新"));
        }
        Ok(())
    }
    pub async fn revoke_rule(
        &mut self,
        port: &dyn Runtime<PgWrite>,
        id: &str,
        bot: &str,
    ) -> Result<()> {
        let wid = self.context().wid();
        let status:Option<String>=sqlx::query_scalar("SELECT status FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' FOR SHARE")
            .bind(wid).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        if status.as_deref() == Some("deleted") {
            return Err(problem(404, "助手不存在"));
        }
        if status.as_deref() != Some("active") {
            return Err(invalid("助手不存在"));
        }
        if sqlx::query("DELETE FROM app.agent_approval_rules WHERE wid=$1 AND id=$2 AND bot_id=$3")
            .bind(wid)
            .bind(id)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
            != 1
        {
            return Err(invalid("授权已不存在，请刷新"));
        }
        port.audit(self, "approval.rule.revoke", bot, json!({"ruleId":id}))
            .await
    }
    pub async fn propose_approval(
        &mut self,
        call: &str,
        hash: &str,
        policy: i64,
    ) -> Result<String> {
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        let id = Uuid::new_v4().to_string();
        // A call id is never reusable, even after consumption, cancellation or an unknown result.
        let receipt = self
            .accept_delivery(
                "approval",
                call,
                crate::events::RequestHash::of(format!("{policy}:{hash}").as_bytes()),
                &id,
            )
            .await?;
        if let Some(old) = receipt {
            return Ok(old);
        }
        let old:Option<(String,String,i64)>=sqlx::query_as("SELECT id,argument_hash,bot_policy_version FROM app.approvals WHERE wid=$1 AND tool_call_id=$2 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1")
            .bind(wid).bind(call).fetch_optional(self.connection()).await.map_err(db_error)?;
        if old.is_some() {
            return Err(CoreError::Conflict);
        }
        sqlx::query("INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
            VALUES($1,$2,$3,'personal','local-owner',$4,$5,'pending',$6,$7)")
            .bind(wid).bind(&id).bind(call).bind(hash).bind(policy).bind(now).bind(now+86400000).execute(self.connection()).await.map_err(db_error)?;
        self.track_group_approval(call, now).await?;
        self.notify_on_commit("approvals.expire");
        self.notify_on_commit("feishu.approvals");
        self.queue_wecom_approval(&id, call).await?;
        Ok(id)
    }
    pub async fn decide_approval(
        &mut self,
        port: &dyn Runtime<PgWrite>,
        d: &Decision<'_>,
    ) -> Result<()> {
        d.validate()?;
        let wid = self.context().wid();
        let (call, policy, expires, observed, imported): (String, i64, i64, i64, bool) =
            sqlx::query_as(
                "SELECT tool_call_id,bot_policy_version,expires_at,version,EXISTS(
                SELECT FROM app.legacy_approval_proof l WHERE l.wid=$1 AND l.approval_id=$2)
                FROM app.approvals
            WHERE wid=$1 AND id=$2 AND status='pending' AND argument_hash=$3",
            )
            .bind(wid)
            .bind(d.id)
            .bind(d.hash)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or_else(|| invalid("审批已失效"))?;
        if imported {
            if !matches!(d.via, Via::Owner) || d.remember || owner(self.context())? != d.session {
                return Err(CoreError::Forbidden);
            }
            legacy::snapshot(self, &call).await?;
        }
        let facts = port.lock_call(self, &call, d.remember).await?;
        let now = self.approval_now().await?;
        facts.check(d, policy, expires <= now)?;
        // Claim the exact version we validated, before creating a rule or
        // invoking callbacks. Cancellation and expiry compete on the same row.
        let decision = if d.allow { "approved" } else { "rejected" };
        let won = sqlx::query("UPDATE app.approvals SET status=$3,decided_by_session_id=$4,decided_at=$5,version=version+1
            WHERE wid=$1 AND id=$2 AND status='pending' AND version=$6 AND argument_hash=$7 AND expires_at>$5")
            .bind(wid).bind(d.id).bind(decision).bind(d.session).bind(now).bind(observed).bind(d.hash)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if won != 1 {
            return Err(invalid("审批已失效"));
        }
        if d.remember {
            let s = scope(&facts.args)?;
            sqlx::query("INSERT INTO app.agent_approval_rules VALUES($1,gen_random_uuid()::text,$2,$3,$4,$5,$6,$7,$8)
                ON CONFLICT(wid,bot_id,action,target_id,operation) DO UPDATE SET policy_version=excluded.policy_version,
                resource_version=excluded.resource_version,created_at=excluded.created_at")
                .bind(wid).bind(&facts.bot).bind(s.action).bind(s.target).bind(s.operation).bind(policy).bind(facts.resource).bind(now)
                .execute(self.connection()).await.map_err(db_error)?;
        }
        port.apply(self, &call, d).await?;
        let mut details = json!({"allow":d.allow,"remember":d.remember,"argumentHash":d.hash});
        if d.discuss {
            details["action"] = json!("discuss");
            details["sessionId"] = json!(d.session)
        }
        if let Via::Automatic { version, .. } = d.via {
            details["actor"] = json!("auto-approval");
            details["rulesVersion"] = json!(version)
        }
        port.audit(self, "approval.decide", d.id, details).await?;
        self.queue_withdraw("request", d.id, now).await?;
        self.notify_push_activity();
        self.notify_on_commit("approvals.decided");
        Ok(())
    }
    pub async fn cancel_approval(&mut self, call: &str) -> Result<bool> {
        let cancelled: Option<String> = sqlx::query_scalar("UPDATE app.approvals SET status='cancelled',version=version+1 WHERE wid=$1 AND tool_call_id=$2 AND status IN ('pending','approved') RETURNING id")
            .bind(self.context().wid()).bind(call).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(id) = cancelled {
            self.queue_withdraw("request", &id, core_domain::domains::sync_push::now_ms())
                .await?;
            self.notify_push_activity();
            return Ok(true);
        }
        Ok(false)
    }
    /// D08 locks the call and re-evaluates policy, grants and secrets.
    /// Commit the transition with its local operation or durable outbox entry. Never reopen consumed.
    pub async fn consume_approval(
        &mut self,
        call: &str,
        facts: &Call,
        external: Option<Effect>,
    ) -> Result<()> {
        if facts.device && external.is_none() {
            return Err(CoreError::Forbidden);
        }
        if !facts.live
            || (facts.device
                && !facts.tool.starts_with("cli.")
                && (facts.local_active.is_none() || facts.local_active != facts.local_snapshot))
        {
            return Err(invalid("工具或设备权限已变化，请重新发起操作"));
        }
        let n=sqlx::query("UPDATE app.approvals SET status='consumed',effect_key=$5,consumed_at=floor(extract(epoch FROM clock_timestamp())*1000),version=version+1
            WHERE wid=$1 AND tool_call_id=$2 AND status='approved' AND argument_hash=$3 AND bot_policy_version=$4
            AND expires_at>extract(epoch FROM clock_timestamp())*1000")
            .bind(self.context().wid()).bind(call).bind(&facts.argument_hash).bind(facts.policy).bind(external.as_ref().map(|e|e.key.as_str()))
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(invalid("危险操作尚未获批准"));
        }
        if let Some(effect) = external {
            self.enqueue(effect).await?;
        }
        Ok(())
    }
    pub async fn expire_approvals(&mut self, port: &dyn Runtime<PgWrite>) -> Result<u64> {
        let now = self.approval_now().await?;
        let wid = self.context().wid();
        if self.retire_unprovable_cards(port).await? {
            return Ok(1);
        }
        let expired: Vec<(String, String)> = sqlx::query_as("UPDATE app.approvals SET status='expired',version=version+1
          WHERE wid=$1 AND id IN (SELECT id FROM app.approvals a WHERE wid=$1 AND expires_at<=$2 AND status IN ('pending','approved')
          AND NOT EXISTS(SELECT FROM app.legacy_approval_proof l WHERE (l.wid,l.approval_id)=(a.wid,a.id) AND l.disposition<>'resume')
          ORDER BY expires_at,legacy_seq LIMIT 50 FOR UPDATE SKIP LOCKED) RETURNING id, tool_call_id")
            .bind(wid).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        for (id, call) in expired {
            self.queue_withdraw("request", &id, now).await?;
            port.expired(self, &call).await?
        }
        let next:Option<i64>=sqlx::query_scalar("SELECT min(expires_at) FROM app.approvals a WHERE wid=$1 AND status IN ('pending','approved')
          AND NOT EXISTS(SELECT FROM app.legacy_approval_proof l WHERE (l.wid,l.approval_id)=(a.wid,a.id) AND l.disposition<>'resume')")
            .bind(wid).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(next.map_or(60000, |t| t.saturating_sub(now).clamp(1, 60000) as u64))
    }
}
impl<M: Send> PgTx<M> {
    /// Called only on interruption after dispatch. D08 wraps this as runner/v1 Interrupted.
    pub async fn interrupted_device(&mut self, call: &str, key: &EffectKey) -> Result<Value> {
        let sealed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.approvals WHERE wid=$1 AND tool_call_id=$2 AND status='consumed' AND effect_key=$3)")
            .bind(self.context().wid()).bind(call).bind(key.as_str()).fetch_one(self.connection()).await.map_err(db_error)?;
        if !sealed
            || !matches!(
                self.effect_state(key).await?,
                Some(crate::events::EffectState::Unknown)
            )
        {
            return Err(CoreError::Conflict);
        }
        Ok(
            json!({"callId":call,"outcome":"interrupted","result":{"error":"设备操作已中断，结果未确认，请勿重复执行。"},"media":[]}),
        )
    }
}
#[cfg(all(test, feature = "test-support"))]
mod tests;
