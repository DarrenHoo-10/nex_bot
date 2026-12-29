//! Recheck the authenticated frozen proposal for an explicit decision and
//! independently at the durable dispatch boundary.
use super::frozen::derive;
use super::*;
use sqlx::PgConnection;
const CURRENT:&str=concat!(
    "WITH cards AS (SELECT a.* FROM app.approvals a JOIN app.legacy_approval_proof l
      ON (a.wid,a.id,a.tool_call_id)=(l.wid,l.approval_id,l.tool_call_id) WHERE a.wid=app.current_wid() AND l.tool_call_id=$1) ",
    include_str!("legacy_facts.sql"));

async fn current(conn: &mut PgConnection, call: &str) -> Result<Option<Value>> {
    let result: Option<(Value, Vec<u8>)> = sqlx::query_as(CURRENT)
        .bind(call)
        .fetch_optional(conn)
        .await
        .map_err(db_error)?;
    Ok(result.map(|(row, _)| row))
}

pub(crate) async fn snapshot<M: Send>(tx: &mut PgTx<M>, call: &str) -> Result<Value> {
    let record = current(tx.connection(), call)
        .await?
        .ok_or(CoreError::Forbidden)?;
    if !same_cut(tx, &record)
        || record["saved"] != true
        || record["prior"] != "resume"
        || record["unexpired"] != true
        || !matches!(
            record["state"].as_str(),
            Some("pending" | "approved" | "consumed")
        )
        || (record["state"] == "pending" && record["unsent"] != true)
    {
        return Err(CoreError::Forbidden);
    }
    derive(&record).ok_or(CoreError::Forbidden)
}

fn same_cut<M: Send>(tx: &PgTx<M>, record: &Value) -> bool {
    record["cut"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(tx.cut_id())
        && record["epoch"].as_u64() == Some(tx.context().cut_epoch())
}

impl PgWrite {
    /// The API commits a safe refusal before returning the actionable message.
    /// Never reinterpret an error on a possibly sent operation as a refusal.
    pub async fn close_unprovable_approval(
        &mut self,
        port: &dyn Runtime<PgWrite>,
        d: &Decision<'_>,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        d.validate()?;
        let id:Option<String>=sqlx::query_scalar("SELECT a.tool_call_id FROM app.approvals a
          JOIN app.legacy_approval_proof p ON (p.wid,p.approval_id,p.tool_call_id)=(a.wid,a.id,a.tool_call_id)
          WHERE a.wid=app.current_wid() AND a.id=$1 AND a.argument_hash=$2 AND a.status='pending' FOR UPDATE OF a")
          .bind(d.id).bind(d.hash).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(call) = id else { return Ok(false) };
        if !matches!(d.via, Via::Owner) || owner(self.context())? != d.session || d.remember {
            return Err(CoreError::Forbidden);
        }
        let record = current(self.connection(), &call)
            .await?
            .ok_or(CoreError::Forbidden)?;
        if !same_cut(self, &record) || record["unsent"] != true || record["prior"] == "reconcile" {
            return Err(CoreError::Conflict);
        }
        if record["saved"] == true
            && record["prior"] == "resume"
            && record["unexpired"] == true
            && derive(&record).is_some()
        {
            return Ok(false);
        }
        self.retire_card(port, d.id, &call).await?;
        Ok(true)
    }

    /// A pending card lacking origin evidence must not silently remain
    /// actionable. Never close an uncertain or already dispatched operation.
    pub(super) async fn retire_unprovable_cards(
        &mut self,
        port: &dyn Runtime<PgWrite>,
    ) -> Result<bool> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT a.id,p.tool_call_id FROM app.legacy_approval_proof p
            JOIN app.approvals a ON (p.wid,p.approval_id,p.tool_call_id)=(a.wid,a.id,a.tool_call_id)
            JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
            JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
            WHERE p.wid=app.current_wid() AND p.disposition='reissue' AND a.status='pending'
                AND c.status='awaiting_approval' AND t.status='awaiting_approval'
            ORDER BY a.id LIMIT 8 FOR UPDATE OF a SKIP LOCKED",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut closed = 0;
        for (id, call) in rows {
            let Some(record) = current(self.connection(), &call).await? else {
                continue;
            };
            if same_cut(self, &record) && record["unsent"] == true && record["prior"] == "reissue" {
                self.retire_card(port, &id, &call).await?;
                closed += 1;
            }
        }
        Ok(closed == 8)
    }
    async fn retire_card(
        &mut self,
        port: &dyn Runtime<PgWrite>,
        id: &str,
        call: &str,
    ) -> Result<()> {
        if !self.cancel_approval(call).await? {
            return Err(CoreError::Conflict);
        }
        port.expired(self, call).await?;
        let result = json!({"error":"原审批已关闭，请重新发起操作"}).to_string();
        let count=sqlx::query("UPDATE app.tool_calls SET result_json=$2,result_hash=$3 WHERE wid=app.current_wid() AND id=$1 AND status='rejected' AND result_json IS NULL AND effect_key IS NULL")
              .bind(call).bind(&result).bind(core_domain::legacy_digest::hash(&result)).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if count != 1 {
            return Err(CoreError::Conflict);
        }
        port.audit(
            self,
            "approval.reissue",
            id,
            json!({"reason":"legacy_proof_unavailable"}),
        )
        .await?;
        self.notify_on_commit("approvals.decided");
        Ok(())
    }
}
