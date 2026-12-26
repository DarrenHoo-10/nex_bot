use super::*;
use crate::{
    domains::devices::operation_key,
    postgres::{Attempt, Decision, Outcome},
};
use core_domain::domains::cli_environment::{Operation, accounts::terminal};

const EFFECT: &str = "device.cli_environment";

pub(super) const FLOW_VISIBLE: &str = "SELECT EXISTS(SELECT 1 FROM app.cli_environment_flows WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4 AND socket=$5 AND expires_at>$6 AND NOT closed)";
pub(super) const CANCEL_FLOW: &str = "UPDATE app.cli_environment_flows SET closed=true
                 WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4
                   AND ($5::uuid IS NULL OR socket=$5) AND NOT closed";
pub(super) const SUPERSEDE: &str = "UPDATE app.cli_environment_flows SET closed=true
                         WHERE wid=$1 AND device_id=$2 AND account_id=$3 AND flow_id<>$4
                           AND NOT closed AND NOT terminal";
pub(super) const DUE: &str = "SELECT op_id,device_id,socket,op,engine FROM app.cli_environment_ops WHERE wid=$1 AND state IN ('sending','unknown') AND due_at<=$2 ORDER BY due_at,op_id LIMIT 32";
// Materialize just the bounded key set. IN (SELECT ...) can instead hash
// the candidates and scan every operation in the workspace for the delete.
pub(super) const PRUNE: &str = "DELETE FROM app.cli_environment_ops
 WHERE wid=$1 AND op_id=ANY(ARRAY(
    SELECT op_id FROM app.cli_environment_ops
    WHERE wid=$1 AND state IN ('succeeded','failed') AND finished_at<$2
    ORDER BY finished_at,op_id LIMIT 200 FOR UPDATE SKIP LOCKED
 ))";

