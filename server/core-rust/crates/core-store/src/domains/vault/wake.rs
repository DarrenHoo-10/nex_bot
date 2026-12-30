use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey},
};

impl PgWrite {
    pub(super) async fn queue_vault_wakeup(
        &mut self,
        r: &Value,
        result: &Value,
        session: &str,
        now: i64,
    ) -> Result<()> {
        let Some((kind, target)) = string(r, "requester")?.split_once(':') else {
            return Ok(());
        };
        if !matches!(kind, "bot" | "cli") {
            return Ok(());
        }
        let rid = string(r, "id")?;
        let scene = string(r, "scene")?;
        let (action, content) = match (kind, result["itemId"].as_str()) {
            ("bot", Some(id)) => {
                let keys = fields(&r["form_json"])?
                    .iter()
                    .map(|f| string(f, "key"))
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
                (
                    "submit",
                    format!("[密钥已保存] 「{scene}」{id} 字段：{keys}"),
                )
            }
            ("bot", None) => ("dismiss", format!("[用户取消了密钥填写] 「{scene}」")),
            (_, Some(id)) => (
                "submit",
                format!("[NexBot] 密钥「{scene}」已保存（{id}），用 nex secret run 使用"),
            ),
            (_, None) => (
                "dismiss",
                format!("[NexBot] 用户取消了密钥「{scene}」的填写"),
            ),
        };
        sqlx::query("INSERT INTO app.vault_wakeups(wid,request_id,target_kind,target_id,conversation_id,content,session_id,source_key,next_at,created_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$9) ON CONFLICT DO NOTHING")
            .bind(self.context().wid()).bind(rid).bind(kind).bind(target).bind(if kind=="bot"{r["conversation_id"].as_str()}else{None})
            .bind(content).bind(session).bind(format!("secret-{action}:{rid}")).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if kind == "cli" {
            // Give the same waiting session 30 s to acknowledge. A dropped
            // process or a missing ACK must never suppress the wake forever.
            sqlx::query("UPDATE app.vault_wakeups SET next_at=$3+30000::bigint
                WHERE wid=$1 AND request_id=$2 AND status='pending' AND EXISTS(
                    SELECT FROM app.vault_cli_receipts WHERE wid=$1 AND target=$2 AND session_key=$4 AND wait_until>$3)")
                .bind(self.context().wid()).bind(rid).bind(now).bind(target).execute(self.connection()).await.map_err(db_error)?;
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
        }
        self.notify_on_commit("vault.wake");
        Ok(())
    }
    pub async fn expedite_vault_wakeups(&mut self) -> Result<()> {
        self.lock_workflow().await?;
        sqlx::query("UPDATE app.vault_wakeups SET next_at=floor(extract(epoch FROM clock_timestamp())*1000)
            WHERE wid=$1 AND status='pending' AND target_kind='bot' AND next_at>extract(epoch FROM clock_timestamp())*1000")
            .bind(self.context().wid()).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("vault.wake");
        Ok(())
    }
    /// Port only routes to an internal inbox or prepares an outbox destination. No network I/O here.
    pub async fn vault_drain(&mut self, port: &dyn vault::Wake<PgWrite>) -> Result<i64> {
        let now = self.vault_lock().await?;
        let wid = self.context().wid();
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(w)-'wid' FROM app.vault_wakeups w WHERE wid=$1 AND status='pending'
            AND next_at<=$2 ORDER BY next_at,created_at,request_id LIMIT 50 FOR UPDATE SKIP LOCKED",
        )
        .bind(wid)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for row in rows {
            let id = string(&row, "request_id")?;
            let status = match port.route(self, &row).await? {
                vault::Delivery::Busy => {
                    sqlx::query("UPDATE app.vault_wakeups SET attempts=attempts+1,next_at=$3::bigint+least(30000,1000*(1<<least(attempts,5)::int))
                        WHERE wid=$1 AND request_id=$2").bind(wid).bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    continue;
                }
                vault::Delivery::Dead => "dead",
                vault::Delivery::Accepted => "delivered",
                vault::Delivery::External {
                    kind,
                    destination,
                    payload_ref,
                } => {
                    self.enqueue(Effect {
                        wid,
                        key: EffectKey::new(&kind, string(&row, "source_key")?, &destination, 0)?,
                        kind,
                        payload_ref,
                        due_ms: now,
                    })
                    .await?;
                    "delivered"
                }
            };
            sqlx::query("UPDATE app.vault_wakeups SET status=$3,delivered_at=$4 WHERE wid=$1 AND request_id=$2")
                .bind(wid).bind(id).bind(status).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        let next: Option<i64> = sqlx::query_scalar(
            "SELECT min(next_at) FROM app.vault_wakeups WHERE wid=$1 AND status='pending'",
        )
        .bind(wid)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(next.map_or(60000, |n| n.saturating_sub(now).clamp(1, 5000)))
    }
}
