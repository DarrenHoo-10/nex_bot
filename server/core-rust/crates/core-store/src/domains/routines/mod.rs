use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{
        routines::*,
        todos::{invalid, text},
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod commands;
mod scheduler;
const LIVE:&str="SELECT to_jsonb(r)-'wid'-'legacy_seq' FROM app.agent_routines r JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
 WHERE r.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'";
const OCC:&str="SELECT (to_jsonb(o)-'wid'-'legacy_seq')||jsonb_build_object('bot_id',r.bot_id,'task_status',t.status)
 FROM app.routine_occurrences o JOIN app.agent_routines r ON o.wid=r.wid AND o.routine_id=r.id
 JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id LEFT JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id
 WHERE o.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'";
fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or(CoreError::Internal)
}
fn n(v: &Value, k: &str) -> Result<i64> {
    v[k].as_i64().ok_or(CoreError::Internal)
}
fn publish(o: &mut Value) {
    if matches!(o["status"].as_str(), Some("failed" | "retrying"))
        && let Some(raw) = o["reason"].as_str().filter(|r| !r.is_empty())
    {
        o["reason"] = json!(failure(raw))
    }
}
impl<M: Send> PgTx<M> {
    pub async fn routines(&mut self) -> Result<Vec<Value>> {
        trusted(self.context())?;
        sqlx::query_scalar(&format!(
            "{LIVE} AND r.deleted_at IS NULL ORDER BY r.created_at DESC,r.legacy_seq DESC,r.id"
        ))
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn recent_occurrences(&mut self) -> Result<Vec<Value>> {
        trusted(self.context())?;
        let mut rows: Vec<Value> = sqlx::query_scalar(&format!(
            "{OCC} ORDER BY o.created_at DESC,o.legacy_seq DESC,o.id DESC LIMIT 100"
        ))
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for row in &mut rows {
            publish(row)
        }
        Ok(rows)
    }
    pub async fn occurrence(&mut self, id: &str, reader: &dyn Reader<Self>) -> Result<Value> {
        trusted(self.context())?;
        let wid = self.context().wid();
        let mut row:Value=sqlx::query_scalar(&format!("{OCC} AND o.id=$2 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=o.wid AND f.task_id=o.task_id)"))
            .bind(wid).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(MISSING))?;
        publish(&mut row);
        let mut attempts:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(a)-'wid'-'occurrence_id' FROM app.routine_occurrence_attempts a WHERE wid=$1 AND occurrence_id=$2 ORDER BY attempt")
            .bind(wid).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        for a in &mut attempts {
            if a["status"] == "failed"
                && let Some(raw) = a["error"].as_str()
            {
                a["error"] = json!(failure(raw))
            }
        }
        let d = if let Some(task) = row["task_id"].as_str() {
            reader.detail(self, task).await?
        } else {
            Detail {
                task: Value::Null,
                messages: vec![],
                steps: vec![],
                streaming: String::new(),
            }
        };
        Ok(
            json!({"occurrence":row,"attempts":attempts,"task":d.task,"messages":d.messages,"steps":d.steps,"streaming":d.streaming}),
        )
    }
    /// Stop dispatch and drain writers before this snapshot, while the last lease still permits reads.
    /// The controller must fence that boot before using the snapshot on the old side.
    pub async fn routine_cutover(&mut self) -> Result<Cutover> {
        trusted(self.context())?;
        let wid = self.context().wid();
        let cursors=sqlx::query_as::<_,(String,i64,Option<i64>,bool)>("SELECT id,version,next_due_at,enabled=1 AND deleted_at IS NULL FROM app.agent_routines WHERE wid=$1")
            .bind(wid).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(|(id,version,due,enabled)|Cursor{id,version,due,enabled}).collect();
        let consumed=sqlx::query_as("SELECT routine_id,scheduled_at FROM app.routine_occurrences WHERE wid=$1 AND status<>'pending'").bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        let manual_ids = sqlx::query_as("SELECT id,routine_id,scheduled_at FROM app.routine_occurrences WHERE wid=$1 AND trigger_source='manual'",
        )
        .bind(wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let unsettled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.routine_occurrences WHERE wid=$1 AND status IN ('pending','running','retrying'))")
            .bind(wid).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(Cutover {
            wid,
            cut_epoch: self.context().cut_epoch(),
            unsettled,
            cursors,
            consumed,
            manual_ids,
        })
    }
    // Traverse actual UTC minutes, exactly as nextDaily does. Converting an ambiguous
    // local timestamp to UTC directly would choose the second occurrence on fall-back.
    pub async fn next_daily(&mut self, time: &str, zone: &str, after: i64) -> Result<i64> {
        minute(time)?;
        sqlx::query_scalar("WITH anchor AS (SELECT timezone($2,to_timestamp($1::bigint/1000.0)) AS prev)
            SELECT at_ms FROM anchor CROSS JOIN generate_series(($1::bigint/60000+1)*60000,$1::bigint+176400000,60000::bigint) AS x(at_ms)
            CROSS JOIN LATERAL (SELECT timezone($2,to_timestamp(at_ms/1000.0)) AS wall) p
            WHERE to_char(wall,'HH24:MI')=$3 AND (wall::date<>prev::date OR to_char(prev,'HH24:MI')<$3)
            ORDER BY at_ms LIMIT 1")
            .bind(after).bind(zone).bind(time).fetch_optional(self.connection()).await.map_err(db_error)?
            .ok_or_else(||invalid("无法计算下一次每日执行时间"))
    }
}
impl PgWrite {
    async fn routines_lock(&mut self) -> Result<i64> {
        trusted(self.context())?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('routines:'||$1::uuid::text,0))",
        )
        .bind(self.context().wid())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn plan(&mut self, id: &str) -> Result<Option<Value>> {
        sqlx::query_scalar(&format!("{LIVE} AND r.id=$2 FOR UPDATE OF r"))
            .bind(self.context().wid())
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
}
