use super::*;
use crate::{
    events::RequestHash,
    postgres::{Attempt, Outcome},
};
use std::time::Duration;

pub struct Auto<'a> {
    pub key: &'a VaultKey,
    pub runtime: &'a dyn Runtime<PgWrite>,
    pub reviewer: &'a dyn Reviewer<PgWrite>,
}
pub struct ReviewJob {
    pub prompt: Prompt,
    pub timeout: Duration,
    attempt: Uuid,
    review: Review,
    version: i64,
    started: i64,
    deadline: i64,
}
impl<M: Send> PgTx<M> {
    pub async fn approval_config(&mut self, key: &VaultKey) -> Result<Value> {
        let mut settings:Value=sqlx::query_scalar("SELECT jsonb_build_object('enabled',enabled,'version',version,'script',script,
            'selection',CASE WHEN coalesce(connection_id,'')<>'' AND coalesce(model,'')<>'' THEN jsonb_build_object('connectionId',connection_id,'model',model) END)
            FROM app.auto_approval_settings LEFT JOIN app.auto_approval_scripts USING(wid) WHERE wid=$1")
            .bind(self.context().wid()).fetch_optional(self.connection()).await.map_err(db_error)?
            .unwrap_or_else(||json!({"enabled":false,"version":0,"selection":null}));
        settings["script"] = if let Some(cipher) = settings["script"].as_str() {
            json!(std::str::from_utf8(&key.decrypt(cipher)?).map_err(|_| CoreError::Internal)?)
        } else {
            json!("")
        };
        settings["defaultScript"] = json!(DEFAULT_SCRIPT);
        Ok(settings)
    }
    pub async fn approval_history(&mut self, key: &VaultKey) -> Result<Vec<Value>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id,body FROM app.auto_approval_log WHERE wid=$1 ORDER BY id DESC LIMIT 100",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|(id, body)| {
                let mut value: Value = serde_json::from_slice(&key.decrypt(&body)?)
                    .map_err(|_| CoreError::Internal)?;
                if !value.is_object() {
                    return Err(CoreError::Internal);
                }
                value["id"] = json!(id);
                Ok(value)
            })
            .collect()
    }
    pub async fn approval_hint(
        &mut self,
        key: &VaultKey,
        source: &str,
        id: &str,
    ) -> Result<Option<String>> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT body FROM app.auto_approval_log WHERE wid=$1 AND source=$2 AND request_id=$3",
        )
        .bind(self.context().wid())
        .bind(source)
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(cipher) = row else { return Ok(None) };
        let v: Value =
            serde_json::from_slice(&key.decrypt(&cipher)?).map_err(|_| CoreError::Internal)?;
        Ok(v["reason"]
            .as_str()
            .filter(|_| v["decision"] == "ask")
            .map(str::to_owned))
    }
}
fn fingerprint(r: &Review, m: &Model) -> Result<RequestHash> {
    Ok(RequestHash::of(
        &serde_json::to_vec(&(r, m)).map_err(|_| CoreError::Internal)?,
    ))
}
impl PgWrite {
    // Protect settings version zero, the 12-item cap and per-workspace history trimming together.
    async fn auto_lock(&mut self) -> Result<()> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('approval:'||$1::uuid::text,0))",
        )
        .bind(self.context().wid())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    pub async fn save_approval_config(&mut self, auto: &Auto<'_>, input: &Value) -> Result<Value> {
        self.auto_lock().await?;
        let prior = self.approval_config(auto.key).await?;
        validate_settings(input, &prior)?;
        let selection = &input["selection"];
        let available = auto
            .reviewer
            .resolve(self, selection)
            .await?
            .is_some_and(|m| m.matches(selection));
        if (input["enabled"] == true || (!selection.is_null() && prior["selection"] != *selection))
            && !available
        {
            return Err(invalid("审批模型不可用"));
        }
        let script = input["script"]
            .as_str()
            .ok_or(CoreError::Invalid)?
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let script = script.trim();
        let wid = self.context().wid();
        let v = prior["version"].as_i64().ok_or(CoreError::Internal)? + 1;
        sqlx::query("INSERT INTO app.auto_approval_settings VALUES($1,$2,$3,$4,$5)
            ON CONFLICT(wid) DO UPDATE SET enabled=excluded.enabled,connection_id=excluded.connection_id,model=excluded.model,version=excluded.version")
            .bind(wid).bind(input["enabled"].as_bool()).bind(selection["connectionId"].as_str()).bind(selection["model"].as_str()).bind(v)
            .execute(self.connection()).await.map_err(db_error)?;
        if script.is_empty() || script == DEFAULT_SCRIPT {
            sqlx::query("DELETE FROM app.auto_approval_scripts WHERE wid=$1")
                .bind(wid)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.auto_approval_scripts VALUES($1,$2) ON CONFLICT(wid) DO UPDATE SET script=excluded.script")
                .bind(wid).bind(auto.key.encrypt(script.as_bytes())?).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("UPDATE app.approval_reviews SET deadline=0 WHERE wid=$1")
            .bind(wid)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        auto.runtime
            .audit(
                self,
                "auto-approval.settings",
                "personal",
                json!({"enabled":input["enabled"],"version":v}),
            )
            .await?;
        let mut settings = self.approval_config(auto.key).await?;
        settings["available"] = json!(available);
        self.notify_on_commit(REVIEW);
        Ok(settings)
    }
    async fn record_review(
        &mut self,
        key: &VaultKey,
        r: &Review,
        model: &str,
        version: i64,
        start: i64,
        result: &Verdict,
    ) -> Result<()> {
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        let mut body = json!({"decision":result.decision,"reason":result.reason,"source":r.source,"tool":excerpt(&r.tool,120),
            "summary":excerpt(&r.summary,360),"model":model,"version":version,"createdAt":start,"elapsedMs":now.saturating_sub(start).max(0)});
        // Inspect full values before clipping, so a token spanning the cutoff cannot leak a prefix.
        let masks = self.vault_masks(key).await?;
        for (field, text) in [("tool", &r.tool), ("summary", &r.summary)] {
            if masks.contains(text) {
                body[field] = json!("[敏感内容已省略]")
            }
        }
        let cipher = key.encrypt(body.to_string().as_bytes())?;
        sqlx::query(
            "INSERT INTO app.auto_approval_log(wid,source,request_id,created_at,body)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,source,request_id) DO NOTHING",
        )
        .bind(wid)
        .bind(&r.source)
        .bind(&r.id)
        .bind(start)
        .bind(cipher)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.auto_approval_log WHERE wid=$1 AND id IN (
            SELECT id FROM app.auto_approval_log WHERE wid=$1 ORDER BY id DESC OFFSET 100)",
        )
        .bind(wid)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("approvals.decided");
        Ok(())
    }

    /// Called in the original card transaction. Owner means other automatic reviewers must stand down.
    pub async fn queue_review(&mut self, auto: &Auto<'_>, r: &Review) -> Result<Gate> {
        self.auto_lock().await?;
        let config = self.approval_config(auto.key).await?;
        if config["enabled"] != true {
            return Ok(Gate::Pass);
        }
        let gate = r.gate();
        if matches!(gate, Gate::Pass | Gate::Owner) {
            return Ok(gate);
        }
        let Some(current) = auto.reviewer.current(self, &r.source, &r.id).await? else {
            return Ok(Gate::Owner);
        };
        if current != *r {
            return Ok(Gate::Owner);
        }
        let now = self.approval_now().await?;
        let wid = self.context().wid();
        let version = config["version"].as_i64().ok_or(CoreError::Internal)?;
        let model = auto
            .reviewer
            .resolve(self, &config["selection"])
            .await?
            .filter(|m| m.matches(&config["selection"]));
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.approval_reviews WHERE wid=$1 AND deadline>$2",
        )
        .bind(wid)
        .bind(now)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let reason = if model.is_none() {
            Some("审批模型不可用")
        } else if r.expires <= now + 1000 || active >= 12 {
            Some("审批时间不足或请求过多")
        } else if let Gate::Ask(reason) = gate {
            Some(reason)
        } else {
            None
        };
        if let Some(reason) = reason {
            self.record_review(
                auto.key,
                r,
                model.as_ref().map_or("", |m| m.model.as_str()),
                version,
                now,
                &Verdict::ask(reason),
            )
            .await?;
            return Ok(Gate::Ask(reason));
        }
        let model = model.ok_or(CoreError::Internal)?;
        let id = Uuid::new_v4().to_string();
        let digest = fingerprint(r, &model)?;
        let deadline = (now + 10000).min(r.expires - 1000);
        let inserted = sqlx::query(
            "INSERT INTO app.approval_reviews VALUES($1,$2,$3,$4,$5,$6,$7,$8)
            ON CONFLICT(wid,source,request_id) DO NOTHING",
        )
        .bind(wid)
        .bind(&id)
        .bind(&r.source)
        .bind(&r.id)
        .bind(digest.bytes().as_slice())
        .bind(version)
        .bind(now)
        .bind(deadline)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if inserted == 1 {
            self.enqueue(Effect {
                wid,
                key: EffectKey::new(REVIEW, &r.id, &r.source, 0)?,
                kind: REVIEW.into(),
                payload_ref: id,
                due_ms: now,
            })
            .await?;
            self.notify_on_commit(REVIEW);
        }
        Ok(Gate::Review)
    }
    pub async fn recover_reviews(&mut self, restart: bool) -> Result<()> {
        self.auto_lock().await?;
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        self.recover_effects().await?;
        // Recovery releases cards to their owners. A missing response must not trigger a second model request.
        sqlx::query("UPDATE app.auto_approval_usage SET status='unknown',finished_at=$2 WHERE wid=$1 AND status='running'
            AND ($3 OR created_at<=$2::bigint-15000)").bind(wid).bind(now).bind(restart).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.approval_reviews WHERE wid=$1 AND ($2 OR deadline<=$3)")
            .bind(wid)
            .bind(restart)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    async fn live_review(
        &mut self,
        auto: &Auto<'_>,
        ticket: &str,
    ) -> Result<Option<(Review, Model, Value, i64, i64)>> {
        let row: Option<(String, String, Vec<u8>, i64, i64, i64)> = sqlx::query_as(
            "SELECT source,request_id,digest,settings_version,created_at,deadline
            FROM app.approval_reviews WHERE wid=$1 AND id=$2 FOR UPDATE",
        )
        .bind(self.context().wid())
        .bind(ticket)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((src, id, expected, version, start, deadline)) = row else {
            return Ok(None);
        };
        let config = self.approval_config(auto.key).await?;
        if config["enabled"] != true || config["version"] != version {
            return Ok(None);
        }
        let Some(model) = auto.reviewer.resolve(self, &config["selection"]).await? else {
            return Ok(None);
        };
        let Some(review) = auto.reviewer.current(self, &src, &id).await? else {
            return Ok(None);
        };
        if !model.matches(&config["selection"])
            || review.gate() != Gate::Review
            || fingerprint(&review, &model)?.bytes().as_slice() != expected
        {
            return Ok(None);
        }
        if let Origin::Bot { hash, .. } = &review.origin {
            let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.approvals WHERE wid=$1 AND id=$2 AND status='pending'
                AND argument_hash=$3 AND expires_at>extract(epoch FROM clock_timestamp())*1000)")
                .bind(self.context().wid()).bind(&review.id).bind(hash).fetch_one(self.connection()).await.map_err(db_error)?;
            if !pending {
                return Ok(None);
            }
        }
        Ok(Some((review, model, config, start, deadline)))
    }
    pub async fn start_review(
        &mut self,
        auto: &Auto<'_>,
        attempt: &Attempt,
    ) -> Result<Option<ReviewJob>> {
        if attempt.kind != REVIEW {
            return Err(CoreError::Invalid);
        }
        self.auto_lock().await?;
        self.sending_for(attempt, Duration::from_secs(15)).await?;
        let id = &attempt.payload_ref;
        if let Some((r, m, config, start, deadline)) = self.live_review(auto, id).await? {
            let version = config["version"].as_i64().ok_or(CoreError::Internal)?;
            let script = config["script"].as_str().ok_or(CoreError::Internal)?;
            let masks = self.vault_masks(auto.key).await?;
            if let Some(prompt) = r.prompt(script, &m)
                && !masks.contains(&prompt.content)
                && !masks.contains(&prompt.instruction)
                && !masks.contains(&r.summary)
                && !masks.contains(r.detail.as_deref().unwrap_or(""))
            {
                let now = self.approval_now().await?;
                if now < deadline {
                    sqlx::query("INSERT INTO app.auto_approval_usage(wid,id,purpose,model,status,reserved_tokens,created_at)
                        VALUES($1,$2,'auto-approval',$3,'running',$4,$5)").bind(self.context().wid()).bind(id)
                        .bind(&m.model).bind(prompt.reserved).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    return Ok(Some(ReviewJob {
                        prompt,
                        timeout: Duration::from_millis((deadline - now) as u64),
                        attempt: attempt.attempt_id,
                        review: r,
                        version,
                        started: start,
                        deadline,
                    }));
                }
            }
            let expired = self.approval_now().await? >= deadline;
            self.record_review(
                auto.key,
                &r,
                &m.model,
                version,
                start,
                &Verdict::ask(if expired {
                    "审批时间不足或请求过多"
                } else {
                    "包含敏感信息"
                }),
            )
            .await?;
        }
        self.finish(attempt, Outcome::Failed).await?;
        self.release_review(id).await?;
        Ok(None)
    }
    async fn release_review(&mut self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM app.approval_reviews WHERE wid=$1 AND id=$2")
            .bind(self.context().wid())
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit("approvals.decided");
        Ok(())
    }
    /// Only after rolling back a local application failure. The model request itself
    /// has already left the process and may never be retried to obtain another verdict.
    pub async fn release_unconfirmed_review(
        &mut self,
        auto: &Auto<'_>,
        attempt: &Attempt,
        job: &ReviewJob,
    ) -> Result<()> {
        if job.attempt != attempt.attempt_id || attempt.kind != REVIEW {
            return Err(CoreError::Conflict);
        }
        self.auto_lock().await?;
        self.finish(attempt, Outcome::Unknown).await?;
        let now = self.approval_now().await?;
        sqlx::query("UPDATE app.auto_approval_usage SET status='unknown',finished_at=$3 WHERE wid=$1 AND id=$2 AND status='running'")
            .bind(self.context().wid()).bind(&attempt.payload_ref).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.record_review(
            auto.key,
            &job.review,
            &job.prompt.model.model,
            job.version,
            job.started,
            &Verdict::ask("未能确认审批结果"),
        )
        .await?;
        self.release_review(&attempt.payload_ref).await
    }
    pub async fn complete_review(
        &mut self,
        auto: &Auto<'_>,
        attempt: &Attempt,
        job: &ReviewJob,
        response: Option<&Completion>,
    ) -> Result<()> {
        if job.attempt != attempt.attempt_id || attempt.kind != REVIEW {
            return Err(CoreError::Conflict);
        }
        self.auto_lock().await?;
        let now = self.approval_now().await?;
        let id = &attempt.payload_ref;
        self.finish(
            attempt,
            if response.is_some() {
                Outcome::Sent(id)
            } else {
                Outcome::Unknown
            },
        )
        .await?;
        sqlx::query("UPDATE app.auto_approval_usage SET status=$3,finished_at=$4,input_tokens=$5,output_tokens=$6,cache_read=$7,cache_write=$8
            WHERE wid=$1 AND id=$2 AND status='running'")
            .bind(self.context().wid()).bind(id).bind(if response.is_some(){"succeeded"}else{"unknown"}).bind(now)
            .bind(response.map(|x|x.input)).bind(response.map(|x|x.output_tokens)).bind(response.map(|x|x.cache_read)).bind(response.map(|x|x.cache_write))
            .execute(self.connection()).await.map_err(db_error)?;
        let mut verdict = response
            .and_then(|r| Verdict::parse(&r.output))
            .unwrap_or_else(|| Verdict::ask("审批模型未返回有效结果"));
        if now >= job.deadline || response.is_none() {
            verdict = Verdict::ask("审批已取消或超时")
        } else if sensitive(&verdict.reason)
            || self.vault_masks(auto.key).await?.contains(&verdict.reason)
        {
            verdict = Verdict::ask("审批结果包含敏感信息")
        } else if self
            .live_review(auto, id)
            .await?
            .is_none_or(|(r, m, _, _, deadline)| {
                r != job.review || m != job.prompt.model || deadline != job.deadline
            })
        {
            verdict = Verdict::ask("请求或设置已变化")
        }
        if verdict.decision != "ask" && self.approval_now().await? >= job.deadline {
            verdict = Verdict::ask("审批已取消或超时")
        }
        if verdict.decision != "ask" {
            match &job.review.origin {
                Origin::Cli(_) => auto.reviewer.apply_cli(self, &job.review, &verdict).await?,
                Origin::Bot { hash, .. } => {
                    let d = Decision {
                        id: &job.review.id,
                        hash,
                        allow: verdict.decision == "allow",
                        remember: false,
                        discuss: false,
                        session: "desktop-owner",
                        via: Via::Automatic {
                            version: job.version,
                            reason: &verdict.reason,
                        },
                    };
                    self.decide_approval(auto.runtime, &d).await?;
                }
            }
        }
        self.record_review(
            auto.key,
            &job.review,
            &job.prompt.model.model,
            job.version,
            job.started,
            &verdict,
        )
        .await?;
        self.release_review(id).await
    }
}
