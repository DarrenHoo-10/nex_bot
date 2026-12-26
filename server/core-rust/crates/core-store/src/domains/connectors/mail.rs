use super::*;
use core_domain::domains::connectors::mail;
impl<M: Send> PgTx<M> {
    pub(super) async fn mail_active(&mut self, task: &str, lock: bool) -> Result<bool> {
        let mut sql = String::from("SELECT EXISTS(SELECT FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id) WHERE t.wid=$1 AND t.id=$2 AND t.ended_at IS NULL AND b.status='active' AND t.owner_user_id='local-owner'
 AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE (g.wid,g.task_id)=(t.wid,t.id) AND g.execution=1)");
        if lock {
            sql.push_str(" FOR SHARE OF t,b");
        }
        sql.push(')');
        sqlx::query_scalar(&sql)
            .bind(self.context().wid())
            .bind(task)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    /// D08 supplies its verified, private task and approved call. No raw credentials are returned.
    pub async fn gmail_call(
        &mut self,
        svc: &Services<'_>,
        task: &str,
        call: &str,
        input: &Value,
    ) -> Result<Answer> {
        job(self)?;
        let now = self.connector_lock().await?;
        let wid = self.context().wid();
        if !self.mail_active(task, true).await? || call.is_empty() {
            return Err(CoreError::Forbidden);
        }
        let id = text(&input["connectorId"], 100)?;
        let row = self.connector(id).await?;
        if row["provider"] != "gmail"
            || row["enabled"] != 1
            || row["version"] != input["connectorVersion"]
        {
            return Err(invalid(CHANGED));
        }
        let tool = text(&input["tool"], 200)?;
        let params = input.get("parameters").cloned().unwrap_or(json!({}));
        mail::validate(tool, &params)?;
        let args = json!({"call":call,"task":task,"tool":tool,"parameters":params});
        let source = format!("gmail:{call}");
        let ticket = sha(EffectKey::new(WORK, &source, id, 0)?.as_str());
        let prior:Option<(String,Option<Value>)>=sqlx::query_as("SELECT stamp,result FROM app.connector_work WHERE wid=$1 AND id=$2 AND operation='mail' AND target=$3 AND version=$4 AND request_hash=$5")
 .bind(wid).bind(&ticket).bind(id).bind(num(&row,"version")?).bind(sha(&args.to_string())).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((stamp_at_start, out)) = prior {
            if stamp_at_start != stamp(&row) {
                return Err(invalid(CHANGED));
            }
            let Some(out) = out else {
                return Ok(Answer::Pending(ticket));
            };
            let enc = out["encrypted"].as_str().ok_or(CoreError::UnknownEffect)?;
            let body = svc.key.decrypt(enc)?;
            let data: Value = serde_json::from_str(&body).map_err(|_| CoreError::Internal)?;
            return Ok(Answer::Done(
                json!({"text":data.to_string(),"structured":data,"isError":false}),
            ));
        }
        let credential = secret(svc, &row, now)?;
        if credential["expiresAt"]
            .as_i64()
            .is_none_or(|t| t <= now + 60000)
        {
            return self
                .refresh_connector(svc, &row, now)
                .await
                .map(Answer::Refresh);
        }
        self.queue_connector(svc, work::Intent::connector("mail", &row, &args)?, now)
            .await
            .map(Answer::Pending)
    }
}
