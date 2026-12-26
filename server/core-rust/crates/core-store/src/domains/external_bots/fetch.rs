use super::*;
use crate::domains::vault::Audit;
use core_domain::domains::vault::Masks;
use std::collections::BTreeMap;
pub(super) fn refusal(err: &CoreError) -> (u16, &str) {
    match err {
        CoreError::Legacy {
            status, message, ..
        }
        | CoreError::Identity {
            status, message, ..
        } => (*status, message.as_ref()),
        CoreError::Forbidden => (403, "无权访问"),
        _ => (400, "请求失败"),
    }
}
impl PgWrite {
    pub(super) async fn queue_external_fetch(
        &mut self,
        svc: &Services<'_>,
        r: &Value,
        v: &Value,
    ) -> Result<Response> {
        net::validate_fetch(v)?;
        let mut versions = BTreeMap::new();
        for (item, field) in net::references(v) {
            let (_, _, version) = self.vault_describe_ref(&item, &field).await?;
            versions.insert(item, version);
        }
        let body = json!({"url":v["url"],"method":v["method"].as_str().unwrap_or("GET").to_ascii_uppercase(),
 "headers":v.get("headers").cloned().unwrap_or(json!({})),"body":v["body"],"maxChars":clamp(&v["maxChars"],30000,100,100000),"versions":versions});
        let request = Dispatch {
            url: text(&v["url"], 4096)?.into(),
            raw: body.to_string(),
            key: String::new(),
            bot: get(r, "bot_id")?.into(),
            kind: "fetch".into(),
            binding: wake::binding(r, false),
        };
        self.queue_wake(
            svc.key,
            request,
            &format!("fetch:{}", self.context().request_id()),
        )
        .await
    }
    pub async fn external_fetch_material(
        &mut self,
        svc: &Services<'_>,
        job: &Dispatch,
    ) -> Result<(Value, Masks)> {
        self.lock_workflow().await?;
        trusted(self.context())?;
        if job.kind != "fetch" || !self.external_fetch_live(job).await? {
            return Err(CoreError::Forbidden);
        }
        let mut v: Value = serde_json::from_str(&job.raw).map_err(|_| CoreError::Internal)?;
        let mut values = BTreeMap::new();
        let actor = format!("bot:{}", job.bot);
        for (item, field) in net::references(&v) {
            let version = num(&v["versions"], &item)?;
            let resolved = self
                .vault_resolve(
                    svc.key,
                    &item,
                    version,
                    std::slice::from_ref(&field),
                    &Audit {
                        actor: &actor,
                        sink: Some("fetch"),
                        channel: "app",
                        call: None,
                    },
                )
                .await?;
            values.insert(
                format!("{item}.{field}"),
                resolved
                    .field(&field)
                    .ok_or(CoreError::Forbidden)?
                    .to_owned(),
            );
        }
        net::substitute(&mut v, &values)?;
        Ok((v, self.vault_masks(svc.key).await?))
    }
    /// Known refusal. Store only reviewed policy copy, never a transport diagnostic.
    pub async fn reject_external_fetch(
        &mut self,
        a: &Attempt,
        started: bool,
        err: &CoreError,
    ) -> Result<()> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        if !started {
            self.sending(a).await?;
        }
        self.finish(a, Outcome::Failed).await?;
        let (status, message) = refusal(err);
        self.store_wake_result(
            &a.payload_ref,
            &json!({"error":{"status":status,"message":message}}),
        )
        .await
    }
    pub(super) async fn finish_external_fetch(
        &mut self,
        key: &VaultKey,
        a: &Attempt,
        body: Option<&Value>,
    ) -> Result<()> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let result = if let Some(v) = body {
            self.finish(a, Outcome::Sent(&a.payload_ref)).await?;
            json!({"response":key.encrypt_json(v)?})
        } else {
            self.finish(a, Outcome::Unknown).await?;
            json!({"unknown":true})
        };
        self.store_wake_result(&a.payload_ref, &result).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn external_fetch_live(&mut self, job: &Dispatch) -> Result<bool> {
        trusted(self.context())?;
        let Some(r) = self.external_snapshot(&job.bot).await? else {
            return Ok(false);
        };
        if r["status"] != "active" || wake::binding(&r, false) != job.binding {
            return Ok(false);
        }
        let v: Value = serde_json::from_str(&job.raw).map_err(|_| CoreError::Internal)?;
        for (item, version) in v["versions"].as_object().ok_or(CoreError::Internal)? {
            if self.vault_item(item, true).await?["version"] != *version {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub async fn external_fetch_result(
        &mut self,
        svc: &Services<'_>,
        id: &str,
        auth: &str,
    ) -> Result<Option<Value>> {
        let bot = self.verify_external(auth, false, true).await?;
        let v:Option<Value>=sqlx::query_scalar("SELECT result FROM app.external_wakes WHERE wid=$1 AND id=$2 AND bot_id=$3 AND kind='fetch'")
 .bind(self.context().wid()).bind(id).bind(get(&bot,"bot_id")?).fetch_one(self.connection()).await.map_err(db_error)?;
        let Some(v) = v else { return Ok(None) };
        if let Some(message) = v["error"]["message"].as_str() {
            let status = v["error"]["status"]
                .as_u64()
                .filter(|n| (400..600).contains(n))
                .unwrap_or(400) as u16;
            return Err(CoreError::Legacy {
                status,
                message: message.to_owned().into(),
                code: None,
            });
        }
        if v["stale"] == true {
            return Err(error(409, "唤醒配置已变化"));
        }
        let raw = svc
            .key
            .decrypt(v["response"].as_str().ok_or(CoreError::UnknownEffect)?)?;
        Ok(Some(
            serde_json::from_str(&raw).map_err(|_| CoreError::Internal)?,
        ))
    }
}