pub struct Receipt {
    pub source: Uuid,
    pub device: String,
    pub socket: Uuid,
    pub name: String,
    pub engine: Option<String>,
}
pub struct Flow<'a> {
    pub device: &'a str,
    pub socket: Uuid,
    pub actor: &'a str,
    pub id: &'a str,
}
impl<M: Send> PgTx<M> {
    pub async fn cli_visible_flow(&mut self, f: &Flow<'_>) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(FLOW_VISIBLE)
            .bind(w)
            .bind(f.device)
            .bind(f.id)
            .bind(f.actor)
            .bind(f.socket)
            .bind(now_ms())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn cli_unresolved(&mut self, now: i64) -> Result<Vec<Receipt>> {
        let w = self.context().wid();
        sqlx::query(DUE)
            .bind(w)
            .bind(now)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .into_iter()
            .map(|r| {
                Ok(Receipt {
                    source: r.try_get("op_id").map_err(db_error)?,
                    device: r.try_get("device_id").map_err(db_error)?,
                    socket: r.try_get("socket").map_err(db_error)?,
                    name: r.try_get("op").map_err(db_error)?,
                    engine: r.try_get("engine").map_err(db_error)?,
                })
            })
            .collect()
    }
}
impl PgWrite {
    pub async fn cli_reserve_flow(&mut self, f: &Flow<'_>, op: &str, args: &Value) -> Result<()> {
        let w = self.context().wid();
        let now = now_ms();
        let q = match op {
            "auth_start" => sqlx::query(
                "INSERT INTO app.cli_environment_flows
                 (wid,device_id,flow_id,actor,socket,expires_at,account_id,method)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING"
            )
            .bind(w).bind(f.device).bind(f.id).bind(f.actor).bind(f.socket)
            .bind(now+300_000).bind(args["accountId"].as_str()).bind(args["method"].as_str()),
            "auth_submit" => sqlx::query(
                "UPDATE app.cli_environment_flows SET submitted=true
                 WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4 AND socket=$5
                   AND expires_at>$6 AND phase='code_input' AND NOT submitted AND NOT closed AND NOT terminal"
            )
            .bind(w).bind(f.device).bind(f.id).bind(f.actor).bind(f.socket).bind(now),
            // Invalidate locally even when the original device dropped.
            "auth_cancel" => sqlx::query(
                CANCEL_FLOW
            )
            .bind(w).bind(f.device).bind(f.id).bind(f.actor)
            .bind((!f.socket.is_nil()).then_some(f.socket)),
            _ => return Err(CoreError::Invalid),
        };
        if q.execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
            != 1
        {
            return Err(cli(Code::Conflict, "登录流程已失效"));
        }
        if op == "auth_start" {
            // The caller holds the workflow lock. Supersede the previous
            // challenge only after the replacement ID was reserved.
            sqlx::query(SUPERSEDE)
                .bind(w)
                .bind(f.device)
                .bind(args["accountId"].as_str())
                .bind(f.id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn cli_update_flow(&mut self, dev: &str, socket: Uuid, flow: &Value) -> Result<bool> {
        let w = self.context().wid();
        let now = now_ms();
        let expires = if terminal(flow) {
            now + 60_000
        } else {
            flow["expiresAt"].as_i64().unwrap_or(now + 300_000)
        };
        let changed=sqlx::query("UPDATE app.cli_environment_flows SET expires_at=CASE WHEN $7 THEN $8 ELSE least(expires_at,$8) END, submitted=submitted OR $7, terminal=$7, updated_at=$9, phase=$11
 WHERE wid=$1 AND device_id=$2 AND socket=$3 AND flow_id=$4 AND account_id=$5 AND method=$6 AND NOT closed AND NOT terminal AND expires_at>$10 AND $8>$10 AND updated_at<=$9 AND (NOT submitted OR $7 OR $11='submitting')")
 .bind(w).bind(dev).bind(socket).bind(flow["flowId"].as_str()).bind(flow["accountId"].as_str()).bind(flow["method"].as_str())
 .bind(terminal(flow)).bind(expires).bind(flow["updatedAt"].as_i64()).bind(now).bind(flow["phase"].as_str()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(changed == 1)
    }
    pub async fn cli_journal(
        &mut self,
        source: Uuid,
        actor: &str,
        socket: Uuid,
        op: &Operation<'_>,
    ) -> Result<Attempt> {
        let w = self.context().wid();
        let at = now_ms();
        let n=sqlx::query("INSERT INTO app.cli_environment_ops(wid,op_id,device_id,socket,actor,op,engine,flow_id,state,created_at,due_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,'sending',$9,$10) ON CONFLICT DO NOTHING")
 .bind(w).bind(source).bind(op.device).bind(socket).bind(actor).bind(op.name).bind(op.args["engine"].as_str()).bind(op.args["flowId"].as_str())
 .bind(at).bind(at+op.deadline_ms+5000).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(cli(Code::Busy, ""));
        }
        let key = self
            .device_intent(EFFECT, &source.to_string(), op.device)
            .await?;
        self.device_claim(&key).await
    }
    // The attempt and the domain receipt must agree, even if the writer
    // lease rolled over while a long-running installation was finishing.
    async fn settle_effect(&mut self, dev: &str, source: Uuid, code: Option<Code>) -> Result<()> {
        let evidence = source.to_string();
        let key = operation_key(EFFECT, &evidence, dev)?;
        let row = sqlx::query_as::<_, (String, Option<Uuid>)>(
            "SELECT state,attempt_id FROM app.outbox WHERE wid=$1 AND effect_key=$2 FOR UPDATE",
        )
        .bind(self.context().wid())
        .bind(key.as_str())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Internal)?;
        match (row.0.as_str(), row.1) {
            ("sending", Some(attempt_id)) => {
                let attempt = Attempt {
                    key,
                    attempt_id,
                    kind: EFFECT.into(),
                    payload_ref: evidence.clone(),
                };
                self.finish(
                    &attempt,
                    match code {
                        Some(Code::Unknown) => Outcome::Unknown,
                        Some(_) => Outcome::Failed,
                        None => Outcome::Sent(&evidence),
                    },
                )
                .await?
            }
            ("unknown", Some(id)) if code != Some(Code::Unknown) => {
                // A negative device reply is still evidence of delivery.
                self.reconcile(
                    &key,
                    id,
                    "cli-receipt",
                    &evidence,
                    Decision::ConfirmedSent(&evidence),
                )
                .await?
            }
            ("unknown", _) => {}
            ("claimed" | "ready", _) => {
                // A crash before sending: there is deliberately no stored
                // payload from which an auth request could be reconstructed.
                sqlx::query("UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=$1 AND effect_key=$2")
                    .bind(self.context().wid()).bind(key.as_str()).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE app.cli_environment_ops SET state='failed',error_code='device_offline' WHERE wid=$1 AND op_id=$2")
                    .bind(self.context().wid()).bind(source).execute(self.connection()).await.map_err(db_error)?;
            }
            _ => return Err(CoreError::StaleFence),
        }
        Ok(())
    }
    pub async fn cli_settle(
        &mut self,
        device: &str,
        source: Uuid,
        code: Option<Code>,
    ) -> Result<bool> {
        let w = self.context().wid();
        let at = now_ms();
        let state = match code {
            None => "succeeded",
            Some(Code::Unknown) => "unknown",
            _ => "failed",
        };
        let changed = sqlx::query(
            "UPDATE app.cli_environment_ops SET state=$4,error_code=$5,finished_at=$6,due_at=$7
 WHERE wid=$1 AND device_id=$2 AND op_id=$3 AND state IN ('sending','unknown')",
        )
        .bind(w)
        .bind(device)
        .bind(source)
        .bind(state)
        .bind(code.map(|c| c.details().1))
        .bind(at)
        .bind(at + 30_000)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed == 1 {
            self.settle_effect(device, source, code).await?;
        }
        Ok(changed == 1)
    }
    pub async fn cli_prune(&mut self, now: i64) -> Result<bool> {
        let w = self.context().wid();
        let n = sqlx::query(PRUNE)
            .bind(w)
            .bind(now - 7 * 86_400_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        Ok(n == 200)
    }
}
