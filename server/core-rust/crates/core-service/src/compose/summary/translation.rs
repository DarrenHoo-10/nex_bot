//! CLI Hub Assistance adapter for translation, next-step suggestions,
//! topic fork (D07) and supervision triage model calls, usage accounting
//! and receipt reconciliation.
//!
//! Session auto-summaries remain retired (`summary` returns
//! `CoreError::MissingService`). Automatic supervision execution remains
//! fail-closed (`automation_lease` returns `CoreError::MissingService`) until
//! a cross-backend exclusivity lease proves legacy Node supervision is drained
//! and fenced for the target session.
use super::triage;
use super::*;
use crate::domains::cli_sessions::Assistance;
use core_domain::{
    access::{Principal, RequestHash, WriteFence},
    domains::sync_push::Pending,
    legacy_digest::canonical,
    ports::Call,
};
use core_store::{
    WriteTx,
    domains::{
        cli_sessions::Task,
        conversations::{CliFork, Services as ChatServices},
    },
    postgres::PgTx,
};

const OWNER: &str = "local-owner";

pub(in crate::compose) struct CliAssistance {
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    network: Network,
    chat: Arc<ChatServices>,
}

impl CliAssistance {
    pub(in crate::compose) fn new(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        network: Network,
        chat: Arc<ChatServices>,
    ) -> Self {
        Self {
            store,
            job,
            cipher,
            network,
            chat,
        }
    }

    fn check_ctx(&self, ctx: &WorkspaceContext) -> Result<()> {
        if ctx.wid() != self.job.wid() || ctx.cut_epoch() != self.job.cut_epoch() {
            return Err(CoreError::Forbidden);
        }
        match ctx.principal() {
            Principal::User(id) if id == OWNER && ctx.session().is_some() => Ok(()),
            Principal::Job(_) => Ok(()),
            _ => Err(CoreError::Forbidden),
        }
    }

