use super::*;
use crate::postgres::Attempt;
use core_domain::domains::cli_environment::{Operation, accounts::terminal};

pub(super) const EFFECT: &str = "device.cli_environment";

pub(super) const FLOW_VISIBLE: &str = "SELECT EXISTS(SELECT 1 FROM app.cli_environment_flows WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4 AND socket=$5 AND expires_at>$6 AND NOT closed)";
pub(super) const CANCEL_FLOW: &str = "UPDATE app.cli_environment_flows SET closed=true
                 WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4
                   AND NOT closed RETURNING socket, NOT terminal AND expires_at>$5";
pub(super) const DISCONNECT: &str = "UPDATE app.cli_environment_flows SET closed=true,terminal=true,phase='failed',updated_at=$4
            WHERE wid=$1 AND device_id=$2 AND socket=$3 AND NOT closed AND NOT terminal AND expires_at>$4
            AND flow_id=ANY(ARRAY(SELECT flow_id FROM app.cli_environment_flows
              WHERE wid=$1 AND device_id=$2 AND socket=$3 AND NOT closed AND NOT terminal AND expires_at>$4
              ORDER BY flow_id LIMIT 64 FOR UPDATE))
            RETURNING jsonb_strip_nulls(jsonb_build_object('deviceId',device_id,'flowId',flow_id,'accountId',account_id,'engine',engine,
                'method',method,'phase','failed','errorCode','failed','error','电脑已断开连接，请重新登录','updatedAt',$4))";
pub(super) const SUPERSEDE: &str = "UPDATE app.cli_environment_flows SET closed=true
                         WHERE wid=$1 AND device_id=$2 AND account_id=$3 AND flow_id<>$4
                           AND NOT closed AND NOT terminal";
