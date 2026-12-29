use super::*;
mod fork;
mod models;
mod suggestions;
mod supervise;
mod translation;
mod triage;
use core_domain::access::WriteFence;
use core_domain::legacy_digest::hash;
use core_store::domains::cli_sessions::State as TaskState;

/// D15 supplies model availability, spending limits and completions. D07
/// creates topics. Receipt lookups must never re-execute the original request.
pub trait Assistance: Send + Sync {
    /// Proves this workspace process holds the active exclusive PG single-writer
    /// lease (`RUST_ACTIVE`, unrevoked) and serializes automatic supervision
    /// attempts. Default fails closed when no exclusive lease port is wired.
    fn automation_lease<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Box<dyn Send + Sync>> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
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
fn auto_translation() -> bool {
    std::env::var("NEX_CLI_AUTO_TRANSLATION")
        .is_ok_and(|x| matches!(x.trim().to_lowercase().as_str(), "1" | "true"))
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
        if path == "summary-settings" {
            // Session auto-summaries are retired: report disabled state to legacy probes.
            return Ok(json!({"selection": null, "available": false, "version": 0}));
        }
        let mut v = self.0.store.read(ctx).await?.cli_settings(path).await?;
        if path == "translation-settings" {
            v["auto"] = json!(auto_translation())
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
        if path == "summary-settings" {
            return Err(CoreError::Legacy {
                status: 410,
                code: Some("unsupported"),
                message: "会话自动摘要已下线".into(),
            });
        }
        if path == "translation-settings" && !b["selection"].is_null() {
            let s = &b["selection"];
            if string(s, "model")?.encode_utf16().count() > 200
                || string(s, "connectionId")?.encode_utf16().count() > 100
                || !self.assistance()?.available(ctx, s, call).await?
            {
                return Err(CoreError::Invalid);
            }
        }
        let mut tx = self.write(ctx, call).await?;
        tx.lock_workflow().await?;
        tx.cli_set(path, b).await?;
        tx.commit().await?;
        if (path == "next-step/settings" && b["enabled"] == false)
            || (path == "pause" && b["paused"] == true)
        {
            let _ = self.clear_watched_suggestions();
        }
        self.settings(ctx, path, call).await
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
        let mut fork_fingerprint: Option<String> = None;
        let (kind, source, input) = if path == "translate" {
            let item = string(b, "itemId")?;
            let text = string(b, "source")?;
            if item.encode_utf16().count() > 200
                || ["manual", "settled"]
                    .iter()
                    .any(|key| b.get(key).is_some_and(|v| !v.is_boolean()))
            {
                return Err(CoreError::Invalid);
            }
            if text.contains("[[NEX_") || text.encode_utf16().count() > 32768 {
                return Ok(json!({"translation":null}));
            }
            if b["manual"] != true && !auto_translation() {
                return Ok(json!({"translation":null}));
            }
            let settings = self.translation_settings(ctx, call).await?;
            if settings["available"] != true
                || text.encode_utf16().count() > 32768
                || b["manual"] != true && settings["auto"] != true
            {
                return Ok(json!({"translation":null}));
            }
            let mut read = self.0.store.read(ctx).await?;
            let saved = match read.cli_source(key, item, c).await {
                Ok(v) => v,
                Err(CoreError::NotFound) => return Ok(json!({"translation":null})),
                Err(e) => return Err(e),
            };
            if saved["kind"] != "assistant"
                || saved["text"] != text
                || b["manual"] != true
                    && b["settled"] != true
                    && !read.cli_translatable(key, item, c).await?
            {
                return Ok(json!({"translation":null}));
            }
            let src = hash(
                &json!([
                    key,
                    item,
                    hash(text),
                    settings["version"],
                    settings["connectionVersion"],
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
            let fork_id = fork::fork_identity(ctx, path, key, b)?;
            if fork_id.explicit_request_id {
                let mut read = self.0.store.read(ctx).await?;
                let existing = read.cli_task_state("fork", &fork_id.source, c).await?;
                if !matches!(existing, TaskState::Ready) {
                    let saved = read.cli_task_input("fork", &fork_id.source, c).await?;
                    drop(read);
                    if saved.as_ref().is_none_or(|(saved_key, saved_input)| {
                        saved_key != key
                            || saved_input["fingerprint"].as_str()
                                != Some(fork_id.fingerprint.as_str())
                    }) {
                        return Err(CoreError::Conflict);
                    }
                    return match existing {
                        TaskState::Done(result) => Ok(result),
                        TaskState::Failed => Err(CoreError::CLI_TOPIC_FAILED),
                        TaskState::Pending => {
                            let mut tx = self.write(ctx, call).await?;
                            tx.lock_workflow().await?;
                            if tx.cli_recheck_receipt("fork", &fork_id.source).await? {
                                tx.commit().await?;
                            }
                            Err(err(CliErrorCode::Busy))
                        }
                        TaskState::Ready => unreachable!(),
                    };
                }
            }
            let payload = self.prepare_fork(ctx, key, &fork_id, call).await?;
            fork_fingerprint = Some(fork_id.fingerprint);
            ("fork", fork_id.source, payload)
        };
        let mut tx = self.write(ctx, call).await?;
        tx.lock_workflow().await?;
        let state = tx.cli_task_state(kind, &source, c).await?;
        if kind == "fork"
            && !matches!(state, TaskState::Ready)
            && let Some(expected) = fork_fingerprint.as_deref()
        {
            let saved = tx.cli_task_input(kind, &source, c).await?;
            if saved.as_ref().is_none_or(|(saved_key, saved_input)| {
                saved_key != key || saved_input["fingerprint"].as_str() != Some(expected)
            }) {
                return Err(CoreError::Conflict);
            }
        }
        match state {
            TaskState::Done(mut result) if kind == "translation" => {
                if result["retryAt"].as_i64().is_none_or(|at| at > now_ms()) {
                    if let Some(m) = result.as_object_mut() {
                        m.remove("_cache");
                    }
                    return Ok(result);
                }
                tx.cli_resume_translation(&source).await?
            }
            TaskState::Failed if kind == "translation" => {
                tx.cli_resume_translation(&source).await?
            }
            TaskState::Pending if kind == "translation" => {
                // After bounded background reconciliation, a manual request can
                // wake a receipt lookup. It never allocates a new send.
                if input["manual"] == true && tx.cli_recheck_receipt(kind, &source).await? {
                    tx.commit().await?;
                }
                return Err(err(CliErrorCode::Busy));
            }
            TaskState::Pending if kind == "fork" => {
                if tx.cli_recheck_receipt(kind, &source).await? {
                    tx.commit().await?;
                }
                return Err(err(CliErrorCode::Busy));
            }
            TaskState::Done(result) => return Ok(result),
            TaskState::Failed if kind == "fork" => return Err(CoreError::CLI_TOPIC_FAILED),
            TaskState::Failed => return Err(CoreError::CLI_TRANSLATION_FAILED),
            TaskState::Pending => return Err(err(CliErrorCode::Busy)),
            TaskState::Ready => {}
        }
        tx.cli_schedule(kind, key, &source, &input, now_ms(), c)
            .await?;
        let task = tx
            .cli_take_task(kind, Some(&source), c)
            .await?
            .ok_or_else(|| err(CliErrorCode::Busy))?;
        let fence = tx.fence().clone();
        tx.commit().await?;
        self.execute(ctx, &fence, &task, call).await.map_err(|e| {
            if kind == "translation"
                && !matches!(
                    e,
                    CoreError::Busy | CoreError::UnknownEffect | CoreError::StaleFence
                )
            {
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
    async fn run_effect(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        t: &Task,
        call: &Call,
    ) -> Result<Value> {
        if t.kind == "attention" {
            return self.0.store.read(ctx).await?.cli_attention().await;
        }
        if t.kind == "supervision" {
            return self.supervise(ctx, fence, t, call).await;
        }
        if matches!(t.kind.as_str(), "summary" | "next_step") {
            return self.model_effect(ctx, t, call).await;
        }
        if t.kind == "translation" {
            let mut call = call.clone();
            call.deadline = call.deadline.min(Instant::now() + Duration::from_secs(45));
            return self.translate(ctx, fence, t, &call).await;
        }
        let port = self.assistance()?;
        let v = if t.reconcile {
            port.receipt(ctx, &t.kind, &t.source, call).await?
        } else {
            port.perform(ctx, t, call).await?
        };
        Ok(v)
    }
    // Registration has its own time budget, but must retain the fence
    // that authorized the original effect, including each translation part.
    async fn register_cli_result(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        result: Completion<'_>,
    ) -> Result<bool> {
        let store = &self.0.store;
        let record = CliResult {
            result,
            cipher: &self.0.cipher,
            id: Uuid::new_v4(),
        };
        Ok(store.register_result(ctx, fence, &record).await? == record.id)
    }
    pub(super) async fn execute(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        t: &Task,
        call: &Call,
    ) -> Result<Value> {
        let mut res = tokio::select! {_=call.cancel.cancelled()=>Err(CoreError::UnknownEffect),_=tokio::time::sleep_until(call.deadline)=>Err(CoreError::UnknownEffect),v=self.run_effect(ctx,fence,t,call)=>v};
        // An attention batch only consumes local eligibility before broadcast.
        // There is no device acknowledgement to register on that path.
        let external = match (t.kind.as_str(), &res) {
            ("attention", _) => false,
            ("summary" | "next_step", Ok(v)) => v.get("usage").is_some(),
            ("supervision", Ok(v)) => {
                v["sent"] == true
                    || v.get("questions").is_some()
                    || v["reason"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("triage:") && s != "triage:limited")
            }
            ("translation", Ok(v)) => v.get("_cache").is_some() || v["decidedBy"] == "jev",
            ("fork", Ok(_)) => true,
            _ => false,
        };
        let mut local = if external {
            if !self
                .register_cli_result(ctx, fence, Completion::Task(t, &res))
                .await?
            {
                return res.map(|mut v| {
                    if let Some(m) = v.as_object_mut() {
                        m.remove("_cache");
                    }
                    v
                });
            }
            None
        } else {
            let mut tx = self.0.store.write(ctx, fence).await?;
            tx.lock_workflow().await?;
            Some(tx)
        };
        if t.kind == "attention"
            && t.input["mobile"] == true
            && let Ok(v) = &mut res
            && let Some(tx) = local.as_mut()
        {
            let mobile = tx.cli_mobile_batch(now_ms(), &self.0.cipher).await?;
            if !mobile.is_empty() {
                v["mobileCompletions"] = json!(mobile)
            }
        }
        let emit_step = if t.kind == "next_step"
            && let Ok(v) = &res
        {
            self.next_allowed(&mut self.0.store.read(ctx).await?, t, v)
                .await?
        } else {
            false
        };
        if let Some(mut tx) = local {
            tx.cli_finish(t, &res, &self.0.cipher).await?;
            tx.commit().await?;
        }
        let mut v = res?;
        if t.kind == "translation"
            && let Some(m) = v.as_object_mut()
        {
            m.remove("_cache");
        }
        if t.kind == "supervision" && v.get("questions").is_some() {
            let requests = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_requests(Some(&t.key), &self.0.cipher)
                .await?;
            self.emit(json!({"type":"requests","key":t.key,"requests":requests}));
        }
        if t.kind == "attention" {
            self.emit(v.clone())
        }
        if t.kind == "summary" && v.get("summary").is_some() {
            self.emit(json!({"type":"list.delta","upserts":[],"removes":[],"summarySettingsChanged":false}));
        }
        if emit_step
            && let Some(text) = v["suggestion"]
                .as_str()
                .filter(|s| s.encode_utf16().count() <= 240)
        {
            self.emit(json!({"type":"suggestion","key":t.key,"source":"core","text":text,"sourceTurnId":v["sourceTurnId"]}));
        }
        Ok(v)
    }
    pub(super) async fn tick(&self, kind: &str, run: &jobs::Run) -> Result<()> {
        if kind == "summary" {
            return Ok(());
        }
        let ctx = &run.context;
        if kind == "translation" && matches!(run.phase, jobs::Phase::Recover) {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.cli_recover_translation_usage(self.0.boot_ms).await?;
            tx.commit().await?;
        }
        if kind == "next_step" && matches!(run.phase, jobs::Phase::Recover) {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.cli_recover_next_step_usage(self.0.boot_ms).await?;
            tx.commit().await?;
        }
        if kind == "attention" && matches!(run.phase, jobs::Phase::Recover) {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.cli_retire_mobile().await?;
            tx.commit().await?;
        }
        // A grace task may have refreshed the desktop while an automatic
        // action was still undecided. Drain deferred reminders on a later tick.
        if kind == "attention"
            && self
                .0
                .store
                .read(ctx)
                .await?
                .cli_mobile_due(now_ms())
                .await?
        {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            let mobile = tx.cli_mobile_batch(now_ms(), &self.0.cipher).await?;
            let mut attention = tx.cli_attention().await?;
            tx.commit().await?;
            if !mobile.is_empty() {
                attention["mobileCompletions"] = json!(mobile);
                self.emit(attention);
            }
        }
        if kind == "supervision" && matches!(run.phase, jobs::Phase::Recover) {
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.cli_recover_triage_usage(self.0.boot_ms).await?;
            tx.commit().await?;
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
            if run.stop.is_cancelled() {
                break;
            }
            // Acquire before claiming any action and retain ownership until
            // its result commits. A refused handoff must not consume the job.
            let _exclusive = if kind == "supervision" {
                let claim = Call {
                    cancel: run.stop.child_token(),
                    deadline: Instant::now() + Duration::from_secs(5),
                };
                Some(self.assistance()?.automation_lease(ctx, &claim).await?)
            } else {
                None
            };
            let mut tx = self.0.store.write(ctx, &run.fence).await?;
            tx.lock_workflow().await?;
            let task = tx.cli_take_task(kind, None, &self.0.cipher).await?;
            tx.commit().await?;
            let Some(task) = task else { break };
            let call = Call {
                cancel: run.stop.child_token(),
                deadline: Instant::now() + Duration::from_secs(60),
            };
            if self.execute(ctx, &run.fence, &task, &call).await.is_err() {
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
