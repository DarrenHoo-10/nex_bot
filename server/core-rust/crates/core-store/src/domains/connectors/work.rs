use super::*;
pub(super) struct Intent<'a> {
    pub op: &'static str,
    pub provider: &'a str,
    pub target: &'a str,
    pub version: i64,
    pub stamp: String,
    pub args: &'a Value,
}
impl<'a> Intent<'a> {
    pub fn connector(op: &'static str, row: &'a Value, args: &'a Value) -> Result<Self> {
        Ok(Self {
            op,
            target: get(row, "id")?,
            provider: get(row, "provider")?,
            version: num(row, "version")?,
            stamp: stamp(row),
            args,
        })
    }
    pub fn oauth(op: &'static str, provider: &'a str, target: &'a str, args: &'a Value) -> Self {
        Self {
            op,
            target,
            provider,
            version: 0,
            stamp: String::new(),
            args,
        }
    }
}
fn auth(op: &str) -> bool {
    matches!(op, "exchange" | "device_begin" | "device_poll")
}
impl PgWrite {
    /// Only for an attempt whose transport has not started. Keep OAuth
    /// material and the original work ticket, fenced by the claim identity.
    pub async fn defer_unsent_connector(&mut self, a: &Attempt) -> Result<()> {
        job(self)?;
        if a.kind != WORK || sha(a.key.as_str()) != a.payload_ref {
            return Err(CoreError::Forbidden);
        }
        let n = sqlx::query(
            "UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,
            claim_until=NULL,due_at=clock_timestamp()+interval '1 second'
            WHERE wid=$1 AND kind=$2 AND effect_key=$3 AND attempt_id=$4 AND claim_epoch=$5
              AND state IN ('claimed','sending')",
        )
        .bind(self.context().wid())
        .bind(WORK)
        .bind(a.key.as_str())
        .bind(a.attempt_id)
        .bind(self.fence().epoch() as i64)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }

    pub(super) async fn queue_connector(
        &mut self,
        svc: &Services<'_>,
        w: Intent<'_>,
        now: i64,
    ) -> Result<String> {
        let wid = self.context().wid();
        let source = if w.op == "mail" {
            format!("gmail:{}", get(w.args, "call")?)
        } else {
            id()
        };
        let key = EffectKey::new(WORK, &source, w.target, 0)?;
        let ticket = sha(key.as_str());
        let session = self.context().session();
        let (sid, sv) = (
            session.map(|s| s.id.clone()),
            session.map(|s| s.version as i64),
        );
        let material = svc.key.encrypt_json(w.args)?;
        sqlx::query("INSERT INTO app.connector_work(wid,id,operation,provider,target,version,stamp,material,created_at,session_id,session_version,request_hash)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
 .bind(wid).bind(&ticket).bind(w.op).bind(w.provider).bind(w.target).bind(w.version).bind(w.stamp).bind(material).bind(now).bind(sid).bind(sv).bind(sha(&w.args.to_string())).execute(self.connection()).await.map_err(db_error)?;
        self.enqueue(Effect {
            wid,
            key,
            kind: WORK.into(),
            payload_ref: ticket.clone(),
            due_ms: now,
        })
        .await?;
        self.notify_on_commit(WORK);
        Ok(ticket)
    }
    pub(super) async fn refresh_connector(
        &mut self,
        svc: &Services<'_>,
        row: &Value,
        now: i64,
    ) -> Result<String> {
        let prior:Option<String>=sqlx::query_scalar("SELECT id FROM app.connector_work WHERE wid=$1 AND target=$2 AND version=$3 AND stamp=$4 AND operation='refresh' AND result IS NULL")
 .bind(self.context().wid()).bind(get(row,"id")?).bind(num(row,"version")?).bind(stamp(row)).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(ticket) = prior {
            return Ok(ticket);
        }
        self.queue_connector(svc, Intent::connector("refresh", row, &Value::Null)?, now)
            .await
    }
    pub async fn connector_result(&mut self, id: &str) -> Result<Option<Value>> {
        let (op,provider,sid,ver,answer):(String,String,Option<String>,Option<i64>,Option<Value>)=sqlx::query_as("SELECT operation,provider,session_id,session_version,result FROM app.connector_work WHERE wid=$1 AND id=$2")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        match self.context().principal() {
            Principal::Callback(s) if op == "exchange" && s == &format!("oauth.{provider}") => {}
            Principal::User(user)
                if user == "local-owner"
                    && op == "refresh"
                    && self.context().session().is_some() => {}
            _ => {
                let (s, v) = subject(self)?;
                if sid != Some(s) || ver != Some(v) {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        if let Some(ref a) = answer {
            if let Some(e) = a["error"].as_str() {
                return Err(CoreError::Legacy {
                    status: 400,
                    message: e.to_string().into(),
                    code: None,
                });
            }
            if a["unknown"] == true {
                return if op == "revoke" {
                    Ok(Some(warning(&provider)))
                } else {
                    Err(CoreError::UnknownEffect)
                };
            }
        }
        Ok(answer)
    }
}
impl<M: Send> PgTx<M>
where
    Port: SessionCheck<PgTx<M>>,
{
    async fn work_row(&mut self, a: &Attempt, lock: bool) -> Result<Value> {
        job(self)?;
        if a.kind != WORK || sha(a.key.as_str()) != a.payload_ref {
            return Err(CoreError::Forbidden);
        }
        let mut sql =
            String::from("SELECT to_jsonb(w) FROM app.connector_work w WHERE wid=$1 AND id=$2");
        if lock {
            sql.push_str(" FOR UPDATE");
        }
        sqlx::query_scalar(&sql)
            .bind(self.context().wid())
            .bind(&a.payload_ref)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn valid_work(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        r: &Value,
        now: i64,
        lock: bool,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let target = get(r, "target")?;
        let op = get(r, "operation")?;
        if !r["result"].is_null() || now - num(r, "created_at")? > 120000 {
            return Ok(false);
        }
        if op == "revoke" {
            return Ok(true);
        }
        if auth(op) {
            let state:Option<(String,i64)>=sqlx::query_as("SELECT session_id,session_version FROM app.connector_oauth o WHERE wid=$1 AND id=$2 AND provider=$3 AND expires_at>$4 AND status=$5
 AND (target IS NULL OR EXISTS(SELECT FROM app.personal_connectors c WHERE c.wid=o.wid AND c.id=o.target AND c.version=o.target_version AND c.provider=o.provider))")
 .bind(wid).bind(target).bind(get(r,"provider")?).bind(now).bind(if op=="device_begin"{"pending"}else{"exchanging"}).fetch_optional(self.connection()).await.map_err(db_error)?;
            return match state {
                Some((session, ver))
                    if verified.allows(wid, &session, ver)
                        && (r["session_id"].is_null()
                            || (r["session_id"] == session && r["session_version"] == ver)) =>
                {
                    svc.port.session(self, &session, ver).await
                }
                _ => Ok(false),
            };
        }
        if let Some(session) = r["session_id"].as_str() {
            let version = num(r, "session_version")?;
            if !verified.allows(wid, session, version)
                || !svc.port.session(self, session, version).await?
            {
                return Ok(false);
            }
        }
        if op == "mail" {
            let args: Value = serde_json::from_str(&svc.key.decrypt(get(r, "material")?)?)
                .map_err(|_| CoreError::Internal)?;
            if !self.mail_active(get(&args, "task")?, lock).await? {
                return Ok(false);
            }
        }
        let (cid, version) = if op == "scan" {
            let active:Option<String>=sqlx::query_scalar("SELECT connector_id FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2 AND enabled=1 AND version=$3").bind(wid).bind(target).bind(num(r,"version")?).fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some(cid) = active else { return Ok(false) };
            let data: Value = serde_json::from_str(&svc.key.decrypt(get(r, "material")?)?)
                .map_err(|_| CoreError::Internal)?;
            if data["connector"] != cid {
                return Ok(false);
            }
            (cid, num(&data, "version")?)
        } else {
            (target.to_owned(), num(r, "version")?)
        };
        let mut sql = String::from(
            "SELECT to_jsonb(c) FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND version=$3 AND provider=$4 AND (enabled=1 OR $5='test')",
        );
        if lock {
            sql.push_str(" FOR SHARE");
        }
        let active: Option<Value> = sqlx::query_scalar(&sql)
            .bind(wid)
            .bind(&cid)
            .bind(version)
            .bind(get(r, "provider")?)
            .bind(op)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(active.is_some_and(|v| stamp(&v) == r["stamp"]))
    }
}
impl PgRead {
    pub async fn connector_live(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
    ) -> Result<bool> {
        let now = self.connector_now().await?;
        let row = self.work_row(a, false).await?;
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND state='sending' AND claim_until>clock_timestamp())")
 .bind(self.context().wid()).bind(a.key.as_str()).bind(a.attempt_id).fetch_one(self.connection()).await.map_err(db_error)?;
        if !current {
            return Ok(false);
        }
        self.valid_work(svc, verified, &row, now, false).await
    }
}
impl PgWrite {
    pub async fn start_connector(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
    ) -> Result<Option<Task>> {
        let now = self.connector_lock().await?;
        let row = self.work_row(a, true).await?;
        self.sending_for(a, std::time::Duration::from_secs(60))
            .await?;
        let op = get(&row, "operation")?;
        let target = get(&row, "target")?;
        if !self.valid_work(svc, verified, &row, now, true).await? {
            if auth(op) {
                self.oauth_error(target, STALE).await?;
            }
            self.end_work(a, &json!({"error":CHANGED}), Outcome::Failed)
                .await?;
            return Ok(None);
        }
        let mut args: Value = serde_json::from_str(&svc.key.decrypt(get(&row, "material")?)?)
            .map_err(|_| CoreError::Internal)?;
        if !auth(op) && op != "revoke" {
            let id = if op == "scan" {
                get(&args, "connector")?
            } else {
                target
            };
            let row = self.connector(id).await?;
            args["credential"] = secret(svc, &row, now)?;
            args["url"] = row["url"].clone();
            args["transport"] = row["transport"].clone();
        }
        Ok(Some(Task {
            operation: op.to_string(),
            provider: get(&row, "provider")?.to_string(),
            args,
            now,
        }))
    }
    async fn end_work(&mut self, a: &Attempt, result: &Value, outcome: Outcome<'_>) -> Result<()> {
        self.finish(a, outcome).await?;
        sqlx::query("UPDATE app.connector_work SET result=$3,material=NULL WHERE wid=$1 AND id=$2 AND result IS NULL")
 .bind(self.context().wid()).bind(&a.payload_ref).bind(result).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("connector.result");
        Ok(())
    }
    pub async fn settle_connector(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
        completion: Completion,
    ) -> Result<()> {
        let now = self.connector_lock().await?;
        let wid = self.context().wid();
        let r = self.work_row(a, true).await?;
        let target = get(&r, "target")?;
        let op = get(&r, "operation")?;
        let p = get(&r, "provider")?;
        let version = num(&r, "version")?;
        let mut outcome = if matches!(completion, Completion::Unknown) {
            Outcome::Unknown
        } else if matches!(completion, Completion::Denied | Completion::Failed(_)) {
            Outcome::Failed
        } else {
            Outcome::Sent(&a.payload_ref)
        };
        if !self.valid_work(svc, verified, &r, now, true).await? {
            if auth(op) {
                self.oauth_error(target, STALE).await?;
            }
            return self.end_work(a, &json!({"error":CHANGED}), outcome).await;
        }
        let result = match completion {
            Completion::Value(v) if op == "mail" => {
                json!({"encrypted":svc.key.encrypt_json(&v)?})
            }
            Completion::Value(v) if auth(op) => self.save_authorization(svc, &r, &v, now).await?,
            Completion::Value(v) if op == "revoke" => v,
            Completion::Value(v) if op == "refresh" => {
                let enc = svc.key.encrypt_json(&v["credential"])?;
                let n=sqlx::query("UPDATE app.personal_connectors SET credential=$4 WHERE wid=$1 AND id=$2 AND version=$3 AND provider='gmail' AND enabled=1")
 .bind(wid).bind(target).bind(version).bind(enc).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() != 1 {
                    return Err(CoreError::Conflict);
                }
                json!({"ok":true})
            }
            Completion::Value(v) if op == "test" => {
                let row = self.connector(target).await?;
                let old = row["account"].as_str();
                let next = v["account"].as_str();
                if old.zip(next).is_some_and(|(o, n)| {
                    if p == "gmail" {
                        o != n
                    } else {
                        !o.eq_ignore_ascii_case(n)
                    }
                }) {
                    json!({"error":if p=="gmail"{"邮箱身份已变化，请重新连接"}else{"GitHub 账号已变化，请重新连接"}})
                } else {
                    let tools = v["tools"].as_array().ok_or(CoreError::Invalid)?;
                    sqlx::query("UPDATE app.personal_connectors SET checked_at=$4,error=NULL,account=coalesce(account,$5),version=version+1,tools_json=$6 WHERE wid=$1 AND id=$2 AND version=$3")
 .bind(wid).bind(target).bind(version).bind(now).bind(next).bind(v["tools"].to_string()).execute(self.connection()).await.map_err(db_error)?;
                    json!({"ok":true,"count":tools.len()})
                }
            }
            Completion::Scan(scan) if op == "scan" => {
                let data: Value = serde_json::from_str(&svc.key.decrypt(get(&r, "material")?)?)
                    .map_err(|_| CoreError::Internal)?;
                self.apply_scan(svc, &data["monitor"], scan, now).await?;
                json!({"ok":true})
            }
            other => {
                let denied = matches!(other, Completion::Denied)
                    || op == "refresh" && matches!(other, Completion::Unknown);
                let message = match other {
                    Completion::Failed(s) => s,
                    Completion::Denied if p == "github" => GH_AUTH,
                    Completion::Denied => GMAIL_AUTH,
                    _ => failure(p),
                };
                if op == "revoke" {
                    warning(p)
                } else if auth(op) {
                    self.oauth_error(target, message).await?
                } else if op == "test"
                    && p == "gmail"
                    && denied
                    && serde_json::from_str::<Value>(&svc.key.decrypt(get(&r, "material")?)?)
                        .map_err(|_| CoreError::Internal)?["refreshed"]
                        != true
                {
                    let row = self.connector(target).await?;
                    let ticket = self.refresh_connector(svc, &row, now).await?;
                    json!({"refresh":ticket})
                } else {
                    if op == "scan" {
                        sqlx::query("UPDATE app.personal_connector_monitors SET last_error=$3 WHERE wid=$1 AND id=$2").bind(wid).bind(target).bind(message).execute(self.connection()).await.map_err(db_error)?;
                    }
                    if denied || op == "test" {
                        let (cid, ver) = if op == "scan" {
                            let args: Value =
                                serde_json::from_str(&svc.key.decrypt(get(&r, "material")?)?)
                                    .map_err(|_| CoreError::Internal)?;
                            (get(&args, "connector")?.to_string(), num(&args, "version")?)
                        } else {
                            (target.to_owned(), version)
                        };
                        sqlx::query("UPDATE app.personal_connectors SET error=$4,credential=CASE WHEN $5 THEN NULL ELSE credential END,version=CASE WHEN $5 THEN version+1 ELSE version END WHERE wid=$1 AND id=$2 AND version=$3")
 .bind(wid).bind(cid).bind(ver).bind(message).bind(denied).execute(self.connection()).await.map_err(db_error)?;
                    }
                    if matches!(outcome, Outcome::Sent(_)) {
                        outcome = Outcome::Failed
                    }
                    json!({"error":message})
                }
            }
        };
        self.end_work(a, &result, outcome).await
    }
}