pub(super) const DUE: &str = "SELECT op_id,device_id,socket,op,engine,actor FROM app.cli_environment_ops WHERE wid=$1 AND state IN ('sending','unknown') AND due_at<=$2 ORDER BY due_at,op_id LIMIT 32";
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
    pub actor: String,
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
    pub async fn cli_check_account_available(&mut self, dev: &str, id: &str) -> Result<()> {
        let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_environment_ops
            WHERE wid=$1 AND device_id=$2 AND account_id=$3 AND op IN ('account_remove','account_upsert')
              AND state IN ('sending','unknown'))")
            .bind(self.context().wid()).bind(dev).bind(id)
            .fetch_one(self.connection()).await.map_err(db_error)?;
        if busy {
            return Err(cli(Code::Busy, ""));
        }
        Ok(())
    }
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
                    actor: r.try_get("actor").map_err(db_error)?,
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
    /// Observe before reading references. This revision lives independently
    /// of the replaceable device cache, including across an empty snapshot.
    pub async fn cli_account_revision(&mut self, dev: &str, id: &str) -> Result<i64> {
        let revision: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM app.capacity_revisions
            WHERE wid=app.current_wid() AND budget=$1",
        )
        .bind(format!("cli-account:{dev}:{id}"))
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(revision.unwrap_or(0))
    }

    pub async fn cli_validate_account_revision(
        &mut self,
        dev: &str,
        id: &str,
        observed: i64,
    ) -> Result<()> {
        let n = sqlx::query(
            "INSERT INTO app.capacity_revisions AS r(wid,budget,revision)
            VALUES(app.current_wid(),$1,1) ON CONFLICT(wid,budget) DO UPDATE
            SET revision=r.revision+1 WHERE r.revision=$2",
        )
        .bind(format!("cli-account:{dev}:{id}"))
        .bind(observed)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n != 1 {
            return Err(cli(Code::Conflict, "账号绑定已变化，请刷新后重试"));
        }
        Ok(())
    }

    pub async fn cli_reserve_flow(&mut self, f: &Flow<'_>, op: &str, args: &Value) -> Result<()> {
        let w = self.context().wid();
        let now = now_ms();
        let q = match op {
            "auth_start" => {
                let account = args["accountId"].as_str().ok_or(CoreError::Invalid)?;
                self.cli_check_account_available(f.device, account).await?;
                // Restore the old challenge even if the caller catches a
                // reused id or a concurrent winner and commits other work.
                self.begin_item().await?;
                let result = async {
                    sqlx::query(SUPERSEDE).bind(w).bind(f.device).bind(account).bind(f.id)
                        .execute(self.connection()).await.map_err(db_error)?;
                    let n = sqlx::query("INSERT INTO app.cli_environment_flows
                        (wid,device_id,flow_id,actor,socket,expires_at,account_id,method,engine)
                        VALUES($1,$2,$3,$4,$5,$6,$7,$8,(SELECT engine FROM app.cli_agent_accounts
                            WHERE wid=$1 AND device_id=$2 AND account_id=$7)) ON CONFLICT DO NOTHING")
                        .bind(w).bind(f.device).bind(f.id).bind(f.actor).bind(f.socket)
                        .bind(now+300_000).bind(account).bind(args["method"].as_str())
                        .execute(self.connection()).await.map_err(db_error)?.rows_affected();
                    if n != 1 {
                        return Err(cli(Code::Conflict, "登录流程已失效"));
                    }
                    Ok(())
                }.await;
                return self.end_item(result).await?;
            }
            "auth_submit" => sqlx::query(
                "UPDATE app.cli_environment_flows SET submitted=true
                 WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND actor=$4 AND socket=$5
                   AND expires_at>$6 AND phase='code_input' AND NOT submitted AND NOT closed AND NOT terminal"
            )
            .bind(w).bind(f.device).bind(f.id).bind(f.actor).bind(f.socket).bind(now),
            "auth_cancel"=>{self.cli_cancel_flow(f.device,f.id,f.actor).await?;return Ok(())}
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
        Ok(())
    }
    /// The original socket is only an address for retiring the RAM challenge.
    /// Authorization follows the initiating login, including after reconnect.
    pub async fn cli_cancel_flow(
        &mut self,
        dev: &str,
        id: &str,
        actor: &str,
    ) -> Result<Option<(Uuid, bool)>> {
        sqlx::query_as(CANCEL_FLOW)
            .bind(self.context().wid())
            .bind(dev)
            .bind(id)
            .bind(actor)
            .bind(now_ms())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn cli_disconnect_flows(&mut self, dev: &str, socket: Uuid) -> Result<Vec<Value>> {
        let now = now_ms();
        sqlx::query_scalar(DISCONNECT)
            .bind(self.context().wid())
            .bind(dev)
            .bind(socket)
            .bind(now)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    /// The challenge deadline is fixed at auth_start on Core. Later packets
    /// can neither extend the deadline nor shorten it via device clock skew.
    pub async fn cli_update_flow(
        &mut self,
        dev: &str,
        socket: Uuid,
        flow: &mut Value,
    ) -> Result<bool> {
        let now = now_ms();
        let expires:Option<i64>=sqlx::query_scalar("UPDATE app.cli_environment_flows SET
            expires_at=CASE WHEN $7 THEN $8::bigint+60000 ELSE expires_at END,
            submitted=submitted OR $7,terminal=$7,updated_at=$9,phase=$10,engine=coalesce(engine,$11)
            WHERE wid=$1 AND device_id=$2 AND socket=$3 AND flow_id=$4 AND account_id=$5 AND method=$6 AND NOT closed AND NOT terminal
            AND expires_at>$8 AND updated_at<=$9 AND (NOT submitted OR $7 OR $10='submitting')
            AND (engine IS NULL OR engine=$11) RETURNING expires_at")
            .bind(self.context().wid()).bind(dev).bind(socket).bind(flow["flowId"].as_str()).bind(flow["accountId"].as_str()).bind(flow["method"].as_str())
            .bind(terminal(flow)).bind(now).bind(flow["updatedAt"].as_i64()).bind(flow["phase"].as_str()).bind(flow["engine"].as_str())
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(at) = expires {
            flow["expiresAt"] = json!(at);
            return Ok(true);
        }
        Ok(false)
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
        let account = match op.name {
            "account_upsert" | "account_remove" => op.args["id"].as_str(),
            "auth_start" => op.args["accountId"].as_str(),
            _ => None,
        };
        let n=sqlx::query("INSERT INTO app.cli_environment_ops(wid,op_id,device_id,socket,actor,op,engine,flow_id,state,created_at,due_at,account_id)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,'sending',$9,$10,$11) ON CONFLICT DO NOTHING")
 .bind(w).bind(source).bind(op.device).bind(socket).bind(actor).bind(op.name).bind(op.args["engine"].as_str()).bind(op.args["flowId"].as_str())
 .bind(at).bind(at+op.deadline_ms+5000).bind(account).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(cli(Code::Busy, ""));
        }
        let key = self
            .device_intent(EFFECT, &source.to_string(), op.device)
            .await?;
        self.device_claim(&key).await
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
