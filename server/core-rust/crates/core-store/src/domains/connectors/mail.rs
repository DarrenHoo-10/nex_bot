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
        let mut args = json!({"call":call,"task":task,"tool":tool,"parameters":params});
        let source = format!("gmail:{call}");
        // Round 0 and its one possible post-401 retry have distinct stable
        // effect keys. Always follow the first receipt, even after a restart.
        for round in 0..=1 {
            let key = EffectKey::new(WORK, &source, id, round)?;
            let ticket = sha(key.as_str());
            let prior:Option<(String,i64,String,Option<Value>)>=sqlx::query_as("SELECT stamp,version,request_hash,result FROM app.connector_work WHERE wid=$1 AND id=$2 AND operation='mail' AND target=$3")
                .bind(wid).bind(&ticket).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some((old, version, hash, out)) = prior else {
                // Expired receipts cannot be resurrected behind a terminal outbox key.
                if self.effect_state(&key).await?.is_some() {
                    return Err(invalid("邮件查询已过期，请重新发起"));
                }
                let credential = secret(svc, &row, now)?;
                if round == 0
                    && credential["expiresAt"]
                        .as_i64()
                        .is_none_or(|t| t <= now + 60000)
                {
                    return self
                        .refresh_connector(svc, &row, now)
                        .await
                        .map(Answer::Refresh);
                }
                return self
                    .queue_connector(svc, work::Intent::connector("mail", &row, &args)?, now)
                    .await
                    .map(Answer::Pending);
            };
            if hash != work::request_hash(&args) {
                return Err(CoreError::InputMismatch);
            }
            if version != num(&row, "version")? {
                return Err(invalid(CHANGED));
            }
            let Some(out) = out else {
                return Ok(Answer::Pending(ticket));
            };
            if round == 0
                && let Some(refresh) = out["refresh"].as_str()
            {
                let result:Option<Value>=sqlx::query_scalar("SELECT result FROM app.connector_work WHERE wid=$1 AND id=$2 AND operation='refresh' AND target=$3 AND version=$4 AND stamp=$5")
                    .bind(wid).bind(refresh).bind(id).bind(version).bind(&old).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(CHANGED))?;
                let Some(result) = result else {
                    return Ok(Answer::Refresh(refresh.into()));
                };
                check_mail_error(&result)?;
                if result["ok"] != true || stamp(&row) == old {
                    return Err(invalid(CHANGED));
                }
                args["refreshed"] = json!(true);
                continue;
            }
            check_mail_error(&out)?;
            if old != stamp(&row) {
                return Err(invalid(CHANGED));
            }
            let enc = out["encrypted"].as_str().ok_or(CoreError::UnknownEffect)?;
            let body = svc.key.decrypt(enc)?;
            let data: Value = serde_json::from_str(&body).map_err(|_| CoreError::Internal)?;
            return Ok(Answer::Done(
                json!({"text":data.to_string(),"structured":data,"isError":false}),
            ));
        }
        Err(CoreError::UnknownEffect)
    }
}

fn check_mail_error(out: &Value) -> Result<()> {
    if out["busy"] == true {
        return Err(CoreError::Busy);
    }
    if let Some(message) = out["error"].as_str() {
        return Err(CoreError::Legacy {
            status: 400,
            message: message.to_string().into(),
            code: None,
        });
    }
    if out["unknown"] == true || out["closedUnknown"] == true {
        return Err(CoreError::UnknownEffect);
    }
    Ok(())
}
