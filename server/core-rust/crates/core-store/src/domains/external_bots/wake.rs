use super::*;
use std::time::Duration;
pub(super) const FAILED: &str = "唤醒暂时失败，请稍后重试";
pub(super) const EXPIRED: &str = "唤醒已失效，请重新绑定";
pub(super) fn delay(n: i64) -> i64 {
    60000 << (n - 1).clamp(0, 4)
}
pub(super) fn due(row: &Value, now: i64) -> bool {
    let failures = row["wake_failures"].as_i64().unwrap_or_default();
    failures == 0 || now >= row["last_wake_at"].as_i64().unwrap_or_default() + delay(failures)
}
pub struct Dispatch {
    pub url: String,
    pub raw: String,
    pub key: String,
    pub bot: String,
    pub kind: String,
    pub(super) binding: String,
}
pub(super) fn binding(row: &Value, test: bool) -> String {
    sha(&json!([
        row["token_hash"],
        row["wake_url"],
        row["wake_secret_enc"],
        if test {
            &row["pending_secret_enc"]
        } else {
            &Value::Null
        },
        row["linked_device_id"]
    ])
    .to_string())
}
impl PgWrite {
    pub(super) async fn queue_wake(
        &mut self,
        key: &VaultKey,
        job: Dispatch,
        source: &str,
    ) -> Result<Response> {
        let now = self.external_now().await?;
        let wid = self.context().wid();
        let identity = EffectKey::new(WAKE, source, &job.bot, 0)?;
        let id = sha(identity.as_str());
        // The bounded response cache may have expired but a terminal outbox
        // identity still prevents replay of the original external action.
        if self.effect_state(&identity).await?.is_some() {
            let retained: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.external_wakes WHERE wid=$1 AND id=$2)",
            )
            .bind(wid)
            .bind(&id)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            return if retained {
                Ok(Response::Pending(id))
            } else {
                Err(CoreError::UnknownEffect)
            };
        }
        let envelope = key.encrypt_json(&(&job.url, &job.raw, &job.key))?;
        let n=sqlx::query("INSERT INTO app.external_wakes(wid,id,bot_id,kind,binding,envelope,created_at) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(wid,id) DO NOTHING")
 .bind(wid).bind(&id).bind(&job.bot).bind(&job.kind).bind(job.binding).bind(envelope).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 1 {
            self.enqueue(Effect {
                key: identity,
                wid,
                kind: WAKE.into(),
                payload_ref: id.clone(),
                due_ms: now,
            })
            .await?;
            self.notify_on_commit(WAKE);
        }
        Ok(Response::Pending(id))
    }
    pub(super) async fn test_external_wake(
        &mut self,
        svc: &Services<'_>,
        r: &Value,
        v: &Value,
    ) -> Result<Response> {
        let url = net::webhook(&v["url"])?;
        let enc = if v["secret"].is_string() && v["secret"] != "" {
            svc.key.encrypt(text(&v["secret"], 512)?)?
        } else {
            r["pending_secret_enc"]
                .as_str()
                .or_else(|| r["wake_secret_enc"].as_str())
                .ok_or_else(|| invalid("请先获取签名密钥"))?
                .to_string()
        };
        if !v["signatureHeader"].is_null()
            && v["signatureHeader"] != ""
            && v["signatureHeader"] != HEADER
        {
            return Err(invalid("签名 Header 无效"));
        }
        let bot = get(r, "bot_id")?;
        let ts = self.external_now().await?;
        let raw = serde_json::to_string(&Payload::Test { bot_id: bot, ts })
            .map_err(|_| CoreError::Internal)?;
        self.queue_wake(
            svc.key,
            Dispatch {
                bot: bot.into(),
                url,
                raw,
                key: enc,
                binding: binding(r, true),
                kind: "test".into(),
            },
            &self.context().request_id().to_string(),
        )
        .await
    }
    pub(super) async fn external_wake(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        source: &str,
        payload: &Payload<'_>,
        force: bool,
    ) -> Result<Response> {
        let r = self.ext_row(bot).await?.unwrap_or(Value::Null);
        if r["status"] != "active"
            || r["wake_status"] != "active"
            || !r["wake_url"].is_string()
            || !r["wake_secret_enc"].is_string()
        {
            return Ok(Response::Json(
                json!({"ok":false,"detail":if r["wake_status"]=="failed"{EXPIRED}else{"未配置唤醒 Webhook"}}),
            ));
        }
        if !force && !due(&r, self.external_now().await?) {
            return Ok(Response::Json(json!({"ok":false,"detail":FAILED})));
        }
        let raw = serde_json::to_string(payload).map_err(|_| CoreError::Internal)?;
        self.queue_wake(
            svc.key,
            Dispatch {
                bot: bot.into(),
                url: get(&r, "wake_url")?.into(),
                key: get(&r, "wake_secret_enc")?.into(),
                raw,
                binding: binding(&r, false),
                kind: if matches!(payload, Payload::Hold { .. }) {
                    "hold"
                } else {
                    "chat"
                }
                .into(),
            },
            source,
        )
        .await
    }
    pub(super) async fn external_task_wake(
        &mut self,
        svc: &Services<'_>,
        bot: &str,
        chat: &str,
    ) -> Result<()> {
        trusted(self.context())?;
        if !chat.starts_with("task:") {
            return Err(CoreError::Forbidden);
        }
        self.notify_on_commit(SIGNAL);
        self.external_wake(
            svc,
            bot,
            chat,
            &Payload::Chat {
                chat_id: chat,
                bot_id: bot,
                group_id: None,
                message_id: None,
                from_bot_id: None,
                from_bot_name: None,
                preview: Some("后台整理任务".into()),
            },
            false,
        )
        .await?;
        Ok(())
    }
    pub async fn relay_group_wake(&mut self, svc: &Services<'_>, a: &Attempt) -> Result<()> {
        self.relay_group_batch(svc, std::slice::from_ref(a)).await
    }
    pub async fn relay_group_batch(
        &mut self,
        svc: &Services<'_>,
        attempts: &[Attempt],
    ) -> Result<()> {
        self.relay_group_batch_until(svc, attempts, || false)
            .await
            .map(|_| ())
    }
    /// A stopped batch is entirely local. The caller must roll back its claims.
    pub async fn relay_group_batch_until(
        &mut self,
        svc: &Services<'_>,
        attempts: &[Attempt],
        stopping: impl Fn() -> bool,
    ) -> Result<bool> {
        let mut cache = None;
        for a in attempts {
            if stopping() {
                return Ok(false);
            }
            self.relay_one_group(svc, a, &mut cache).await?;
        }
        Ok(true)
    }
    async fn relay_one_group(
        &mut self,
        svc: &Services<'_>,
        a: &Attempt,
        cache: &mut Option<core_domain::domains::vault::Masks>,
    ) -> Result<()> {
        trusted(self.context())?;
        if a.kind != "groups.external" {
            return Err(CoreError::Forbidden);
        }
        self.sending(a).await?;
        let msg = match self
            .external_group_material_cached(&svc.group()?, &a.payload_ref, &a.key, cache)
            .await
        {
            Ok(s) => s,
            Err(CoreError::Forbidden | CoreError::NotFound) => {
                return self.finish(a, Outcome::Failed).await;
            }
            Err(e) => return Err(e),
        };
        let (bot, g): (String, String) = sqlx::query_as(
            "SELECT bot_id,group_id FROM app.group_deliveries WHERE wid=$1 AND id=$2",
        )
        .bind(self.context().wid())
        .bind(&a.payload_ref)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit(SIGNAL);
        self.external_wake(
            svc,
            &bot,
            &sha(a.key.as_str()),
            &Payload::Chat {
                chat_id: &format!("group:{g}"),
                bot_id: &bot,
                group_id: Some(&g),
                message_id: None,
                from_bot_id: None,
                from_bot_name: None,
                preview: Some(prefix(&msg, 400)),
            },
            false,
        )
        .await?;
        self.finish(a, Outcome::Sent(&a.payload_ref)).await
    }
    pub async fn external_dispatch(
        &mut self,
        svc: &Services<'_>,
        a: &Attempt,
    ) -> Result<Option<Dispatch>> {
        trusted(self.context())?;
        if a.kind != WAKE || sha(a.key.as_str()) != a.payload_ref {
            return Err(CoreError::Forbidden);
        }
        // Retirement takes the external bot before its wake. Read only
        // the resource ID first; re-read the envelope after pinning the bot.
        let target: Option<String> = sqlx::query_scalar(
            "SELECT bot_id FROM app.external_wakes WHERE wid=$1 AND id=$2 AND result IS NULL",
        )
        .bind(self.context().wid())
        .bind(&a.payload_ref)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(bot) = &target {
            self.ext_row(bot).await?;
        }
        let row:Option<(String,String,String,String,i64)>=sqlx::query_as("SELECT bot_id,kind,envelope,binding,created_at FROM app.external_wakes WHERE wid=$1 AND id=$2 AND envelope IS NOT NULL AND result IS NULL FOR UPDATE").bind(self.context().wid()).bind(&a.payload_ref).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((bot, kind, envelope, stamp, created)) = row else {
            self.sending(a).await?;
            self.finish(a, Outcome::Failed).await?;
            return Ok(None);
        };
        if target.as_deref() != Some(bot.as_str()) {
            return Err(CoreError::Busy);
        }
        let decoded = svc.key.decrypt(&envelope).and_then(|raw| {
            serde_json::from_str::<(String, String, String)>(&raw).map_err(|_| CoreError::Internal)
        });
        let Ok((url, raw, key)) = decoded else {
            return self.fail_bad_envelope(a).await;
        };
        if serde_json::from_str::<Value>(&raw).ok().is_none_or(|v| {
            !v.is_object()
                || (kind == "hold" && (!v["deviceId"].is_string() || !v["leaseId"].is_string()))
        }) {
            return self.fail_bad_envelope(a).await;
        }
        let job = Dispatch {
            url,
            raw,
            key,
            bot,
            kind,
            binding: stamp,
        };
        let now = self.external_now().await?;
        if now - created > if job.kind == "test" { 30000 } else { 60000 }
            || !self
                .valid_external_dispatch(svc, &job, &a.payload_ref)
                .await?
        {
            self.sending(a).await?;
            self.finish(a, Outcome::Failed).await?;
            self.stale_result(&job, a).await?;
            return Ok(None);
        }
        Ok(Some(job))
    }
    async fn fail_bad_envelope(&mut self, a: &Attempt) -> Result<Option<Dispatch>> {
        self.sending(a).await?;
        self.finish(a, Outcome::Failed).await?;
        self.clear_unsent_hold(&a.payload_ref).await?;
        self.store_wake_result(
            &a.payload_ref,
            &json!({"ok":false,"detail":FAILED,"error":{"status":400,"message":"请求失败"}}),
        )
        .await?;
        Ok(None)
    }
    async fn clear_unsent_hold(&mut self, id: &str) -> Result<bool> {
        let cancelled:Option<bool>=sqlx::query_scalar("UPDATE app.external_holds SET state=state||jsonb_build_object('pending',NULL,'issued',NULL,'unknown',false,'renewing',false)
            WHERE wid=$1 AND state->>'receipt'=$2 RETURNING coalesce(state->>'release'='true',false)")
            .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(cancelled == Some(true))
    }
    async fn stale_result(&mut self, job: &Dispatch, a: &Attempt) -> Result<()> {
        let cancelled = job.kind == "hold" && self.clear_unsent_hold(&a.payload_ref).await?;
        let value = if cancelled {
            json!({"ok":false,"detail":"唤醒已取消","online":false})
        } else if job.kind == "fetch" {
            json!({"error":{"status":403,"message":"无权访问"}})
        } else {
            json!({"stale":true})
        };
        self.store_wake_result(&a.payload_ref, &value).await
    }
    async fn valid_external_dispatch(
        &mut self,
        svc: &Services<'_>,
        job: &Dispatch,
        id: &str,
    ) -> Result<bool> {
        let Some(row) = self.ext_row(&job.bot).await? else {
            return Ok(false);
        };
        if row["status"] != "active"
            || binding(&row, job.kind == "test") != job.binding
            || (!matches!(job.kind.as_str(), "test" | "fetch") && row["wake_status"] != "active")
        {
            return Ok(false);
        }
        let v: Value = serde_json::from_str(&job.raw).map_err(|_| CoreError::Internal)?;
        if job.kind == "fetch" {
            return Ok(true);
        }
        if job.kind == "hold" {
            return self.hold_live(&job.bot, &v).await;
        }
        if let Some(task) = v["chatId"].as_str().and_then(|s| s.strip_prefix("task:")) {
            return Ok(self.organizer_unread(&job.bot).await?.as_deref() == Some(task));
        }
        if let Some(group) = v["groupId"].as_str() {
            let keys:Vec<(String,String,i64)>=sqlx::query_as("SELECT o.effect_key,d.id,d.attempt FROM app.outbox o JOIN app.group_deliveries d ON (o.wid,o.payload_ref)=(d.wid,d.id)
 JOIN app.group_messages m ON (m.wid,m.group_id,m.id)=(d.wid,d.group_id,d.message_id)
 JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
 JOIN app.group_members b ON (b.wid,b.bot_id,b.group_id)=(d.wid,d.bot_id,d.group_id)
 LEFT JOIN app.external_bot_group_cursors c ON (c.wid,c.bot_id,c.group_id)=(d.wid,d.bot_id,d.group_id)
 JOIN app.group_roots r ON (r.wid,r.id)=(d.wid,d.root_id)
 WHERE o.kind='groups.external' AND o.wid=$1 AND d.group_id=$2 AND d.bot_id=$3 AND d.status='running' AND d.external_unread=1 AND g.archived=0 AND r.stopped=0 AND m.deleted_at IS NULL AND m.seq>coalesce(c.joined_seq,0)
 AND o.state='sent'").bind(self.context().wid()).bind(group).bind(&job.bot).fetch_all(self.connection()).await.map_err(db_error)?;
            for (key, delivery, attempt) in keys {
                let live = EffectKey::new(
                    "groups.external",
                    &format!("{delivery}:{attempt}"),
                    &job.bot,
                    0,
                )?;
                if key == live.as_str()
                    && sha(EffectKey::new(WAKE, &sha(&key), &job.bot, 0)?.as_str()) == id
                {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Some(message) = v["messageId"].as_str() {
            return Ok(svc.port.visible(self, &job.bot, message).await?.is_some());
        }
        Ok(true)
    }
    /// Only the worker that still owns this exact attempt can attest
    /// that it has not invoked the transport. Never release unknown work.
    pub async fn release_unsent_external(&mut self, a: &Attempt, sending: bool) -> Result<()> {
        trusted(self.context())?;
        if a.kind != WAKE || sha(a.key.as_str()) != a.payload_ref {
            return Err(CoreError::Forbidden);
        }
        let count = sqlx::query(
            "UPDATE app.outbox SET state='ready',attempt_id=NULL,claim_epoch=NULL,claim_until=NULL
             WHERE wid=$1 AND kind=$2 AND effect_key=$3 AND attempt_id=$4 AND claim_epoch=$5 AND state=$6"
        ).bind(self.context().wid()).bind(WAKE).bind(a.key.as_str()).bind(a.attempt_id)
        .bind(self.fence().epoch() as i64).bind(if sending {"sending"} else {"claimed"})
        .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        (count == 1).then_some(()).ok_or(CoreError::StaleFence)
    }
    pub async fn sending_external(
        &mut self,
        svc: &Services<'_>,
        a: &Attempt,
        job: &Dispatch,
    ) -> Result<bool> {
        trusted(self.context())?;
        self.sending_for(
            a,
            Duration::from_secs(if job.kind == "fetch" { 40 } else { 15 }),
        )
        .await?;
        if !self
            .valid_external_dispatch(svc, job, &a.payload_ref)
            .await?
        {
            self.finish(a, Outcome::Failed).await?;
            self.stale_result(job, a).await?;
            return Ok(false);
        }
        Ok(true)
    }
    pub(super) async fn store_wake_result(&mut self, id: &str, result: &Value) -> Result<()> {
        sqlx::query("UPDATE app.external_wakes SET result=$3,envelope=NULL WHERE wid=$1 AND id=$2 AND result IS NULL").bind(self.context().wid()).bind(id).bind(result).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("external.result");
        Ok(())
    }
    pub async fn finish_external(
        &mut self,
        a: &Attempt,
        job: &Dispatch,
        status: Option<u16>,
    ) -> Result<()> {
        trusted(self.context())?;
        let now = self.external_now().await?;
        let wid = self.context().wid();
        let ok = status.is_some_and(|s| (200..300).contains(&s));
        let permanent = matches!(status, Some(401 | 404 | 410));
        self.finish(
            a,
            if ok {
                Outcome::Sent(&a.payload_ref)
            } else if status.is_none() {
                Outcome::Unknown
            } else {
                Outcome::Failed
            },
        )
        .await?;
        let r = self.ext_row(&job.bot).await?.unwrap_or(Value::Null);
        if r["status"] != "active" || binding(&r, job.kind == "test") != job.binding {
            return self
                .store_wake_result(&a.payload_ref, &json!({"stale":true}))
                .await;
        }
        let detail = if ok {
            "已发送"
        } else if permanent {
            EXPIRED
        } else {
            FAILED
        };
        let result = if job.kind == "test" {
            if ok {
                sqlx::query("UPDATE app.external_bots SET wake_url=$3,wake_secret_enc=$4,pending_secret_enc=NULL,wake_status='active',wake_error=NULL,wake_failures=0,updated_at=$5 WHERE wid=$1 AND bot_id=$2")
 .bind(wid).bind(&job.bot).bind(&job.url).bind(&job.key).bind(now).execute(self.connection()).await.map_err(db_error)?;
            }
            json!({"ok":ok,"wakeStatus":if ok{json!("active")}else{r["wake_status"].clone()},"test":{"ok":ok,"permanent":permanent,"detail":detail}})
        } else {
            sqlx::query("UPDATE app.external_bots SET wake_status=$3,wake_error=$4,wake_failures=CASE WHEN $5 THEN 0 ELSE wake_failures+1 END,last_wake_at=$6,updated_at=$6 WHERE wid=$1 AND bot_id=$2 AND wake_status='active'")
 .bind(wid).bind(&job.bot).bind(if permanent{"failed"}else{"active"}).bind((!ok).then_some(detail)).bind(ok).bind(now).execute(self.connection()).await.map_err(db_error)?;
            if job.kind == "hold" {
                self.finish_hold(job, now, status).await?
            }
            json!({"ok":ok,"detail":detail})
        };
        if status.is_none() {
            return self
                .store_wake_result(&a.payload_ref, &json!({"unknown":true}))
                .await;
        }
        self.store_wake_result(&a.payload_ref, &result).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn bound_hold_result(&mut self, ticket: &str) -> Result<Option<Value>> {
        trusted(self.context())?;
        sqlx::query_scalar(
            "SELECT result FROM app.external_wakes
            WHERE wid=app.current_wid() AND id=$1 AND kind='hold'",
        )
        .bind(ticket)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn wake_result(
        &mut self,
        receipt: &str,
        auth: Option<&str>,
    ) -> Result<Option<Value>> {
        let bot = if let Some(hash) = auth {
            Some(actor(&self.verify_external(hash, false, true).await?)?.id)
        } else {
            owner(self, "无权唤醒设备")?;
            None
        };
        let value:Option<Value>=sqlx::query_scalar("SELECT result FROM app.external_wakes WHERE wid=$1 AND id=$2 AND ($3::text IS NULL OR bot_id=$3 OR kind='hold')").bind(self.context().wid()).bind(receipt).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if value.as_ref().is_some_and(|v| v["unknown"] == true) {
            return Err(CoreError::UnknownEffect);
        }
        if value.as_ref().is_some_and(|v| v["stale"] == true) {
            return Err(error(409, "唤醒配置已变化"));
        }
        Ok(value)
    }
}
