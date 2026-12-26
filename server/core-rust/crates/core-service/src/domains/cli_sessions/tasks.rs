use super::*;
use core_domain::legacy_digest::hash;
use core_store::domains::cli_sessions::State as TaskState;

/// D15 supplies model availability, spending limits and completions. D07
/// creates topics. Receipt lookups must never re-execute the original request.
pub trait Assistance: Send + Sync {
    fn available<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        selection: &'a Value,
        call: &'a Call,
    ) -> Pending<'a, bool>;
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        task: &'a Task,
        call: &'a Call,
    ) -> Pending<'a, Value>;
    fn receipt<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        kind: &'a str,
        source: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Value>;
}
fn summary(v: &Value) -> bool {
    let text = |s: &Value, n, empty| {
        s.as_str()
            .is_some_and(|s| (empty || !s.trim().is_empty()) && s.chars().count() <= n)
    };
    v.as_object().is_some_and(|m| m.len() == 4)
        && text(&v["goal"], 40, false)
        && text(&v["now"], 40, false)
        && text(&v["next"], 40, true)
        && v["done"]
            .as_array()
            .is_some_and(|a| (1..=4).contains(&a.len()) && a.iter().all(|s| text(s, 30, false)))
}

impl Hub {
    pub fn bind_assistance(&self, port: Arc<dyn Assistance>) -> Result<()> {
        self.0.assistance.set(port).map_err(|_| CoreError::Conflict)
    }
    fn assistance(&self) -> Result<&dyn Assistance> {
        self.0
            .assistance
            .get()
            .map(Arc::as_ref)
            .ok_or(CoreError::MissingService)
    }
    pub(super) async fn settings(
        &self,
        ctx: &WorkspaceContext,
        path: &str,
        call: &Call,
    ) -> Result<Value> {
        let mut v = self.0.store.read(ctx).await?.cli_settings(path).await?;
        if path == "translation-settings" {
            v["auto"] = json!(
                std::env::var("NEX_CLI_AUTO_TRANSLATION")
                    .is_ok_and(|x| matches!(x.trim().to_lowercase().as_str(), "1" | "true"))
            )
        }
        if v.get("selection").is_some() {
            v["available"] = json!(
                !v["selection"].is_null()
                    && self
                        .assistance()?
                        .available(ctx, &v["selection"], call)
                        .await?
            )
        }
        Ok(v)
    }
    pub(super) async fn save_settings(
        &self,
        ctx: &WorkspaceContext,
        path: &str,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        if matches!(path, "summary-settings" | "translation-settings") && !b["selection"].is_null()
        {
            let s = &b["selection"];
            if string(s, "model")?.encode_utf16().count() > 200
                || string(s, "connectionId")?.encode_utf16().count() > 100
                || !self.assistance()?.available(ctx, s, call).await?
            {
                return Err(CoreError::Invalid);
            }
        }
        let mut tx = self.write(ctx, call).await?;
        tx.cli_set(path, b).await?;
        tx.commit().await?;
        let result = self.settings(ctx, path, call).await?;
        if path == "summary-settings" {
            self.emit(json!({"type":"list.delta","upserts":[],"removes":[],"summarySettingsChanged":true}))
        }
        Ok(result)
    }
    pub(super) async fn assist_http(
        &self,
        ctx: &WorkspaceContext,
        path: &str,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        let key = string(b, "key")?;
        split(key)?;
        let c = &self.0.cipher;
        let (kind, source, input) = if path == "translate" {
            let item = string(b, "itemId")?;
            let text = string(b, "source")?;
            let settings = self.settings(ctx, "translation-settings", call).await?;
            if settings["available"] != true
                || text.encode_utf16().count() > 32768
                || b["manual"] != true && settings["auto"] != true
            {
                return Ok(json!({"translation":null}));
            }
            let saved = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_source(key, item, c)
                .await?;
            if saved["kind"] != "assistant" || saved["text"] != text {
                return Ok(json!({"translation":null}));
            }
            let src = hash(
                &json!([
                    key,
                    item,
                    hash(text),
                    settings["version"],
                    b["manual"] == true
                ])
                .to_string(),
            );
            (
                "translation",
                src,
                json!({"itemId":item,"source":text,"manual":b["manual"]==true,"settings":settings}),
            )
        } else {
            let bot = string(b, "botId")?;
            if bot.len() > 100 || path == "fork-message" && string(b, "itemId")?.len() > 200 {
                return Err(CoreError::Invalid);
            }
            let mut payload =
                json!({"botId":bot,"actor":ctx.session().ok_or(CoreError::Unauthorized)?.id});
            if path == "fork-message" {
                let id = string(b, "itemId")?;
                self.0.store.read(ctx).await?.cli_source(key, id, c).await?;
                payload["itemId"] = json!(id);
            }
            ("fork", ctx.request_id().to_string(), payload)
        };
        let mut tx = self.write(ctx, call).await?;
        tx.lock_workflow().await?;
        match tx.cli_task_state(kind, &source, c).await? {
            TaskState::Done(result) => return Ok(result),
            TaskState::Failed => return Err(CoreError::CLI_TRANSLATION_FAILED),
            TaskState::Pending => return Err(CoreError::Busy),
            TaskState::Ready => {}
        }
        tx.cli_schedule(kind, key, &source, &input, now_ms(), c)
            .await?;
        let task = tx
            .cli_take_task(kind, Some(&source), c)
            .await?
            .ok_or(CoreError::Busy)?;
        tx.commit().await?;
        self.execute(ctx, &task, call).await.map_err(|e| {
            if kind == "translation" {
                CoreError::CLI_TRANSLATION_FAILED
            } else {
                e
            }
        })
    }
    pub(super) fn draft(&self, key: &str, active: bool) -> Result<Value> {
        split(key)?;
        let mut map = self.0.drafts.lock().map_err(|_| CoreError::Internal)?;
        map.retain(|_, expires| *expires > now_ms());
        if active {
            map.insert(key.into(), now_ms() + 30000);
        } else {
            map.remove(key);
        }
        Ok(json!({"ok":true}))
    }
    async fn run_effect(&self, ctx: &WorkspaceContext, t: &Task, call: &Call) -> Result<Value> {
        if t.kind == "attention" {
            return self.0.store.read(ctx).await?.cli_attention().await;
        }
        if t.kind == "supervision" {
            let (device, r) = split(&t.key)?;
            let source = format!("supervision:{}", t.source);
            if t.reconcile {
                let receipt = self
                    .0
                    .store
                    .read(ctx)
                    .await?
                    .cli_receipt(&source, None, &self.0.cipher)
                    .await?;
                return receipt
                    .map(|_| json!({"sent":true}))
                    .ok_or(CoreError::UnknownEffect);
            }
            let mut tx = self.0.store.read(ctx).await?;
            let settings = tx.cli_settings("supervision").await?;
            let s = tx
                .cli_list(Some(&t.key))
                .await?
                .pop()
                .ok_or(CoreError::NotFound)?;
            let cwd = scope(s["cwd"].as_str().unwrap_or(""));
            let local = settings["workspaces"].as_array().and_then(|list| {
                list.iter()
                    .find(|w| w["cwd"].as_str().is_some_and(|s| scope(s) == cwd))
            });
            let flag = match t.input["kind"].as_str() {
                Some("usage_limit") => "usageLimit",
                Some("wakeup") => "wakeup",
                _ => "transientRetry",
            };
            let enabled = local
                .and_then(|v| v["settings"][flag].as_bool())
                .or_else(|| settings["global"][flag].as_bool())
                .unwrap_or(settings["defaults"][flag] == true);
            let typing = self
                .0
                .drafts
                .lock()
                .map_err(|_| CoreError::Internal)?
                .get(&t.key)
                .is_some_and(|e| *e > now_ms());
            if typing
                || !enabled
                || tx.cli_paused().await?
                || !tx
                    .cli_eligible(
                        &t.key,
                        t.input["endedAt"].as_i64().ok_or(CoreError::Invalid)?,
                    )
                    .await?
            {
                return Ok(json!({"sent":false}));
            }
            drop(tx);
            self.op(
                ctx,
                &source,
                device,
                "send",
                json!({"ref":r,"text":"[来自自动监督，不是用户本人]\n继续"}),
                call,
            )
            .await?;
            return Ok(json!({"sent":true}));
        }
        let port = self.assistance()?;
        let v = if t.reconcile {
            port.receipt(ctx, &t.kind, &t.source, call).await?
        } else {
            if t.kind == "next_step" {
                let watched = self
                    .0
                    .streams
                    .lock()
                    .map_err(|_| CoreError::Internal)?
                    .watchers
                    .contains_key(&t.key);
                if !watched
                    || self.settings(ctx, "next-step/settings", call).await?["enabled"] != true
                {
                    return Ok(Value::Null);
                }
            }
            port.perform(ctx, t, call).await?
        };
        if t.kind == "summary" && !summary(&v) {
            return Err(CoreError::Invalid);
        }
        if t.kind == "translation"
            && !matches!(v.get("translation"), Some(Value::Null | Value::String(_)))
        {
            return Err(CoreError::Invalid);
        }
        Ok(v)
    }
    async fn execute(&self, ctx: &WorkspaceContext, t: &Task, call: &Call) -> Result<Value> {
        let res = tokio::select! {_=call.cancel.cancelled()=>Err(CoreError::UnknownEffect),_=tokio::time::sleep_until(call.deadline)=>Err(CoreError::UnknownEffect),v=self.run_effect(ctx,t,call)=>v};
        let mut tx = self.write(&self.0.job, &self.call()).await?;
        tx.lock_workflow().await?;
        tx.cli_finish(t, &res, &self.0.cipher).await?;
        tx.commit().await?;
        let v = res?;
        if t.kind == "attention" {
            self.emit(v.clone())
        }
        if t.kind == "next_step"
            && let Some(text) = v["suggestion"]
                .as_str()
                .filter(|s| s.encode_utf16().count() <= 240)
        {
            self.emit(json!({"type":"suggestion","key":t.key,"source":"core","text":text}));
        }
        Ok(v)
    }
    pub(super) async fn tick(&self, kind: &str, run: &jobs::Run) -> Result<()> {
        let ctx = &run.context;
        if kind == "summary" {
            let settings = self.settings(ctx, "summary-settings", &self.call()).await?;
            if settings["available"] != true {
                return Ok(());
            }
            let keys = self.0.store.read(ctx).await?.cli_summary_keys().await?;
            for key in keys {
                let mut tx = self.0.store.write(ctx, &run.fence).await?;
                tx.lock_workflow().await?;
                if tx
                    .cli_plan_summary(&key, &settings, &self.0.cipher)
                    .await
                    .is_err()
                {
                    eprintln!("CLI summary input rejected");
                    continue;
                }
                tx.commit().await?;
            }
        }
        if kind == "supervision" && matches!(run.phase, jobs::Phase::Recover) {
            loop {
                let mut tx = self.0.store.write(ctx, &run.fence).await?;
                tx.lock_workflow().await?;
                let more = tx.cli_restore_actions(&self.0.cipher).await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
        }
        for _ in 0..32 {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            let task = tx.cli_take_task(kind, None, &self.0.cipher).await?;
            tx.commit().await?;
            let Some(task) = task else { break };
            let call = Call {
                cancel: run.stop.child_token(),
                deadline: Instant::now() + Duration::from_secs(60),
            };
            if self.execute(ctx, &task, &call).await.is_err() {
                eprintln!("CLI {kind} task deferred or failed")
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_model_reply() {
        let mut v = json!({"goal":"修复","done":["阅读"],"now":"编码","next":""});
        assert!(summary(&v));
        v["extra"] = json!(true);
        assert!(!summary(&v));
    }
}
