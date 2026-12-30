use super::*;
use crate::domains::vault::PreparedMasks;
use crate::{
    events::RequestHash,
    postgres::{
        Attempt, Outcome,
        capacity::{Budget, CapacityResult, retry_capacity},
        registration::{Registration, sealed},
    },
};
use core_domain::domains::vault::Masks;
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
    pub review: Review,
    pub revoked: bool,
    version: i64,
    started: i64,
    deadline: i64,
}
/// Database-only decision ports. The completion client stays in the service.
/// Recheck the card, deadline and vault under the same lock on every attempt.
pub struct ReviewResult<'a> {
    pub auto: &'a Auto<'a>,
    pub attempt: &'a Attempt,
    pub job: &'a ReviewJob,
    pub response: Option<&'a Completion>,
    pub prepared: Option<&'a PreparedMasks>,
}
impl sealed::Sealed for ReviewResult<'_> {}
impl Registration for ReviewResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.complete_prepared_review(
            self.auto,
            self.attempt,
            self.job,
            self.response,
            self.prepared,
        )
        .await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn approval_config(&mut self, key: &VaultKey) -> Result<Value> {
        let mut settings:Value=sqlx::query_scalar("SELECT jsonb_build_object('enabled',enabled,'version',version,'script',script,
            'selection',CASE WHEN coalesce(connection_id,'')<>'' AND coalesce(model,'')<>'' THEN jsonb_build_object('connectionId',connection_id,'model',model) END)
            FROM app.auto_approval_settings LEFT JOIN app.auto_approval_scripts USING(wid) WHERE wid=$1")
            .bind(self.context().wid()).fetch_optional(self.connection()).await.map_err(db_error)?
            .unwrap_or_else(||json!({"enabled":false,"version":0,"selection":null}));
        settings["script"] = if let Some(cipher) = settings["script"].as_str() {
            json!(key.decrypt(cipher)?.as_str())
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
                let mut value: Value =
                    serde_json::from_str(&key.decrypt(&body)?).map_err(|_| CoreError::Internal)?;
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
        review_reason(key, &cipher)
    }
}
fn fingerprint(r: &Review, m: &Model) -> Result<RequestHash> {
    let value = serde_json::to_value((r, m)).map_err(|_| CoreError::Internal)?;
    Ok(RequestHash::of(
        core_domain::legacy_digest::canonical(&value).as_bytes(),
    ))
}
impl PgWrite {
    pub async fn save_approval_config(&mut self, auto: &Auto<'_>, input: &Value) -> Result<Value> {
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
        let changed=sqlx::query("INSERT INTO app.auto_approval_settings VALUES($1,$2,$3,$4,$5)
            ON CONFLICT(wid) DO UPDATE SET enabled=excluded.enabled,connection_id=excluded.connection_id,model=excluded.model,version=excluded.version
            WHERE auto_approval_settings.version=excluded.version-1")
            .bind(wid).bind(input["enabled"].as_bool()).bind(selection["connectionId"].as_str()).bind(selection["model"].as_str()).bind(v)
            .execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        if script.is_empty() || script == DEFAULT_SCRIPT {
            sqlx::query("DELETE FROM app.auto_approval_scripts WHERE wid=$1")
                .bind(wid)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.auto_approval_scripts VALUES($1,$2) ON CONFLICT(wid) DO UPDATE SET script=excluded.script")
                .bind(wid).bind(auto.key.encrypt(script)?).execute(self.connection()).await.map_err(db_error)?;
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
        (key, masks): (&VaultKey, &Masks),
        r: &Review,
        model: &str,
        version: i64,
        start: i64,
        result: &Verdict,
    ) -> Result<()> {
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        let body = json!({"decision":result.decision,"reason":result.reason,"source":r.source,"tool":excerpt(&r.tool,120,masks),
            "summary":excerpt(&r.summary,360,masks),"model":model,"version":version,"createdAt":start,"elapsedMs":now.saturating_sub(start).max(0)});
        let cipher = key.encrypt_json(&body)?;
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
        self.notify_on_commit("feishu.approvals");
        Ok(())
    }

    /// Called in the original card transaction. Owner means other automatic reviewers must stand down.
    pub async fn queue_review(&mut self, auto: &Auto<'_>, r: &Review) -> Result<Gate> {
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
        let version = config["version"].as_i64().ok_or(CoreError::Internal)?;
        let model = auto
            .reviewer
            .resolve(self, &config["selection"])
            .await?
            .filter(|m| m.matches(&config["selection"]));
        retry_capacity!(self, |tx| {
            tx.queue_review_once(auto.key, r, &gate, version, model.as_ref())
                .await
        })
        .await
    }

    async fn queue_review_once(
        &mut self,
        key: &VaultKey,
        r: &Review,
        gate: &Gate,
        version: i64,
        model: Option<&Model>,
    ) -> CapacityResult<Gate> {
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        let slots = Budget::ApprovalSlots.observe(self).await?;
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
            Some(*reason)
        } else {
            None
        };
        if let Some(reason) = reason {
            let masks = self.vault_masks(key).await?;
            self.record_review(
                (key, &masks),
                r,
                model.map_or("", |m| m.model.as_str()),
                version,
                now,
                &Verdict::ask(reason),
            )
            .await?;
            return Ok(Gate::Ask(reason));
        }
        let model = model.ok_or(CoreError::Internal)?;
        let id = Uuid::new_v4().to_string();
        let digest = fingerprint(r, model)?;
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
            slots.try_reserve(self).await?;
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
    pub async fn recover_reviews(&mut self, restart: bool) -> Result<Vec<String>> {
        let wid = self.context().wid();
        let now = self.approval_now().await?;
        self.recover_effects().await?;
        // Recovery releases cards to their owners. A missing response must not trigger a second model request.
        sqlx::query("UPDATE app.auto_approval_usage SET status='unknown',finished_at=$2 WHERE wid=$1 AND status='running'
            AND ($3 OR created_at<=$2::bigint-15000)").bind(wid).bind(now).bind(restart).execute(self.connection()).await.map_err(db_error)?;
        let released: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "WITH released AS (DELETE FROM app.approval_reviews WHERE wid=$1 AND ($2 OR deadline<=$3)
             RETURNING wid,source,request_id)
             SELECT r.source,r.request_id,
               CASE WHEN r.source<>'NexBot' THEN (SELECT c.session_key FROM app.cli_agent_requests c WHERE (c.wid,c.id)=(r.wid,r.request_id) AND c.status='pending') END
             FROM released r",
        )
        .bind(wid)
        .bind(restart)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut sessions = std::collections::BTreeSet::new();
        if released.iter().any(|(source, _, _)| source == "NexBot") {
            self.notify_on_commit("feishu.approvals");
        }
        for (source, request_id, session_key) in released {
            if source == "NexBot" {
                self.queue_apple_if_enabled(
                    &format!("approval:{request_id}"),
                    crate::domains::sync_push::Audience::Approval,
                    now,
                )
                .await?;
                self.notify_push_activity();
            } else if let Some(key) = session_key {
                self.queue_apple_if_enabled(
                    &format!("card:{request_id}"),
                    crate::domains::sync_push::Audience::Cli,
                    now,
                )
                .await?;
                self.notify_push_activity();
                sessions.insert(key);
            }
        }
        Ok(sessions.into_iter().collect())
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
        self.sending_for(attempt, Duration::from_secs(15)).await?;
        let id = &attempt.payload_ref;
        if let Some((r, m, config, start, deadline)) = self.live_review(auto, id).await? {
            let version = config["version"].as_i64().ok_or(CoreError::Internal)?;
            let script = config["script"].as_str().ok_or(CoreError::Internal)?;
            let masks = self.vault_masks(auto.key).await?;
            let prompt = r.prompt(script, &m, &masks);
            // Context inspection can consume the remaining review budget.
            let now = self.approval_now().await?;
            let reason = match prompt {
                _ if now >= deadline => "审批时间不足或请求过多",
                Err(reason) => reason,
                Ok(prompt) => {
                    sqlx::query("INSERT INTO app.auto_approval_usage(wid,id,purpose,model,status,reserved_tokens,created_at)
                        VALUES($1,$2,'auto-approval',$3,'running',$4,$5)").bind(self.context().wid()).bind(id)
                        .bind(&m.model).bind(prompt.reserved).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    return Ok(Some(ReviewJob {
                        prompt,
                        timeout: Duration::from_millis((deadline - now) as u64),
                        attempt: attempt.attempt_id,
                        review: r,
                        revoked: false,
                        version,
                        started: start,
                        deadline,
                    }));
                }
            };
            self.record_review(
                (auto.key, &masks),
                &r,
                &m.model,
                version,
                start,
                &Verdict::ask(reason),
            )
            .await?;
        }
        self.finish(attempt, Outcome::Failed).await?;
        self.release_review(id, true).await?;
        Ok(None)
    }
    async fn release_review(&mut self, id: &str, escalate: bool) -> Result<()> {
        let released: Option<(String, String)> = sqlx::query_as(
            "DELETE FROM app.approval_reviews WHERE wid=$1 AND id=$2 RETURNING source, request_id",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((source, request_id)) = released {
            if escalate {
                let at = core_domain::domains::sync_push::now_ms();
                if source == "NexBot" {
                    self.queue_apple_if_enabled(
                        &format!("approval:{request_id}"),
                        crate::domains::sync_push::Audience::Approval,
                        at,
                    )
                    .await?;
                } else {
                    self.queue_apple_if_enabled(
                        &format!("card:{request_id}"),
                        crate::domains::sync_push::Audience::Cli,
                        at,
                    )
                    .await?;
                }
            }
            self.notify_push_activity();
        }
        self.notify_on_commit("approvals.decided");
        self.notify_on_commit("feishu.approvals");
        Ok(())
    }
    /// Shutdown arrived during the sending commit. The model has not been called.
    pub async fn cancel_unsent_review(&mut self, attempt: &Attempt) -> Result<()> {
        if attempt.kind != REVIEW {
            return Err(CoreError::Forbidden);
        }
        self.finish(attempt, Outcome::Failed).await?;
        sqlx::query(
            "DELETE FROM app.auto_approval_usage WHERE wid=$1 AND id=$2 AND status='running'",
        )
        .bind(self.context().wid())
        .bind(&attempt.payload_ref)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.release_review(&attempt.payload_ref, true).await
    }
    /// Release a failed preparation only while we still own this unsent claim.
    pub async fn abandon_review_claim(&mut self, attempt: &Attempt, retry: bool) -> Result<()> {
        if attempt.kind != REVIEW {
            return Err(CoreError::Forbidden);
        }
        let n=sqlx::query("UPDATE app.outbox SET state=CASE WHEN $4 THEN 'ready' ELSE 'cancelled' END,claim_until=NULL,
            due_at=clock_timestamp()+interval '250 milliseconds',attempt_id=CASE WHEN NOT $4 THEN attempt_id END,
            claim_epoch=CASE WHEN NOT $4 THEN claim_epoch END
            WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND state='claimed' AND kind=$5")
            .bind(self.context().wid()).bind(attempt.key.as_str()).bind(attempt.attempt_id).bind(retry).bind(REVIEW)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n > 0 && !retry {
            self.release_review(&attempt.payload_ref, true).await?;
        }
        Ok(())
    }
    pub async fn complete_review(
        &mut self,
        auto: &Auto<'_>,
        attempt: &Attempt,
        job: &ReviewJob,
        response: Option<&Completion>,
    ) -> Result<()> {
        self.complete_prepared_review(auto, attempt, job, response, None)
            .await
    }
    pub async fn complete_prepared_review(
        &mut self,
        auto: &Auto<'_>,
        attempt: &Attempt,
        job: &ReviewJob,
        response: Option<&Completion>,
        prepared: Option<&PreparedMasks>,
    ) -> Result<()> {
        if job.attempt != attempt.attempt_id || attempt.kind != REVIEW {
            return Err(CoreError::Conflict);
        }
        let observed = response.map(|r| {
            (
                &r.output,
                r.input,
                r.output_tokens,
                r.cache_read,
                r.cache_write,
            )
        });
        let encoded = zeroize::Zeroizing::new(
            serde_json::to_vec(&observed).map_err(|_| CoreError::Internal)?,
        );
        if !self
            .new_workflow_result(attempt, REVIEW, RequestHash::of(&encoded))
            .await?
        {
            return Ok(());
        }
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
        let current = match prepared {
            Some(snapshot) => snapshot.current(self).await?,
            None => None,
        };
        let rebuilt;
        let masks = match current {
            Some(masks) => masks,
            None => {
                rebuilt = self.vault_masks(auto.key).await?;
                &rebuilt
            }
        };
        if job.revoked {
            verdict = Verdict::ask("请求或设置已变化")
        } else if now >= job.deadline || response.is_none() {
            verdict = Verdict::ask("审批已取消或超时")
        } else if sensitive(&verdict.reason) || masks.contains(&verdict.reason) {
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
            (auto.key, masks),
            &job.review,
            &job.prompt.model.model,
            job.version,
            job.started,
            &verdict,
        )
        .await?;
        self.release_review(id, verdict.decision == "ask").await
    }
}

pub(super) fn review_reason(key: &VaultKey, cipher: &str) -> Result<Option<String>> {
    let v: Value = serde_json::from_str(&key.decrypt(cipher)?).map_err(|_| CoreError::Internal)?;
    Ok(v["reason"]
        .as_str()
        .filter(|_| v["decision"] == "ask")
        .map(str::to_owned))
}