    async fn record_usage(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        request_id: &str,
        receipt: Receipt<'_>,
        zero_reserved: bool,
    ) -> Result<()> {
        let mut tx = self.store.write(ctx, fence).await?;
        tx.cli_finish_translation_usage(request_id, receipt, zero_reserved)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn translate_part(
        &self,
        ctx: &WorkspaceContext,
        task: &Task,
        call: &Call,
    ) -> Result<Value> {
        let instruction = task.input["instruction"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let content = task.input["content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let requested_max = task.input["maxOutput"]
            .as_i64()
            .filter(|n| (1..=4096).contains(n))
            .unwrap_or(4096);
        let selection = &task.input["selection"];

        let mut read = self.store.read(ctx).await?;
        let config = resolve_selection(&mut read, &self.cipher, &self.network, selection)
            .await?
            .ok_or(CoreError::Invalid)?;
        drop(read);

        let maximum = requested_max
            .min(config.max_output_tokens)
            .min(config.context_window / 4);
        let input_est = estimate_text(instruction) + estimate_text(content) + 128;
        let reserved = input_est + maximum;
        if maximum <= 0 || input_est + maximum > config.context_window - 256 {
            return Err(CoreError::Invalid);
        }

        let anthropic = match config.selection.provider.as_str() {
            "anthropic" => true,
            "openai" => false,
            _ => return Err(CoreError::Invalid),
        };
        let url = completion_url(
            &config.selection.provider,
            &config.selection.endpoint,
            &self.network,
        )
        .map_err(pre_send_error)?;
        let mut payload = build_payload(
            anthropic,
            &config.selection.model,
            instruction,
            content,
            maximum,
        );
        let short_name = config
            .selection
            .model
            .rsplit('/')
            .next()
            .unwrap_or_default();
        if short_name.eq_ignore_ascii_case("minimax-m3.1-flash") {
            if anthropic {
                payload["output_config"] = json!({"effort": "low"});
            } else {
                payload["reasoning_effort"] = json!("low");
            }
        }

        // Validate DNS and construct the request before reserving usage.
        let http = provider::client(&self.network, &url, Purpose::List)
            .await
            .map_err(pre_send_error)?;
        let prepared = build_request(&http, url, anthropic, &config.api_key, &payload)
            .map_err(pre_send_error)?;
        let model_name = config.selection.model.clone();
        drop(config);

        let revoked = self.store.revoked();
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if call.check().is_err() {
            return Err(CoreError::Invalid);
        }
        let fence = ctx.claim(&self.store, call).await?;

        let mut tx = self.store.write(ctx, &fence).await?;
        let reserved_new = tx
            .cli_reserve_translation_usage(&task.source, &task.key, &model_name, reserved)
            .await?;
        if !reserved_new {
            // This request id already has a durable usage reservation; never resend.
            return Err(CoreError::UnknownEffect);
        }
        tx.commit().await?;

        if let Err(err) = self.store.validate(ctx, &fence).await {
            if err != CoreError::StaleFence {
                let _ = self
                    .record_usage(
                        ctx,
                        &fence,
                        &task.source,
                        Receipt {
                            status: "failed",
                            input: None,
                            output: None,
                            read: None,
                            write: None,
                        },
                        true,
                    )
                    .await;
            }
            return Err(if err == CoreError::StaleFence {
                err
            } else {
                CoreError::Invalid
            });
        }

        let outcome = tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            () = call.cancel.cancelled() => SendOutcome::Unknown,
            () = tokio::time::sleep_until(call.deadline) => SendOutcome::Unknown,
            outcome = send_once(http, prepared, anthropic) => outcome,
        };

        match outcome {
            SendOutcome::NotSent(_) => {
                let _ = self
                    .record_usage(
                        ctx,
                        &fence,
                        &task.source,
                        Receipt {
                            status: "failed",
                            input: None,
                            output: None,
                            read: None,
                            write: None,
                        },
                        true,
                    )
                    .await;
                Err(CoreError::Invalid)
            }
            SendOutcome::Failed(_) => {
                let _ = self
                    .record_usage(
                        ctx,
                        &fence,
                        &task.source,
                        Receipt {
                            status: "failed",
                            input: None,
                            output: None,
                            read: None,
                            write: None,
                        },
                        false,
                    )
                    .await;
                Err(CoreError::Invalid)
            }
            SendOutcome::Invalid(usage) => {
                let _ = self
                    .record_usage(
                        ctx,
                        &fence,
                        &task.source,
                        Receipt {
                            status: "invalid",
                            input: usage.input,
                            output: usage.output,
                            read: usage.read,
                            write: usage.write,
                        },
                        false,
                    )
                    .await;
                Err(CoreError::Invalid)
            }
            SendOutcome::Unknown => {
                let _ = self
                    .record_usage(
                        ctx,
                        &fence,
                        &task.source,
                        Receipt {
                            status: "unknown",
                            input: None,
                            output: None,
                            read: None,
                            write: None,
                        },
                        false,
                    )
                    .await;
                Err(CoreError::UnknownEffect)
            }
            SendOutcome::Succeeded(text, usage) => {
                self.record_usage(
                    ctx,
                    &fence,
                    &task.source,
                    Receipt {
                        status: "succeeded",
                        input: usage.input,
                        output: usage.output,
                        read: usage.read,
                        write: usage.write,
                    },
                    false,
                )
                .await?;
                Ok(json!({"text": text}))
            }
        }
    }

    async fn fork_topic(&self, ctx: &WorkspaceContext, task: &Task, call: &Call) -> Result<Value> {
        let bot_id = task.input["botId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 100 && !s.contains('\0'))
            .ok_or(CoreError::Invalid)?;
        let actor = task.input["actor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(CoreError::Invalid)?;
        let topic_title = task.input["topicTitle"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let context = task.input["context"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let summary = task.input["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let source_context = task.input["sourceContext"]
            .as_object()
            .cloned()
            .ok_or(CoreError::Invalid)?;
        let item_id = match task.input.get("itemId") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                v.as_str()
                    .filter(|s| {
                        !s.is_empty() && s.encode_utf16().count() <= 200 && !s.contains('\0')
                    })
                    .ok_or(CoreError::Invalid)?,
            ),
        };
        let live_anchor = task.input["anchorSource"].as_str() == Some("live");

        // Re-check original session existence and message anchor permissions in this workspace.
        let mut read = self.store.read(ctx).await?;
        if read.cli_list(Some(&task.key)).await?.is_empty() {
            return Err(CoreError::NotFound);
        }
        if let Some(item_id) = item_id {
            match read.cli_source(&task.key, item_id, &self.cipher).await {
                Ok(saved) if saved["kind"] == "assistant" => {}
                Ok(_) => return Err(CoreError::NotFound),
                Err(CoreError::NotFound) if live_anchor => {}
                Err(e) => return Err(e),
            }
        }
        drop(read);

        let branch_only = item_id.is_some();
        let prompt = if branch_only {
            format!("{context}\n\n{summary}")
        } else {
            format!("{context}原会话保持不动，请接着处理。\n\n{summary}")
        };
        let request_hash =
            RequestHash::of(canonical(&json!([&task.key, bot_id, item_id])).as_bytes());
        let fence = ctx.claim(&self.store, call).await?;
        let mut tx = self.store.write(ctx, &fence).await?;
        let (bot, conversation_id) = tx
            .create_cli_fork_topic(
                CliFork {
                    source_key: &task.source,
                    request_hash,
                    session_key: &task.key,
                    bot: bot_id,
                    actor,
                    title: topic_title,
                    source_context,
                    prompt: &prompt,
                    branch_only,
                },
                self.chat.as_ref(),
            )
            .await
            .map_err(|e| match e {
                CoreError::InputMismatch => CoreError::Conflict,
                other => other,
            })?;
        tx.commit().await?;
        Ok(json!({"botId": bot, "conversationId": conversation_id}))
    }

    async fn cancel_unsent_next_step(&self, ctx: &WorkspaceContext, call: &Call, request_id: &str) {
        if let Ok(fence) = ctx.claim(&self.store, call).await
            && let Ok(mut tx) = self.store.write(ctx, &fence).await
            && tx.cli_cancel_unsent_next_step(request_id).await.is_ok()
        {
            let _ = tx.commit().await;
        }
    }

    async fn next_step_turn(
        &self,
        ctx: &WorkspaceContext,
        task: &Task,
        call: &Call,
    ) -> Result<Value> {
        if task.input["purpose"].as_str() != Some("cli-next-step") {
            return Err(CoreError::Invalid);
        }
        let instruction = task.input["instruction"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let content = task.input["content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CoreError::Invalid)?;
        let requested_max = task.input["maxOutput"]
            .as_i64()
            .filter(|n| (1..=256).contains(n))
            .unwrap_or(256);
        let selection = &task.input["selection"];

        let mut read = self.store.read(ctx).await?;
        let Some(config) =
            resolve_selection(&mut read, &self.cipher, &self.network, selection).await?
        else {
            drop(read);
            self.cancel_unsent_next_step(ctx, call, &task.source).await;
            return Err(CoreError::Invalid);
        };
        drop(read);

        let maximum = requested_max
            .min(config.max_output_tokens)
            .min(config.context_window / 4);
        let input_est = estimate_text(instruction) + estimate_text(content) + 128;
        if maximum <= 0 || input_est + maximum > config.context_window - 256 {
            self.cancel_unsent_next_step(ctx, call, &task.source).await;
            return Err(CoreError::Invalid);
        }

        let anthropic = match config.selection.provider.as_str() {
            "anthropic" => true,
            "openai" => false,
            _ => {
                self.cancel_unsent_next_step(ctx, call, &task.source).await;
                return Err(CoreError::Invalid);
            }
        };
        let url = match completion_url(
            &config.selection.provider,
            &config.selection.endpoint,
            &self.network,
        ) {
            Ok(url) => url,
            Err(err) => {
                self.cancel_unsent_next_step(ctx, call, &task.source).await;
                return Err(pre_send_error(err));
            }
        };
        let mut payload = build_payload(
            anthropic,
            &config.selection.model,
            instruction,
            content,
            maximum,
        );
        apply_low_reasoning_effort(anthropic, &config.selection.model, &mut payload);

        let http = match provider::client(&self.network, &url, Purpose::List).await {
            Ok(client) => client,
            Err(err) => {
                self.cancel_unsent_next_step(ctx, call, &task.source).await;
                return Err(pre_send_error(err));
            }
        };
        let prepared = match build_request(&http, url, anthropic, &config.api_key, &payload) {
            Ok(req) => req,
            Err(err) => {
                self.cancel_unsent_next_step(ctx, call, &task.source).await;
                return Err(pre_send_error(err));
            }
        };
        drop(config);

        let revoked = self.store.revoked();
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if call.check().is_err() {
            self.cancel_unsent_next_step(ctx, call, &task.source).await;
            return Err(CoreError::Invalid);
        }
        let fence = ctx.claim(&self.store, call).await?;
        if let Err(err) = self.store.validate(ctx, &fence).await {
            if err != CoreError::StaleFence
                && let Ok(mut tx) = self.store.write(ctx, &fence).await
                && tx.cli_cancel_unsent_next_step(&task.source).await.is_ok()
            {
                let _ = tx.commit().await;
            }
            return Err(if err == CoreError::StaleFence {
                err
            } else {
                CoreError::Invalid
            });
        }

        let outcome = tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            () = call.cancel.cancelled() => SendOutcome::Unknown,
            () = tokio::time::sleep_until(call.deadline) => SendOutcome::Unknown,
            outcome = send_once(http, prepared, anthropic) => outcome,
        };

        match outcome {
            SendOutcome::NotSent(_) => {
                if let Ok(mut tx) = self.store.write(ctx, &fence).await
                    && tx.cli_cancel_unsent_next_step(&task.source).await.is_ok()
                {
                    let _ = tx.commit().await;
                }
                Err(CoreError::Invalid)
            }
            SendOutcome::Failed(_) => Err(CoreError::Invalid),
            SendOutcome::Invalid(usage) => Ok(json!({
                "invalid": true,
                "usage": triage::usage_json(&usage),
            })),
            SendOutcome::Unknown => {
                if let Ok(mut tx) = self.store.write(ctx, &fence).await
                    && tx.cli_mark_next_step_unknown(&task.source).await.is_ok()
                {
                    let _ = tx.commit().await;
                }
                Err(CoreError::UnknownEffect)
            }
            SendOutcome::Succeeded(text, usage) => Ok(json!({
                "text": text,
                "usage": triage::usage_json(&usage),
            })),
        }
    }

    async fn triage_turn(&self, ctx: &WorkspaceContext, task: &Task, call: &Call) -> Result<Value> {
        let content = triage::build_triage_content(&task.input)?;
        let requested_max = task.input["maxOutput"]
            .as_i64()
            .filter(|n| (1..=600).contains(n))
            .unwrap_or(600);

        let mut read = self.store.read(ctx).await?;
        let Some((bot_id, conn_id)) = read.cli_triage_bot().await? else {
            return Err(CoreError::Invalid);
        };
        let owner = Bot {
            id: &bot_id,
            connection: conn_id.as_deref(),
            external: false,
        };
        let config = match read.task_model(&self.cipher, &owner, None, None).await {
            Ok(c)
                if !c.api_key.trim().is_empty()
                    && c.context_window > 256
                    && c.max_output_tokens > 0 =>
            {
                c
            }
            Ok(_) | Err(CoreError::Legacy { status: 400, .. }) => return Err(CoreError::Invalid),
            Err(e) => return Err(e),
        };
        drop(read);

        let maximum = requested_max
            .min(config.max_output_tokens)
            .min(config.context_window / 4);
        let input_est = estimate_text(triage::TRIAGE_INSTRUCTION) + estimate_text(&content) + 128;
        if maximum <= 0 || input_est + maximum > config.context_window - 256 {
            return Err(CoreError::Invalid);
        }

        let anthropic = match config.selection.provider.as_str() {
            "anthropic" => true,
            "openai" => false,
            _ => return Err(CoreError::Invalid),
        };
        let url = completion_url(
            &config.selection.provider,
            &config.selection.endpoint,
            &self.network,
        )
        .map_err(pre_send_error)?;
        let payload = build_payload(
            anthropic,
            &config.selection.model,
            triage::TRIAGE_INSTRUCTION,
            &content,
            maximum,
        );
        let http = provider::client(&self.network, &url, Purpose::List)
            .await
            .map_err(pre_send_error)?;
        let prepared = build_request(&http, url, anthropic, &config.api_key, &payload)
            .map_err(pre_send_error)?;
        drop(config);

        let revoked = self.store.revoked();
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if call.check().is_err() {
            return Err(CoreError::Invalid);
        }
        let fence = ctx.claim(&self.store, call).await?;
        if let Err(err) = self.store.validate(ctx, &fence).await {
            return Err(if err == CoreError::StaleFence {
                err
            } else {
                CoreError::Invalid
            });
        }

        let outcome = tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            () = call.cancel.cancelled() => SendOutcome::Unknown,
            () = tokio::time::sleep_until(call.deadline) => SendOutcome::Unknown,
            outcome = send_once(http, prepared, anthropic) => outcome,
        };

        match outcome {
            SendOutcome::NotSent(_) | SendOutcome::Failed(_) => Err(CoreError::Invalid),
            SendOutcome::Invalid(usage) => Ok(json!({
                "invalid": true,
                "usage": triage::usage_json(&usage),
            })),
            SendOutcome::Unknown => {
                if let Ok(mut tx) = self.store.write(ctx, &fence).await
                    && tx.cli_mark_triage_unknown(&task.source).await.is_ok()
                {
                    let _ = tx.commit().await;
                }
                Err(CoreError::UnknownEffect)
            }
            SendOutcome::Succeeded(text, usage) => {
                let usage = triage::usage_json(&usage);
                if let Some(mut verdict) = triage::parse_triage_verdict(&text) {
                    verdict["usage"] = usage;
                    Ok(verdict)
                } else {
                    Ok(json!({
                        "invalid": true,
                        "usage": usage,
                    }))
                }
            }
        }
    }
}

fn apply_low_reasoning_effort(anthropic: bool, model: &str, payload: &mut Value) {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let low = name == "minimax-m3.1-flash"
        || if anthropic {
            [
                "claude-3-7",
                "claude-sonnet-4",
                "claude-opus-4",
                "claude-haiku-4",
                "claude-4",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        } else {
            prefers_max_completion_tokens(&name)
                || ["gpt-5", "gpt-6"].iter().any(|prefix| {
                    name.strip_prefix(prefix)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with(['-', '.']))
                })
        };
    if low {
        if anthropic {
            payload["output_config"] = json!({"effort": "low"});
        } else {
            payload["reasoning_effort"] = json!("low");
        }
    }
}

fn pre_send_error(err: CoreError) -> CoreError {
    match err {
        CoreError::Busy | CoreError::StaleFence => err,
        _ => CoreError::Invalid,
    }
}

async fn resolve_selection<M: Send>(
    tx: &mut PgTx<M>,
    cipher: &WorkspaceCipher,
    network: &Network,
    selection: &Value,
) -> Result<Option<models::ModelConfig>> {
    let Some(obj) = selection.as_object() else {
        return Ok(None);
    };
    let Some(connection_id) = obj
        .get("connectionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s && s.encode_utf16().count() <= 100)
    else {
        return Ok(None);
    };
    let Some(model) = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.trim() == *s && s.encode_utf16().count() <= 200)
    else {
        return Ok(None);
    };
    let owner = Bot {
        id: "",
        connection: None,
        external: false,
    };
    let input = json!({"connectionId": connection_id, "model": model});
    match tx.task_model(cipher, &owner, None, Some(&input)).await {
        Ok(c)
            if c.selection.connection_id == connection_id
                && c.selection.model == model
                && !c.api_key.trim().is_empty()
                && c.context_window > 256
                && c.max_output_tokens > 0
                && completion_url(&c.selection.provider, &c.selection.endpoint, network)
                    .is_ok() =>
        {
            Ok(Some(c))
        }
        Ok(_) | Err(CoreError::Legacy { status: 400, .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Assistance for CliAssistance {
    // Keep the default fail-closed `automation_lease` (`Err(CoreError::MissingService)`).
    // Legacy Node Core continues running in this canary and no cross-backend
    // exclusivity lease exists to prove Node supervision is drained and fenced
    // for the target session. Never fake exclusivity with a local flag or
    // single-PG lease.

    fn available<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        selection: &'a Value,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.check_ctx(ctx)?;
            call.check()?;
            let mut read = self.store.read(ctx).await?;
            Ok(
                resolve_selection(&mut read, &self.cipher, &self.network, selection)
                    .await?
                    .is_some(),
            )
        })
    }

    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        task: &'a Task,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.check_ctx(ctx)?;
            call.check()?;
            match task.kind.as_str() {
                "translation" => match task.input["purpose"].as_str() {
                    Some("agentTranslation") => Ok(json!({"configured": false})),
                    Some("translate") => self.translate_part(ctx, task, call).await,
                    _ => Err(CoreError::Invalid),
                },
                "next_step" => self.next_step_turn(ctx, task, call).await,
                "fork" => self.fork_topic(ctx, task, call).await,
                "triage" => self.triage_turn(ctx, task, call).await,
                _ => Err(CoreError::MissingService),
            }
        })
    }

    fn receipt<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        kind: &'a str,
        source: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.check_ctx(ctx)?;
            call.check()?;
            if source.is_empty() {
                return Err(CoreError::Invalid);
            }
            match kind {
                "translation" => match self
                    .store
                    .read(ctx)
                    .await?
                    .cli_translation_usage_status(source)
                    .await?
                    .as_deref()
                {
                    // Definite failure receipt settles the pending translation part so retries work.
                    Some("failed" | "invalid") => Err(CoreError::Invalid),
                    // Uncertain or text-less rows must never fabricate a reply or authorize a resend.
                    Some(_) => Err(CoreError::UnknownEffect),
                    // Missing evidence maps to UnknownEffect in translation::receipt_result.
                    None => Err(CoreError::NotFound),
                },
                "next_step" => match self
                    .store
                    .read(ctx)
                    .await?
                    .cli_next_step_usage_status(source)
                    .await?
                    .as_deref()
                {
                    Some("failed" | "invalid") => Err(CoreError::Invalid),
                    // Never fabricate a suggestion or authorize a duplicate model call/charge.
                    Some(_) => Err(CoreError::UnknownEffect),
                    None => Err(CoreError::NotFound),
                },
                "fork" => match self.store.read(ctx).await?.cli_fork_receipt(source).await? {
                    Some((bot_id, conversation_id)) => {
                        Ok(json!({"botId": bot_id, "conversationId": conversation_id}))
                    }
                    None => Err(CoreError::NotFound),
                },
                "triage" => match self
                    .store
                    .read(ctx)
                    .await?
                    .cli_triage_usage_status(source)
                    .await?
                    .as_deref()
                {
                    Some("failed" | "invalid") => Err(CoreError::Invalid),
                    // Never fabricate a verdict text or authorize a duplicate model send.
                    Some(_) => Err(CoreError::UnknownEffect),
                    None => Err(CoreError::NotFound),
                },
                _ => Err(CoreError::MissingService),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use core_domain::{
        access::{Grant, GrantVerifier, Session, Verification},
        domains::identity::{Key, envelope, random},
        ports::Authorize,
    };
    use core_store::postgres::fixture::{Database, call, isolated};
    use core_wire::{
        internal::{RouteTarget, Target},
        public::RouteId,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    struct TestGrant {
        wid: Uuid,
        principal: Principal,
        session: Option<String>,
    }
    impl GrantVerifier for TestGrant {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.wid,
                    target: Target::Workspace,
                },
                self.principal.clone(),
                Default::default(),
                1,
                self.session.as_ref().map(|id| Session {
                    id: id.clone(),
                    version: 1,
                }),
            ))
        }
    }

    async fn ctx_for(wid: Uuid, principal: Principal, session: Option<&str>) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let sess = session.map(|id| Session {
            id: id.to_owned(),
            version: 1,
        });
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            sess.as_ref(),
            "POST /api/cli-agents/translate".into(),
            "/api/cli-agents/translate",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        TestGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(
            proof.signed(),
            "POST",
            RouteId("/api/cli-agents/translate"),
            &call(),
        )
        .await
        .unwrap()
    }

