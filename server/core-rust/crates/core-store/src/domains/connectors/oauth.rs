use super::*;
use work::Intent;
impl PgWrite {
    pub(super) async fn connector_begin(
        &mut self,
        svc: &Services<'_>,
        v: &Value,
        session: (String, i64),
        now: i64,
    ) -> Result<Answer> {
        let p = v["provider"]
            .as_str()
            .filter(|p| matches!(*p, "gmail" | "github"))
            .ok_or_else(|| invalid("不支持此连接器"))?;
        if p == "gmail" && svc.config.google.is_none() {
            return Err(invalid("服务端尚未配置 Google 登录"));
        }
        let wid = self.context().wid();
        let target = v["id"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let mut version = None;
        if let Some(id) = target {
            let current = self.connector(id).await?;
            if current["provider"] != p || v["version"] != current["version"] {
                return Err(invalid(CHANGED));
            }
            version = Some(num(&current, "version")?)
        }
        self.prune_oauth(svc.port, now).await?;
        let cancelled:Vec<Option<String>>=sqlx::query_scalar("UPDATE app.connector_oauth SET status='cancelled',verifier=NULL,device=NULL WHERE wid=$1 AND session_id=$2 AND provider=$3 AND target IS NOT DISTINCT FROM $4 AND status IN ('pending','exchanging') RETURNING state_hash")
 .bind(wid).bind(&session.0).bind(p).bind(target).fetch_all(self.connection()).await.map_err(db_error)?;
        for s in cancelled.iter().flatten() {
            svc.port.route(self, RouteChange::Consumed(s)).await?
        }
        if sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.connector_oauth WHERE wid=$1 AND status IN ('pending','exchanging')")
            .bind(wid)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
            >= 20
        {
            return Err(invalid("连接请求过多，请稍后重试"));
        }
        let device = p == "github" && svc.config.github.is_none();
        let id = id();
        let state = core_domain::site::account::try_routed(random()?)?;
        let hash = sha(&state);
        let verifier = random()?;
        let expires = now + 600000;
        let uri = if device {
            String::new()
        } else {
            redirect(svc.config, p)?
        };
        sqlx::query("INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,state_hash,verifier,redirect,target,target_version,expires_at,status)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'pending')")
 .bind(wid).bind(&id).bind(&session.0).bind(session.1).bind(p).bind((!device).then_some(&hash)).bind(svc.key.encrypt(&verifier)?).bind(&uri).bind(target).bind(version).bind(expires).execute(self.connection()).await.map_err(db_error)?;
        if device {
            return self
                .queue_connector(svc, Intent::oauth("device_begin", p, &id, &json!({})), now)
                .await
                .map(Answer::Pending);
        }
        svc.port
            .route(
                self,
                RouteChange::State {
                    hash: &hash,
                    session: &session.0,
                    expires,
                },
            )
            .await?;
        Ok(Answer::Done(
            json!({"id":id,"expiresAt":expires,"authorizationUrl":authorization(svc.config,p,&state,&verifier,&uri)?}),
        ))
    }
    pub(super) async fn prune_oauth(&mut self, port: &Port, now: i64) -> Result<bool> {
        if self.batch_full() {
            return Ok(true);
        }
        let wid = self.context().wid();
        let mut page = self.workflow_page("connectors.expiry").await?;
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT expires_at,id FROM app.connector_oauth WHERE wid=$1 AND expires_at<=$2 AND
             ($3::bigint IS NULL OR (expires_at,id)>($3,$4)) ORDER BY expires_at,id LIMIT 32",
        )
        .bind(wid)
        .bind(now)
        .bind(page.after[0].as_i64())
        .bind(page.after[1].as_str())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let full = rows.len() == 32;
        for (expires, id) in rows {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result =
                async {
                    let hash:Option<String>=sqlx::query_scalar(
                    "DELETE FROM app.connector_oauth WHERE wid=$1 AND id=$2 RETURNING state_hash")
                    .bind(wid).bind(&id).fetch_one(self.connection()).await.map_err(db_error)?;
                    if let Some(hash) = hash {
                        port.route(self, RouteChange::Consumed(&hash)).await?;
                    }
                    Ok(())
                }
                .await;
            let item = self.finish_maintenance(result).await?;
            page.advance(json!([expires, id]), &item);
        }
        page.finish(self, full).await
    }
    pub async fn cancel_connector_session(
        &mut self,
        port: &dyn Runtime<PgWrite, PgRead>,
        session: &str,
    ) -> Result<()> {
        if !matches!(self.context().principal(), Principal::Job(_))
            && owner(self.context())?.id != session
        {
            return Err(CoreError::Forbidden);
        }
        let hashes:Vec<Option<String>>=sqlx::query_scalar("UPDATE app.connector_oauth SET status='cancelled',verifier=NULL,device=NULL WHERE wid=$1 AND session_id=$2 AND status IN ('pending','exchanging') RETURNING state_hash")
 .bind(self.context().wid()).bind(session).fetch_all(self.connection()).await.map_err(db_error)?;
        for hash in hashes.iter().flatten() {
            port.route(self, RouteChange::Consumed(hash)).await?
        }
        Ok(())
    }
    pub(super) async fn connector_cancel(
        &mut self,
        svc: &Services<'_>,
        id: &str,
        session: (String, i64),
        now: i64,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let hash:Option<String>=sqlx::query_scalar("SELECT state_hash FROM app.connector_oauth WHERE wid=$1 AND id=$2 AND expires_at>$3 AND session_id=$4 AND session_version=$5 FOR UPDATE")
            .bind(wid).bind(id).bind(now).bind(&session.0).bind(session.1).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(STALE))?;
        if let Some(hash) = hash {
            svc.port.route(self, RouteChange::Consumed(&hash)).await?
        }
        self.close_unknown_work(svc, id, None).await?;
        sqlx::query("UPDATE app.connector_oauth SET status='cancelled',verifier=NULL,device=NULL,state_hash=NULL WHERE wid=$1 AND id=$2 AND status IN ('pending','exchanging')").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
        Ok(json!({"ok":true}))
    }
}
impl PgRead {
    pub async fn connector_status(&mut self, svc: &Services<'_>, input: &Value) -> Result<Value> {
        let session = subject(self)?;
        if !svc.port.session(self, &session.0, session.1).await? {
            return Err(CoreError::Unauthorized);
        }
        let id = text(&input["id"], 100)?;
        let v:Value=sqlx::query_scalar("SELECT jsonb_build_object('expires_at',expires_at,'status',status,'error',error,'connector_id',connector_id,'device',device)
            FROM app.connector_oauth WHERE wid=$1 AND id=$2 AND expires_at>$3 AND session_id=$4 AND session_version=$5")
            .bind(self.context().wid()).bind(id).bind(self.connector_now().await?).bind(&session.0).bind(session.1).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(STALE))?;
        let mut out = json!({"id":id,"expiresAt":v["expires_at"],"status":v["status"]});
        if !v["error"].is_null() {
            out["error"] = v["error"].clone()
        }
        if !v["connector_id"].is_null() {
            out["connectorId"] = v["connector_id"].clone()
        }
        if let Some(d) = v["device"].as_str() {
            let device: Value =
                serde_json::from_str(&svc.key.decrypt(d)?).map_err(|_| CoreError::Internal)?;
            out["userCode"] = device["userCode"].clone();
            out["verificationUri"] = device["verificationUri"].clone()
        }
        Ok(out)
    }
}
impl PgWrite {
    pub async fn connector_callback(
        &mut self,
        svc: &Services<'_>,
        verified: &SessionVerification,
        p: &str,
        query: &[(String, String)],
    ) -> Result<Option<String>> {
        if !matches!(self.context().principal(),Principal::Callback(kind) if kind==&format!("oauth.{p}"))
        {
            return Err(CoreError::Forbidden);
        }
        let now = self.connector_now().await?;
        let wid = self.context().wid();
        let one = |name: &str| {
            let mut iter = query.iter().filter(|(k, _)| k == name);
            let s = &iter.next()?.1;
            iter.next().is_none().then_some(s)
        };
        let Some(digest) = verification::callback_digest(query) else {
            return Ok(None);
        };
        let Some(r)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(o) FROM app.connector_oauth o WHERE wid=$1 AND state_hash=$2 AND provider=$3 AND expires_at>$4 AND status='pending' AND device IS NULL FOR UPDATE").bind(wid).bind(&digest).bind(p).bind(now).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(None)};
        let id = get(&r, "id")?;
        svc.port.route(self, RouteChange::Consumed(&digest)).await?;
        let code = one("code")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && s.len() <= 8192);
        let message = if !verified.allows(wid, get(&r, "session_id")?, num(&r, "session_version")?)
            || !svc
                .port
                .session(self, get(&r, "session_id")?, num(&r, "session_version")?)
                .await?
        {
            Some("登录已失效")
        } else if query.iter().any(|(k, _)| k == "error") {
            Some(if p == "github" {
                "GitHub 授权未完成，请重试"
            } else {
                "Google 授权未完成，请重试"
            })
        } else if code.is_none() {
            Some(if p == "github" {
                "GitHub 授权码无效，请重试"
            } else {
                "Google 授权码无效，请重试"
            })
        } else {
            None
        };
        sqlx::query("UPDATE app.connector_oauth SET status=$3,verifier=NULL,error=$4,state_hash=NULL WHERE wid=$1 AND id=$2").bind(wid).bind(id).bind(if message.is_some(){"error"}else{"exchanging"}).bind(message).execute(self.connection()).await.map_err(db_error)?;
        if message.is_some() {
            return Ok(None);
        }
        let verifier = svc.key.decrypt(get(&r, "verifier")?)?;
        let args = json!({"code":code,"verifier":verifier.as_str(),"redirect":r["redirect"]});
        self.queue_connector(svc, Intent::oauth("exchange", p, id, &args), now)
            .await
            .map(Some)
    }
    pub(super) async fn close_unknown_connectors(&mut self) -> Result<bool> {
        let wid = self.context().wid();
        // Never infer upstream refusal from a timeout, abandoned send or lost commit.
        // In particular, an unknown refresh releases single-flight without touching credentials.
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("connectors.unknown").await?;
        let rows:Vec<(i64,String)>=sqlx::query_as("SELECT w.created_at,w.id FROM app.connector_work w
            WHERE w.wid=$1 AND w.result IS NULL AND EXISTS(
                SELECT FROM app.outbox o WHERE o.wid=$1 AND o.kind='connectors.work' AND o.payload_ref=w.id AND o.state='unknown')
            AND ($2::bigint IS NULL OR (w.created_at,w.id)>($2,$3)) ORDER BY w.created_at,w.id LIMIT 32")
            .bind(wid).bind(page.after[0].as_i64()).bind(page.after[1].as_str()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = rows.len() == 32;
        for (at, id) in rows {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result=async {
                let github:Option<Value>=sqlx::query_scalar(r#"UPDATE app.connector_work SET material=NULL,result='{"unknown":true}'
                    WHERE wid=$1 AND id=$2 AND result IS NULL RETURNING CASE WHEN operation='refresh' AND provider='github'
                    THEN jsonb_build_object('target',target,'version',version,'stamp',stamp) END"#)
                    .bind(wid).bind(&id).fetch_one(self.connection()).await.map_err(db_error)?;
                if let Some(r)=github{
                    self.warn_github_refresh(get(&r,"target")?,num(&r,"version")?,get(&r,"stamp")?).await?;
                }
                self.notify_on_commit("connector.result");
                Ok(())
            }.await;
            let item = self.finish_maintenance(result).await?;
            page.advance(json!([at, id]), &item);
        }
        page.finish(self, full).await
    }
    pub(super) async fn fail_unknown_oauth(&mut self) -> Result<bool> {
        let wid = self.context().wid();
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("connectors.unknown-oauth").await?;
        let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM app.connector_oauth WHERE wid=$1 AND status IN ('pending','exchanging')
            AND ($2::text IS NULL OR id>$2) AND EXISTS(SELECT FROM app.connector_work w
                WHERE w.wid=$1 AND w.target=connector_oauth.id AND w.operation IN ('device_begin','device_poll','exchange') AND w.result->>'unknown'='true')
            ORDER BY id LIMIT 32")
            .bind(wid).bind(page.after.as_str()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = ids.len() == 32;
        for id in ids {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result=sqlx::query("UPDATE app.connector_oauth SET status='error',error='连接结果未确认，请重新连接',verifier=NULL,device=NULL
                WHERE wid=$1 AND id=$2 AND status IN ('pending','exchanging')")
                .bind(wid).bind(&id).execute(self.connection()).await.map_err(db_error);
            let item = self.finish_maintenance(result).await?;
            page.advance(Value::String(id), &item);
        }
        page.finish(self, full).await
    }
    pub(super) async fn close_abandoned_oauth(
        &mut self,
        svc: &Services<'_>,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        // One-time codes cannot be replayed. Once an attempt is cancelled,
        // superseded, or expired, discard its local wait and keep the audit trail.
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("connectors.abandoned").await?;
        let abandoned:Vec<String>=sqlx::query_scalar("SELECT DISTINCT w.target FROM app.connector_work w
            WHERE w.wid=$1 AND w.result->>'unknown'='true' AND w.operation IN ('exchange','device_begin','device_poll')
            AND NOT EXISTS(SELECT FROM app.connector_oauth o WHERE o.wid=w.wid AND o.id=w.target
                AND o.status IN ('pending','exchanging','error') AND o.expires_at>$2) AND ($3::text IS NULL OR w.target>$3) ORDER BY w.target LIMIT 16")
            .bind(wid).bind(now).bind(page.after.as_str()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = abandoned.len() == 16;
        for id in abandoned {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result = self.close_unknown_work(svc, &id, None).await;
            let item = self.finish_maintenance(result).await?;
            page.advance(Value::String(id), &item);
        }
        page.finish(self, full).await
    }
    pub(super) async fn poll_connector_devices(
        &mut self,
        svc: &Services<'_>,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("connectors.device").await?;
        let devices:Vec<(String,String,i64)>=sqlx::query_as("SELECT id,device,poll_after FROM app.connector_oauth WHERE wid=$1 AND status='pending' AND device IS NOT NULL AND poll_after<=$2 AND expires_at>$2
            AND ($3::bigint IS NULL OR (poll_after,id)>($3,$4)) ORDER BY poll_after,id LIMIT 20")
            .bind(wid).bind(now).bind(page.after[0].as_i64()).bind(page.after[1].as_str()).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = devices.len() == 20;
        for (id, d, due) in devices {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result = async {
                let device:Value = serde_json::from_str(&svc.key.decrypt(&d)?).map_err(|_|CoreError::Internal)?;
                sqlx::query("UPDATE app.connector_oauth SET status='exchanging',poll_after=NULL WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(&id).execute(self.connection()).await.map_err(db_error)?;
                self.queue_connector(svc,Intent::oauth("device_poll","github",&id,&device),now).await
            }.await;
            let item = self.finish_workflow_item(result).await?;
            page.advance(json!([due, id]), &item);
            if item.failed() {
                self.oauth_error(&id, STALE).await?;
            }
        }
        page.finish(self, full).await
    }
    pub(super) async fn save_authorization(
        &mut self,
        svc: &Services<'_>,
        r: &Value,
        answer: &Value,
        now: i64,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let id = get(r, "target")?;
        let p = get(r, "provider")?;
        let old: Value = sqlx::query_scalar(
            "SELECT to_jsonb(o) FROM app.connector_oauth o WHERE wid=$1 AND id=$2 FOR UPDATE",
        )
        .bind(wid)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if r["operation"] == "device_begin" {
            let expires = num(&old, "expires_at")?.min(num(answer, "expiresAt")?);
            let interval = num(answer, "intervalMs")?;
            sqlx::query("UPDATE app.connector_oauth SET device=$3,interval_ms=$4,poll_after=$5,expires_at=$6,verifier=NULL WHERE wid=$1 AND id=$2")
 .bind(wid).bind(id).bind(svc.key.encrypt_json(answer)?).bind(interval).bind(now+interval).bind(expires).execute(self.connection()).await.map_err(db_error)?;
            self.notify_on_commit(TICK);
            return Ok(
                json!({"id":id,"expiresAt":expires,"userCode":answer["userCode"],"verificationUri":answer["verificationUri"]}),
            );
        }
        if answer["pending"] == true {
            let delay = (num(&old, "interval_ms")? + if answer["slow"] == true { 5000 } else { 0 })
                .min(30000);
            sqlx::query("UPDATE app.connector_oauth SET status='pending',interval_ms=$3,poll_after=$4 WHERE wid=$1 AND id=$2").bind(wid).bind(id).bind(delay).bind(now+delay).execute(self.connection()).await.map_err(db_error)?;
            self.notify_on_commit(TICK);
            return Ok(json!({"pending":true}));
        }
        let account = get(answer, "account")?;
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND operation='revoke' AND provider=$2 AND revoke_account=lower($3) AND result IS NULL)").bind(wid).bind(p).bind(account).fetch_one(self.connection()).await.map_err(db_error)?{
            return self.oauth_error(id,"正在断开该账号，请稍后重新连接").await
        }
        let cid = old["target"].as_str().map_or_else(super::id, str::to_owned);
        let clash:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.personal_connectors WHERE wid=$1 AND id<>$2 AND provider=$3 AND lower(account)=lower($4))").bind(wid).bind(&cid).bind(p).bind(account).fetch_one(self.connection()).await.map_err(db_error)?;
        if clash {
            return self
                .oauth_error(
                    id,
                    if p == "github" {
                        "此账号已连接，请在已有连接中重新授权"
                    } else {
                        "此邮箱已连接，请在已有连接中重新授权"
                    },
                )
                .await;
        }
        if old["target"].is_string()
            && self.connector(&cid).await?["account"]
                .as_str()
                .is_some_and(|s| !s.eq_ignore_ascii_case(account))
        {
            return self
                .oauth_error(
                    id,
                    if p == "github" {
                        "请选择原账号重新授权，其他账号请添加为新连接"
                    } else {
                        "请选择原邮箱重新授权，其他邮箱请添加为新连接"
                    },
                )
                .await;
        }
        // The owner completed a new authorization for this exact account.
        let revoked: Vec<String> = sqlx::query_scalar(
            "SELECT target FROM app.connector_work WHERE wid=$1 AND provider=$2 AND
            revoke_account=lower($3) AND operation='revoke' AND result->>'unknown'='true' LIMIT 16",
        )
        .bind(wid)
        .bind(p)
        .bind(account)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for target in revoked {
            self.close_unknown_work(svc, &target, Some("revoke"))
                .await?;
        }
        let credential = svc.key.encrypt_json(&answer["credential"])?;
        let n=sqlx::query("INSERT INTO app.personal_connectors AS c(wid,id,name,provider,account,url,transport,credential,tools_json,checked_at,created_at) VALUES($1,$2,$3,$4,$5,$6,'http',$7,$8,$9,$9)
 ON CONFLICT(wid,id) DO UPDATE SET credential=$7,account=$5,tools_json=$8,checked_at=$9,version=c.version+1,error=NULL WHERE c.version=$10 AND c.provider=$4")
 .bind(wid).bind(&cid).bind(if p=="gmail"{"Gmail"}else{"GitHub"}).bind(p).bind(account).bind(if p=="gmail"{GMAIL}else{GITHUB}).bind(credential).bind(tools(p)?.to_string()).bind(now).bind(old["target_version"].as_i64()).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return self.oauth_error(id, CHANGED).await;
        }
        if p == "github" {
            self.cancel_pending_auto_events_for_connector(&cid, now)
                .await?;
        }
        sqlx::query("UPDATE app.connector_oauth SET status='connected',connector_id=$3,verifier=NULL,state_hash=NULL,device=NULL WHERE wid=$1 AND id=$2").bind(wid).bind(id).bind(&cid).execute(self.connection()).await.map_err(db_error)?;
        svc.port.audit(self, "connector.connect", &cid).await?;
        Ok(json!({"ok":true}))
    }
    pub(super) async fn oauth_error(&mut self, id: &str, message: &str) -> Result<Value> {
        sqlx::query("UPDATE app.connector_oauth SET status='error',verifier=NULL,error=$3,device=NULL WHERE wid=$1 AND id=$2 AND status IN ('pending','exchanging')").bind(self.context().wid()).bind(id).bind(message).execute(self.connection()).await.map_err(db_error)?;
        Ok(json!({"error":message}))
    }
}

impl PgWrite {
    pub async fn next_connector_tick(&mut self) -> Result<u64> {
        job(self)?;
        let oauth_delay: Option<i64> = sqlx::query_scalar(
            "SELECT min(poll_after)-floor(extract(epoch FROM clock_timestamp())*1000)::bigint
             FROM app.connector_oauth WHERE wid=$1 AND status='pending'",
        )
        .bind(self.context().wid())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let auto_delay = self.next_auto_event_delay().await?;
        let delay = match (oauth_delay, auto_delay) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => 15000,
        };
        Ok(delay.clamp(1, 15000) as u64)
    }
}
