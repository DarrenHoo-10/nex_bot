use super::*;
use crate::{
    events::RequestHash,
    postgres::registration::{Registration, sealed},
};
/// How long one attempt may stay `sending`. The worker asserts that its
/// request, the session recheck and the registration fit inside.
pub const SENDING: std::time::Duration = std::time::Duration::from_secs(80);
/// Only the database session checks and audit hooks are used for settlement.
/// Transport calls and monitor task admission are outside the retry scope.
pub struct ConnectorResult<'a> {
    pub svc: &'a Services<'a>,
    pub attempt: &'a Attempt,
    pub verified: &'a SessionVerification,
    pub reply: &'a Completion,
}
impl sealed::Sealed for ConnectorResult<'_> {}
impl Registration for ConnectorResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        if matches!(self.reply, Completion::Busy) {
            return Err(CoreError::Invalid);
        }
        tx.settle_connector(self.svc, self.verified, self.attempt, self.reply.clone())
            .await
    }
}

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
pub(super) fn request_hash(args: &Value) -> String {
    sha(&core_domain::legacy_digest::canonical(args))
}
fn auth(op: &str) -> bool {
    matches!(op, "exchange" | "device_begin" | "device_poll")
}
impl PgWrite {
    /// End the local wait only. An audit record and the original unknown
    /// outbox attempt survive. No claim of upstream success or failure is made.
    pub(super) async fn close_unknown_work(
        &mut self,
        svc: &Services<'_>,
        target: &str,
        operation: Option<&str>,
    ) -> Result<()> {
        let closed:Vec<String>=sqlx::query_scalar("UPDATE app.connector_work SET result=jsonb_build_object('closedUnknown',true)
            WHERE wid=$1 AND ctid=ANY(ARRAY(SELECT ctid FROM app.connector_work
                WHERE wid=$1 AND target=$2 AND result->>'unknown'='true' AND ($3::text IS NULL OR operation=$3) LIMIT 32))
            RETURNING id")
            .bind(self.context().wid()).bind(target).bind(operation).fetch_all(self.connection()).await.map_err(db_error)?;
        for ticket in closed {
            svc.port
                .audit(self, "connector.unknown.closed", &ticket)
                .await?;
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
        if matches!(w.op, "refresh" | "scan" | "identify" | "test" | "mail") {
            self.close_unknown_work(svc, w.target, Some(w.op)).await?;
        }
        let source = if w.op == "mail" {
            format!("gmail:{}", get(w.args, "call")?)
        } else {
            id()
        };
        let key = EffectKey::new(
            WORK,
            &source,
            w.target,
            u32::from(w.op == "mail" && w.args["refreshed"] == true),
        )?;
        let ticket = sha(key.as_str());
        let session = self.context().session();
        let (sid, sv) = (
            session.map(|s| s.id.clone()),
            session.map(|s| s.version as i64),
        );
        let material = svc.key.encrypt_json(w.args)?;
        let inserted=sqlx::query("INSERT INTO app.connector_work(wid,id,operation,provider,target,version,stamp,material,created_at,session_id,session_version,request_hash,revoke_account,monitor_id)
 SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,lower($13),$14
 WHERE $3 NOT IN ('scan','identify') OR EXISTS(
   SELECT FROM app.personal_connector_monitors m JOIN app.personal_connectors c ON (m.wid,m.connector_id)=(c.wid,c.id)
   WHERE c.wid=$1 AND m.enabled=1 AND c.provider='github' AND c.enabled=1
     AND encode(sha256(convert_to(c.credential,'UTF8')),'hex')=$7
     AND (($3='scan' AND m.id=$5 AND m.version=$6 AND c.id=$15 AND c.version=$16
       AND c.scan_stamp IS NOT DISTINCT FROM $17 AND c.scan_refreshed IS NOT DISTINCT FROM $18)
      OR ($3='identify' AND m.id=$14 AND c.id=$5 AND c.version=$6 AND m.secret_enc IS NOT NULL)))")
 .bind(wid).bind(&ticket).bind(w.op).bind(w.provider).bind(w.target).bind(w.version).bind(w.stamp).bind(material).bind(now).bind(sid).bind(sv).bind(request_hash(w.args)).bind(if w.op=="revoke"{w.args["account"].as_str()}else{None}).bind(w.args["monitorId"].as_str())
 .bind(w.args["connector"].as_str()).bind(w.args["version"].as_i64())
 .bind(w.args["scanStamp"].as_str()).bind(w.args["scanRefreshed"].as_bool())
 .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if inserted != 1 {
            return Err(CoreError::Conflict);
        }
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
    pub(super) async fn warn_github_refresh(
        &mut self,
        target: &str,
        version: i64,
        stamp: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE app.personal_connectors SET error=$5 WHERE wid=$1 AND provider='github'
            AND id=$2 AND version=$3 AND encode(sha256(convert_to(credential,'UTF8')),'hex')=$4",
        )
        .bind(self.context().wid())
        .bind(target)
        .bind(version)
        .bind(stamp)
        .bind(GH_REFRESH_UNKNOWN)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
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
}
impl<M: Send> PgTx<M> {
    pub async fn connector_result(&mut self, id: &str) -> Result<Option<Value>> {
        let (op,provider,sid,ver,answer,monitor):(String,String,Option<String>,Option<i64>,Option<Value>,Option<String>)=sqlx::query_as("SELECT operation,provider,session_id,session_version,result,monitor_id FROM app.connector_work WHERE wid=$1 AND id=$2")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        match self.context().principal() {
            Principal::Callback(s)
                if op == "identify"
                    && monitor
                        .as_deref()
                        .is_some_and(|m| s.strip_prefix("github.hook:") == Some(m)) => {}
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
            if a["busy"] == true {
                return Err(CoreError::Legacy {
                    status: 503,
                    message: "服务繁忙，请稍后重试".into(),
                    code: None,
                });
            }
            if let Some(e) = a["error"].as_str() {
                return Err(CoreError::Legacy {
                    status: 400,
                    message: e.to_string().into(),
                    code: None,
                });
            }
            if a["unknown"] == true || a["closedUnknown"] == true {
                return if op == "revoke" {
                    Ok(Some(warning(&provider)))
                } else if op == "refresh" && provider == "github" {
                    Err(invalid(GH_REFRESH_UNKNOWN))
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
    pub(super) async fn valid_work(
        &mut self,
        svc: &Services<'_>,
        verified: Option<&SessionVerification>,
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
                    if verified.is_some_and(|v| v.allows(wid, &session, ver))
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
            if !verified.is_some_and(|v| v.allows(wid, session, version))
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
        if op == "identify" {
            let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2 AND connector_id=$3 AND enabled=1 AND secret_enc IS NOT NULL)")
                .bind(wid).bind(get(r,"monitor_id")?).bind(target).fetch_one(self.connection()).await.map_err(db_error)?;
            if !current {
                return Ok(false);
            }
        }
        let mut scan_snapshot = None;
        let (cid, version) = if op == "scan" {
            let active:Option<String>=sqlx::query_scalar("SELECT connector_id FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2 AND enabled=1 AND version=$3").bind(wid).bind(target).bind(num(r,"version")?).fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some(cid) = active else { return Ok(false) };
            let data: Value = serde_json::from_str(&svc.key.decrypt(get(r, "material")?)?)
                .map_err(|_| CoreError::Internal)?;
            if data["connector"] != cid {
                return Ok(false);
            }
            if data.get("scanRefreshed").is_some() {
                scan_snapshot = Some((data["scanStamp"].clone(), data["scanRefreshed"].clone()));
            }
            (cid, num(&data, "version")?)
        } else {
            (target.to_owned(), num(r, "version")?)
        };
        let mut sql = String::from(
            "SELECT jsonb_build_object('credential',credential,'scanStamp',scan_stamp,'scanRefreshed',scan_refreshed) FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND version=$3 AND provider=$4 AND (enabled=1 OR $5 IN ('test','refresh'))
             AND c.kind NOT IN ('stock-finance','feishu','wecom')
             AND NOT EXISTS(SELECT FROM app.stock_finance_bindings f WHERE (f.wid,f.connector_id)=(c.wid,c.id))
             AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.connector_id)=(c.wid,c.id))",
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
        Ok(active.is_some_and(|v| {
            stamp(&v) == r["stamp"]
                && scan_snapshot
                    .as_ref()
                    .is_none_or(|(s, b)| &v["scanStamp"] == s && &v["scanRefreshed"] == b)
        }))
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
        self.valid_work(svc, Some(verified), &row, now, false).await
    }
}
impl PgWrite {
    pub async fn start_connector(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
    ) -> Result<Option<Task>> {
        let now = self.connector_now().await?;
        let row = self.work_row(a, true).await?;
        self.sending_for(a, SENDING).await?;
        let op = get(&row, "operation")?;
        let target = get(&row, "target")?;
        if !self
            .valid_work(svc, Some(verified), &row, now, true)
            .await?
        {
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
            // valid_work(..., true) already holds the version- and stamp-checked
            // row FOR SHARE until commit. Do not upgrade concurrent readers.
            let row = self.read_connector(id, false).await?;
            let Ok(credential) = secret(svc, &row, now) else {
                self.end_work(a, &json!({"error":CHANGED}), Outcome::Failed)
                    .await?;
                return Ok(None);
            };
            args["credential"] = credential;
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
              AND state='claimed'",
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

    /// Validation could not finish after the claim entered sending. The
    /// transport has not run. Retry under the normal outbox attempt budget.
    pub async fn retry_unsent_connector(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
    ) -> Result<()> {
        self.settle_connector(svc, verified, a, Completion::Busy)
            .await
    }
    pub(super) async fn settle_connector(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        a: &Attempt,
        completion: Completion,
    ) -> Result<()> {
        job(self)?;
        if !matches!(completion, Completion::Busy) {
            let bytes = zeroize::Zeroizing::new(
                serde_json::to_vec(&completion).map_err(|_| CoreError::Internal)?,
            );
            if !self
                .new_workflow_result(a, WORK, RequestHash::of(&bytes))
                .await?
            {
                return Ok(());
            }
        }
        let now = self.connector_now().await?;
        let wid = self.context().wid();
        let r = self.work_row(a, true).await?;
        if !r["result"].is_null() {
            return Err(CoreError::Conflict);
        }
        let target = get(&r, "target")?;
        let op = get(&r, "operation")?;
        let p = get(&r, "provider")?;
        let version = num(&r, "version")?;
        if matches!(completion, Completion::Busy) {
            // Validation failed before any I/O. Only the first unsent request may be returned to the queue.
            self.finish(a, Outcome::RetryNotExecuted).await?;
            let exhausted=sqlx::query("UPDATE app.connector_work SET result='{\"busy\":true}',material=NULL
                WHERE wid=$1 AND id=$2 AND EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND effect_key=$3 AND state='failed')")
                .bind(wid).bind(&a.payload_ref).bind(a.key.as_str()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if exhausted > 0 {
                if auth(op) {
                    self.oauth_error(target, "服务繁忙，请稍后重试").await?;
                }
                self.notify_on_commit("connector.result");
            }
            return Ok(());
        }
        let mut outcome = if matches!(completion, Completion::Unknown) {
            Outcome::Unknown
        } else if matches!(completion, Completion::Denied | Completion::Failed(_)) {
            Outcome::Failed
        } else {
            Outcome::Sent(&a.payload_ref)
        };
        let current = self.valid_work(svc, Some(verified), &r, now, true).await?;
        let result = match completion {
            // An expired session invalidates a reply, but it cannot undo an
            // external effect. Keep this receipt consistent with the outbox.
            Completion::Unknown => {
                if p == "github" && op == "refresh" {
                    self.warn_github_refresh(target, version, get(&r, "stamp")?)
                        .await?;
                }
                if auth(op) {
                    let message = if current {
                        "连接结果未确认，请重新连接"
                    } else {
                        STALE
                    };
                    self.oauth_error(target, message).await?;
                }
                json!({"unknown":true})
            }
            _ if !current => {
                if auth(op) {
                    self.oauth_error(target, STALE).await?;
                }
                return self.end_work(a, &json!({"error":CHANGED}), outcome).await;
            }
            Completion::Value(v) if op == "identify" => {
                sqlx::query("UPDATE app.personal_connector_monitors SET state_json=(state_json::jsonb || jsonb_build_object('accountLogin',$3::text,'accountStamp',$4::text))::text
                    WHERE wid=$1 AND id=$2 AND connector_id=$5")
                    .bind(wid).bind(get(&r,"monitor_id")?).bind(get(&v,"account")?).bind(get(&r,"stamp")?).bind(target).execute(self.connection()).await.map_err(db_error)?;
                json!({"ok":true})
            }
            Completion::Value(v) if op == "mail" => {
                json!({"encrypted":svc.key.encrypt_json(&v)?})
            }
            Completion::Value(v) if auth(op) => self.save_authorization(svc, &r, &v, now).await?,
            Completion::Value(v) if op == "revoke" => v,
            Completion::Value(v) if op == "refresh" => {
                let enc = svc.key.encrypt_json(&v["credential"])?;
                let refreshed = (p == "github").then(|| sha(&enc));
                let n=sqlx::query("UPDATE app.personal_connectors SET credential=$4,error=NULL,scan_stamp=$6,scan_refreshed=$6::text IS NOT NULL,scan_retry_at=NULL WHERE wid=$1 AND id=$2 AND version=$3 AND provider=$5")
 .bind(wid).bind(target).bind(version).bind(enc).bind(p).bind(refreshed).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() != 1 {
                    return Err(CoreError::Conflict);
                }
                if p == "github" {
                    self.notify_on_commit(TICK);
                }
                json!({"ok":true})
            }
            Completion::Value(v) if op == "test" => {
                let row = self.connector(target).await?;
                let old = row["account"].as_str();
                let next = v["account"].as_str();
                if old.is_none() && next.is_some() && sqlx::query_scalar::<_,bool>(
                    "SELECT EXISTS(SELECT FROM app.personal_connectors WHERE wid=$1 AND provider=$2 AND id<>$3 AND lower(account)=lower($4))")
                    .bind(wid).bind(p).bind(target).bind(next).fetch_one(self.connection()).await.map_err(db_error)? {
                    json!({"error":"此账号已连接，请在已有连接中重新授权"})
                } else if old.zip(next).is_some_and(|(o, n)| {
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
                // Admission can create tasks. Register only the encrypted observation.
                // A null result keeps the existing single-flight constraint active.
                self.finish(a, Outcome::Sent(&a.payload_ref)).await?;
                sqlx::query("UPDATE app.connector_work SET pending_scan=$3 WHERE wid=$1 AND id=$2")
                    .bind(wid)
                    .bind(&a.payload_ref)
                    .bind(svc.key.encrypt_json(&scan)?)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                self.notify_on_commit(TICK);
                return Ok(());
            }
            other => {
                let denied = matches!(other, Completion::Denied);
                let message = match other {
                    Completion::Failed(s) => s,
                    Completion::Denied if p == "github" => GH_AUTH,
                    Completion::Denied => GMAIL_AUTH,
                    _ => failure(p),
                };
                // A scan's first denial schedules one shared refresh in
                // the next tick. Registration itself performs no external I/O.
                if denied && op == "scan" && p == "github" {
                    let args: Value = serde_json::from_str(&svc.key.decrypt(get(&r, "material")?)?)
                        .map_err(|_| CoreError::Internal)?;
                    let cid = get(&args, "connector")?;
                    let row = self.connector(cid).await?;
                    if args["refreshed"] != true && refreshable(p, &secret(svc, &row, now)?) {
                        sqlx::query("UPDATE app.personal_connectors SET scan_stamp=$3,scan_refreshed=false
                            WHERE wid=$1 AND id=$2 AND (scan_stamp IS DISTINCT FROM $3 OR scan_refreshed)")
                            .bind(wid).bind(cid).bind(get(&r,"stamp")?).execute(self.connection()).await.map_err(db_error)?;
                        self.notify_on_commit(TICK);
                        return self
                            .end_work(a, &json!({"refreshRequired":true}), Outcome::Failed)
                            .await;
                    }
                }
                if op == "refresh" && p == "github" && !denied {
                    sqlx::query("UPDATE app.personal_connectors SET scan_retry_at=$3 WHERE wid=$1 AND id=$2")
                        .bind(wid).bind(target).bind(now+60000).execute(self.connection()).await.map_err(db_error)?;
                }
                if op == "revoke" {
                    warning(p)
                } else if auth(op) {
                    self.oauth_error(target, message).await?
                } else if matches!(op, "test" | "mail")
                    && denied
                    && refreshable(p, &secret(svc, &self.connector(target).await?, now)?)
                    && serde_json::from_str::<Value>(&svc.key.decrypt(get(&r, "material")?)?)
                        .map_err(|_| CoreError::Internal)?["refreshed"]
                        != true
                {
                    let row = self.connector(target).await?;
                    let ticket = self.refresh_connector(svc, &row, now).await?;
                    json!({"refresh":ticket})
                } else {
                    if op == "scan" {
                        sqlx::query("UPDATE app.personal_connector_monitors SET last_error=$3,last_run_at=$4 WHERE wid=$1 AND id=$2").bind(wid).bind(target).bind(message).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    }
                    if denied && p != "mcp" {
                        let (cid, ver) = if op == "scan" {
                            let args: Value =
                                serde_json::from_str(&svc.key.decrypt(get(&r, "material")?)?)
                                    .map_err(|_| CoreError::Internal)?;
                            (get(&args, "connector")?.to_string(), num(&args, "version")?)
                        } else {
                            (target.to_owned(), version)
                        };
                        sqlx::query("UPDATE app.personal_connectors SET error=$4,credential=NULL,version=version+1 WHERE wid=$1 AND id=$2 AND version=$3")
 .bind(wid).bind(&cid).bind(ver).bind(message).execute(self.connection()).await.map_err(db_error)?;
                        if p == "github" {
                            self.cancel_pending_auto_events_for_connector(&cid, now)
                                .await?;
                        }
                    }
                    if matches!(outcome, Outcome::Sent(_)) {
                        outcome = Outcome::Failed
                    }
                    json!({"error":message})
                }
            }
        };
        if let Some(message) = result["error"].as_str() {
            outcome = Outcome::Failed;
            if op == "test" {
                sqlx::query("UPDATE app.personal_connectors SET error=$4 WHERE wid=$1 AND id=$2 AND version=$3")
                    .bind(wid).bind(target).bind(version).bind(message).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        self.end_work(a, &result, outcome).await
    }
}