    async fn seed_model(
        db: &Database,
        store: &PgStore,
        job: &WorkspaceContext,
        cipher: &WorkspaceCipher,
        provider: &str,
        endpoint: &str,
        model: &str,
    ) {
        let fence = job.claim(store, &call()).await.unwrap();
        let encrypted = cipher.encrypt("SYNTHETIC_TRANSLATE_KEY_123456").unwrap();
        db.seed(
            store,
            job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid()) ON CONFLICT DO NOTHING;
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active') ON CONFLICT DO NOTHING;
                 INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active') ON CONFLICT DO NOTHING;
                 INSERT INTO app.secrets(wid,id,ciphertext)
                   VALUES(app.current_wid(),'tr-key','{encrypted}')
                   ON CONFLICT(wid,id) DO UPDATE SET ciphertext=excluded.ciphertext;
                 INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                   VALUES(app.current_wid(),'default','personal','local-owner','Translate','{provider}','{endpoint}','tr-key','{model}','active',1,true,true,1)
                   ON CONFLICT(wid,id) DO UPDATE SET provider_id=excluded.provider_id,endpoint=excluded.endpoint,default_model=excluded.default_model,enabled=true,status='active',version=app.model_connections.version+1;"
            ),
        )
        .await;
    }

    #[tokio::test]
    async fn translation_availability_invoke_usage_and_receipts() {
        isolated(|db| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let owner = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-owner"),
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[17; 32], None).unwrap());
            let calls = Arc::new(AtomicUsize::new(0));
            let fail_mode = Arc::new(AtomicUsize::new(0));
            let hit = calls.clone();
            let mode = fail_mode.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move |Json(body): Json<Value>| {
                        let hit = hit.clone();
                        let mode = mode.clone();
                        async move {
                            hit.fetch_add(1, Ordering::SeqCst);
                            match mode.load(Ordering::SeqCst) {
                                1 => (StatusCode::UNAUTHORIZED, Json(json!({"error":"bad key"}))),
                                2 => (StatusCode::BAD_GATEWAY, Json(json!({}))),
                                _ => {
                                    assert_eq!(body["stream"], false);
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "打开 [[NEX_0]] 继续处理"}}],
                                            "usage": {"prompt_tokens": 42, "completion_tokens": 11, "prompt_tokens_details": {"cached_tokens": 5}}
                                        })),
                                    )
                                }
                            }
                        }
                    }),
                );
                axum::serve(listener, app).await.unwrap();
            });

            seed_model(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-4o").await;
            let selection = json!({"connectionId": "default", "model": "gpt-4o"});
            let chat: Arc<ChatServices> =
                Arc::new(core_store::domains::conversations::fixture::Local);

            // Public policy blocks loopback before any model call.
            let public_port = CliAssistance::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Network::Public { exceptions: vec![] },
                chat.clone(),
            );
            assert!(
                !public_port
                    .available(&owner, &selection, &call())
                    .await
                    .unwrap()
            );

            let port = CliAssistance::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Network::Local,
                chat,
            );
            assert!(port.available(&owner, &selection, &call()).await.unwrap());
            assert!(
                !port
                    .available(&owner, &json!({"connectionId": "default"}), &call())
                    .await
                    .unwrap()
            );

            // Unimplemented kinds & automation lease fail closed.
            assert_eq!(
                port.automation_lease(&job, &call()).await.err(),
                Some(CoreError::MissingService)
            );
            let retired_task = Task {
                attempt: 1,
                kind: "summary".into(),
                source: "sum-1".into(),
                key: "d:pi:s1".into(),
                input: json!({}),
                reconcile: false,
            };
            assert_eq!(
                port.perform(&owner, &retired_task, &call()).await,
                Err(CoreError::MissingService)
            );
            assert_eq!(
                port.receipt(&owner, "summary", "sum-1", &call()).await,
                Err(CoreError::MissingService)
            );

            // Auto-translation judge returns configured=false so rule fallback runs cleanly.
            let judge_task = Task {
                attempt: 1,
                kind: "translation".into(),
                source: "judge-1".into(),
                key: "d:pi:s1".into(),
                input: json!({"purpose": "agentTranslation", "parts": ["Open file.rs"], "han": 0}),
                reconcile: false,
            };
            assert_eq!(
                port.perform(&owner, &judge_task, &call()).await.unwrap(),
                json!({"configured": false})
            );

            // Successful translation call records exact usage once and blocks duplicate source id.
            let make_task = |source: &str| Task {
                attempt: 1,
                kind: "translation".into(),
                source: source.into(),
                key: "d:pi:s1".into(),
                input: json!({
                    "purpose": "translate",
                    "selection": selection,
                    "instruction": "Translate to Chinese",
                    "content": "<source>\nOpen [[NEX_0]] to continue\n</source>",
                    "maxOutput": 4096
                }),
                reconcile: false,
            };
            let ok_task = make_task("part-ok");
            let reply = port.perform(&owner, &ok_task, &call()).await.unwrap();
            assert_eq!(reply["text"], "打开 [[NEX_0]] 继续处理");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                port.perform(&owner, &ok_task, &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let row: (String, String, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT purpose, status, input_tokens, output_tokens, cache_read
                 FROM app.cli_next_step_usage WHERE wid=$1 AND id='part-ok'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(
                row,
                ("cli-translation".into(), "succeeded".into(), Some(42), Some(11), Some(5))
            );

            // Definite 401 failure records `failed` usage and yields a definite failure receipt.
            fail_mode.store(1, Ordering::SeqCst);
            let fail_task = make_task("part-fail");
            assert_eq!(
                port.perform(&owner, &fail_task, &call()).await,
                Err(CoreError::Invalid)
            );
            assert_eq!(
                port.receipt(&job, "translation", "part-fail", &call()).await,
                Err(CoreError::Invalid)
            );

            // 502 uncertain outcome records `unknown` usage and fails closed on receipt lookup.
            fail_mode.store(2, Ordering::SeqCst);
            let unk_task = make_task("part-unk");
            assert_eq!(
                port.perform(&owner, &unk_task, &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(
                port.receipt(&job, "translation", "part-unk", &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(
                port.receipt(&job, "translation", "missing-part", &call()).await,
                Err(CoreError::NotFound)
            );

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn fork_topic_idempotency_anchor_checks_and_triage_wiring() {
        isolated(|db| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let owner = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-owner"),
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[23; 32], None).unwrap());
            let triage_mode = Arc::new(AtomicUsize::new(0));
            let mode = triage_mode.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move || {
                        let mode = mode.clone();
                        async move {
                            match mode.load(Ordering::SeqCst) {
                                1 => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "not valid json"}}],
                                        "usage": {"prompt_tokens": 15, "completion_tokens": 5}
                                    })),
                                ),
                                2 => (StatusCode::BAD_GATEWAY, Json(json!({}))),
                                _ => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "{\"state\":\"blocked\",\"on\":\"user\",\"questions\":[{\"question\":\"是否继续发布？\",\"options\":[\"继续\",\"取消\"]}]}"}}],
                                        "usage": {"prompt_tokens": 30, "completion_tokens": 12, "prompt_tokens_details": {"cached_tokens": 4}}
                                    })),
                                ),
                            }
                        }
                    }),
                );
                axum::serve(listener, app).await.unwrap();
            });

            seed_model(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-4o").await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let assistant_item = cipher
                .encrypt_json(&json!({"id": "a1", "kind": "assistant", "text": "已定位问题"}))
                .unwrap();
            let user_item = cipher
                .encrypt_json(&json!({"id": "u1", "kind": "user", "text": "请检查"}))
                .unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status,created_at)
                       VALUES(app.current_wid(),'bot-1','personal','local-owner','助手','active',1)
                       ON CONFLICT(wid,id) DO NOTHING;
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                       VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','/cfg','/repo','修复登录','idle',10,1,10);
                     INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
                       VALUES(app.current_wid(),'dev1:pi:s1','u1',1,1,1,'{user_item}'),
                             (app.current_wid(),'dev1:pi:s1','a1',2,2,1,'{assistant_item}');"
                ),
            )
            .await;

            let chat: Arc<ChatServices> =
                Arc::new(core_store::domains::conversations::fixture::Local);
            let port = CliAssistance::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Network::Local,
                chat,
            );

            // Message-anchored fork creates private topic + Notice event without starting a task.
            let msg_fork = Task {
                attempt: 1,
                kind: "fork".into(),
                source: "user:fork-message:req-1".into(),
                key: "dev1:pi:s1".into(),
                input: json!({
                    "botId": "bot-1",
                    "actor": "sess-owner",
                    "topicTitle": "Agent：修复登录",
                    "sourceContext": {"kind": "cli-agent", "key": "dev1:pi:s1", "engine": "pi", "title": "修复登录", "cwd": "/repo", "itemId": "a1"},
                    "context": "这是从 Agent 会话「修复登录」（/repo）分出来的对话摘要，最新的在前。",
                    "summary": "助手：已定位问题\n用户：请检查",
                    "itemId": "a1",
                    "anchorSource": "db"
                }),
                reconcile: false,
            };
            let first = port.perform(&owner, &msg_fork, &call()).await.unwrap();
            let conv_id = first["conversationId"].as_str().unwrap().to_owned();
            assert_eq!(first["botId"], "bot-1");
            // Idempotent replay returns exact same topic; receipt lookup never duplicates.
            assert_eq!(port.perform(&owner, &msg_fork, &call()).await.unwrap(), first);
            assert_eq!(
                port.receipt(&job, "fork", "user:fork-message:req-1", &call())
                    .await
                    .unwrap(),
                first
            );
            assert_eq!(
                port.receipt(&job, "fork", "missing-fork", &call()).await,
                Err(CoreError::NotFound)
            );
            let task_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.tasks WHERE wid=$1 AND conversation_id=$2",
            )
            .bind(db.wid)
            .bind(&conv_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(task_count, 0);
            let notice_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.session_event
                 WHERE wid=$1 AND conversation_id=$2 AND seq=1 AND kind='notice' AND source_ref LIKE 'message:%'",
            )
            .bind(db.wid)
            .bind(&conv_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(notice_count, 1);

            // Non-assistant anchor is rejected via cli_source check.
            let bad_anchor = Task {
                attempt: 1,
                kind: "fork".into(),
                source: "user:fork-message:req-bad".into(),
                key: "dev1:pi:s1".into(),
                input: json!({
                    "botId": "bot-1",
                    "actor": "sess-owner",
                    "topicTitle": "Agent：修复登录",
                    "sourceContext": {"kind": "cli-agent", "key": "dev1:pi:s1", "engine": "pi", "title": "修复登录", "cwd": "/repo", "itemId": "u1"},
                    "context": "这是从 Agent 会话「修复登录」（/repo）分出来的对话摘要，最新的在前。",
                    "summary": "用户：请检查",
                    "itemId": "u1",
                    "anchorSource": "db"
                }),
                reconcile: false,
            };
            assert_eq!(
                port.perform(&owner, &bad_anchor, &call()).await,
                Err(CoreError::NotFound)
            );

            // Whole-session fork starts a D07/D08 topic task.
            let full_fork = Task {
                attempt: 1,
                kind: "fork".into(),
                source: "user:fork:req-2".into(),
                key: "dev1:pi:s1".into(),
                input: json!({
                    "botId": "bot-1",
                    "actor": "sess-owner",
                    "topicTitle": "Agent：修复登录",
                    "sourceContext": {"kind": "cli-agent", "key": "dev1:pi:s1", "engine": "pi", "title": "修复登录", "cwd": "/repo"},
                    "context": "这是从 Agent 会话「修复登录」（/repo）分出来的对话摘要，最新的在前。",
                    "summary": "助手：已定位问题\n用户：请检查"
                }),
                reconcile: false,
            };
            let full = port.perform(&owner, &full_fork, &call()).await.unwrap();
            let full_conv = full["conversationId"].as_str().unwrap();
            let full_title: String = sqlx::query_scalar(
                "SELECT title FROM app.conversations WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(full_conv)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(full_title, "Agent：修复登录");
            let full_tasks: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.tasks WHERE wid=$1 AND conversation_id=$2",
            )
            .bind(db.wid)
            .bind(full_conv)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(full_tasks, 1);

            // C1 triage: model invocation, strict verdict + usage, fail-closed receipt & lease.
            assert_eq!(
                port.automation_lease(&job, &call()).await.err(),
                Some(CoreError::MissingService)
            );
            let triage_task = Task {
                attempt: 1,
                kind: "triage".into(),
                source: "supervision:act-1:triage".into(),
                key: "dev1:pi:s1".into(),
                input: json!({
                    "lastUserText": "检查上线准备",
                    "lastAssistantText": "所有检查已完成，请问是否继续发布还是先取消？",
                    "tools": ["Read", "Bash"],
                    "purpose": "cli-triage",
                    "timeoutMs": 45000,
                    "maxOutput": 600,
                    "reserved": true
                }),
                reconcile: false,
            };
            let verdict = port.perform(&job, &triage_task, &call()).await.unwrap();
            assert_eq!(verdict["state"], "blocked");
            assert_eq!(verdict["on"], "user");
            assert_eq!(verdict["usage"]["inputTokens"], 30);
            assert_eq!(verdict["usage"]["outputTokens"], 12);
            assert_eq!(verdict["usage"]["cacheRead"], 4);

            triage_mode.store(1, Ordering::SeqCst);
            let invalid = port.perform(&job, &triage_task, &call()).await.unwrap();
            assert_eq!(invalid["invalid"], true);
            assert_eq!(invalid["usage"]["inputTokens"], 15);

            // Uncertain 502 marks reserved cli-triage usage row as unknown and fails closed.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_book(&triage_task, "cli-triage", 700).await.unwrap();
            tx.commit().await.unwrap();
            triage_mode.store(2, Ordering::SeqCst);
            assert_eq!(
                port.perform(&job, &triage_task, &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(
                port.receipt(&job, "triage", "supervision:act-1:triage", &call())
                    .await,
                Err(CoreError::UnknownEffect)
            );

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn next_step_model_call_usage_low_reasoning_and_fail_closed_receipt() {
        isolated(|db| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[31; 32], None).unwrap());
            let mode = Arc::new(AtomicUsize::new(0));
            let server_mode = mode.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move |Json(body): Json<Value>| {
                        let server_mode = server_mode.clone();
                        async move {
                            assert_eq!(body["reasoning_effort"], "low");
                            assert_eq!(body["stream"], false);
                            match server_mode.load(Ordering::SeqCst) {
                                1 => (StatusCode::BAD_GATEWAY, Json(json!({}))),
                                _ => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "{\"suggestion\":\"运行单元测试\"}"}}],
                                        "usage": {"prompt_tokens": 80, "completion_tokens": 12, "prompt_tokens_details": {"cached_tokens": 10}}
                                    })),
                                ),
                            }
                        }
                    }),
                );
                axum::serve(listener, app).await.unwrap();
            });

            seed_model(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-5-mini").await;
            let chat: Arc<ChatServices> =
                Arc::new(core_store::domains::conversations::fixture::Local);
            let port = CliAssistance::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Network::Local,
                chat,
            );
            let fence = job.claim(&store, &call()).await.unwrap();

            let make_task = |source: &str, selection: Value| Task {
                attempt: 1,
                kind: "next_step".into(),
                source: source.into(),
                key: "dev1:pi:s1".into(),
                input: json!({
                    "selection": selection,
                    "purpose": "cli-next-step",
                    "instruction": "Predict next user prompt as JSON.",
                    "content": "<session_context><recent_messages><assistant>Fixed bug.</assistant></recent_messages></session_context>",
                    "maxOutput": 256,
                    "timeoutMs": 15000,
                    "reserved": true
                }),
                reconcile: false,
            };

            // Successful next_step invocation uses low reasoning effort and returns text + usage.
            let ok_task = make_task(
                "ns-ok",
                json!({"connectionId": "default", "model": "gpt-5-mini"}),
            );
            let reply = port.perform(&job, &ok_task, &call()).await.unwrap();
            assert_eq!(reply["text"], "{\"suggestion\":\"运行单元测试\"}");
            assert_eq!(reply["usage"]["inputTokens"], 80);
            assert_eq!(reply["usage"]["outputTokens"], 12);
            assert_eq!(reply["usage"]["cacheRead"], 10);

            // Pre-send unavailable model cancels unsent reservation (0 reserved tokens) with definite failure receipt.
            let bad_task = make_task(
                "ns-unsent",
                json!({"connectionId": "missing", "model": "gpt-5-mini"}),
            );
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_book(&bad_task, "gpt-5-mini", 500).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                port.perform(&job, &bad_task, &call()).await,
                Err(CoreError::Invalid)
            );
            let unsent: (String, i64) = sqlx::query_as(
                "SELECT status, reserved_tokens FROM app.cli_next_step_usage WHERE wid=$1 AND id='ns-unsent'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(unsent, ("failed".into(), 0));
            assert_eq!(
                port.receipt(&job, "next_step", "ns-unsent", &call()).await,
                Err(CoreError::Invalid)
            );

            // 502 uncertain outcome marks reserved row unknown and fails closed on receipt lookup.
            let unk_task = make_task(
                "ns-unk",
                json!({"connectionId": "default", "model": "gpt-5-mini"}),
            );
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_book(&unk_task, "gpt-5-mini", 500).await.unwrap();
            tx.commit().await.unwrap();
            mode.store(1, Ordering::SeqCst);
            assert_eq!(
                port.perform(&job, &unk_task, &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(
                port.receipt(&job, "next_step", "ns-unk", &call()).await,
                Err(CoreError::UnknownEffect)
            );
            assert_eq!(
                port.receipt(&job, "next_step", "ns-missing", &call()).await,
                Err(CoreError::NotFound)
            );

            // Summary and supervision automation lease remain closed.
            assert_eq!(
                port.automation_lease(&job, &call()).await.err(),
                Some(CoreError::MissingService)
            );

            server.abort();
        })
        .await;
    }
}
