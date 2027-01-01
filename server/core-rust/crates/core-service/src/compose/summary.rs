//! Shared model transport and accounting for approval review and knowledge tasks.
//! The former Stock history client is only compiled with its fixtures.
pub(super) mod approval;
pub(super) mod knowledge;
pub(super) mod translation;
pub(super) mod triage;
use crate::domains::models::provider;
use core_domain::domains::runtime::estimate_text;
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::models::{
        self, Bot,
        network::{self, Network, Purpose, Url},
    },
    legacy_crypto::WorkspaceCipher,
};
#[cfg(test)]
use core_domain::{
    access::WorkspaceId,
    domains::{finance::Reply, models::limits::Scope},
    ports::Call,
};
use core_store::{Store, domains::models::Receipt, postgres::PgStore};
#[cfg(test)]
use core_store::{WriteTx, domains::models::Reservation};
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
#[cfg(test)]
use tokio::time::Instant;
#[cfg(test)]
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SAFE_TOKENS: i64 = 9_007_199_254_740_991;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(27);

pub(super) struct Summary {
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    network: Network,
}

impl Summary {
    pub(super) fn new(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        network: Network,
    ) -> Self {
        Self {
            store,
            job,
            cipher,
            network,
        }
    }

    #[cfg(test)]
    pub(super) fn complete<'a>(
        &'a self,
        wid: WorkspaceId,
        conversation: &'a str,
        instruction: &'a str,
        source: Value,
        max_output: i64,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            self.run(wid, conversation, instruction, source, max_output)
                .await
        })
    }

    #[cfg(test)]
    async fn run(
        &self,
        wid: WorkspaceId,
        conversation: &str,
        instruction: &str,
        source: Value,
        max_output: i64,
    ) -> Result<String> {
        if wid != self.job.wid() {
            return Err(CoreError::Forbidden);
        }
        if conversation.trim().is_empty()
            || instruction.trim().is_empty()
            || !(1..=4096).contains(&max_output)
            || source.as_array().is_none_or(Vec::is_empty)
        {
            return Err(CoreError::Invalid);
        }
        let content = serde_json::to_string(&source).map_err(|_| CoreError::Invalid)?;

        let mut read = self.store.read(&self.job).await?;
        let (bot_id, conn_id) = read.stock_owner(conversation).await?;
        let config = read
            .task_model(
                &self.cipher,
                &Bot {
                    id: &bot_id,
                    connection: conn_id.as_deref(),
                    external: false,
                },
                None,
                None,
            )
            .await?;
        drop(read);

        let maximum = max_output
            .min(config.max_output_tokens)
            .min(config.context_window / 4);
        if maximum <= 0 {
            return Err(CoreError::Invalid);
        }
        let input_est = estimate_text(instruction) + estimate_text(&content) + 128;
        let reserved = input_est + maximum;
        if input_est + maximum > config.context_window - 256 {
            return Err(models::fail("待整理内容超出模型窗口，请选择更大窗口的模型"));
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
        )?;
        let payload = build_payload(
            anthropic,
            &config.selection.model,
            instruction,
            &content,
            maximum,
        );

        // Validate DNS and construct the request before reserving usage.
        let http = provider::client(&self.network, &url, Purpose::List).await?;
        let prepared = build_request(&http, url, anthropic, &config.api_key, &payload)?;
        drop(config.api_key);

        let revoked = self.store.revoked();
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let claim_call = Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: revoked.child_token(),
        };
        let fence = self.job.claim(&self.store, &claim_call).await?;
        let invoice = Uuid::new_v4().to_string();

        let mut tx = self.store.write(&self.job, &fence).await?;
        let (locked_bot, _) = tx.stock_owner(conversation).await?;
        if locked_bot != bot_id {
            return Err(CoreError::Conflict);
        }
        let reserved_new = tx
            .reserve_usage(Reservation {
                request: &invoice,
                bot: &bot_id,
                task: None,
                conversation: Some(conversation),
                purpose: "compact",
                model: &config.selection.model,
                tokens: reserved,
            })
            .await?;
        if !reserved_new {
            return Err(CoreError::Conflict);
        }
        tx.commit().await?;

        if let Err(err) = self.store.validate(&self.job, &fence).await {
            if err != CoreError::StaleFence
                && let Ok(mut undo) = self.store.write(&self.job, &fence).await
                && undo.cancel_unsent_usage(&invoice).await.is_ok()
            {
                let _ = undo.commit().await;
            }
            return Err(err);
        }

        let outcome = tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            res = tokio::time::timeout(REQUEST_TIMEOUT, send_once(http, prepared, anthropic)) => {
                match res {
                    Ok(outcome) => outcome,
                    Err(_) => SendOutcome::Unknown,
                }
            }
        };

        let scope = Scope {
            provider: config.selection.provider,
            endpoint: config.selection.endpoint,
            model: config.selection.model,
        };

        match outcome {
            SendOutcome::NotSent(err) => {
                if let Ok(mut tx) = self.store.write(&self.job, &fence).await
                    && tx.cancel_unsent_usage(&invoice).await.is_ok()
                {
                    let _ = tx.commit().await;
                }
                Err(err)
            }
            SendOutcome::Failed(err) => {
                let mut tx = self.store.write(&self.job, &fence).await?;
                tx.finish_usage(
                    &invoice,
                    Receipt {
                        status: "failed",
                        input: None,
                        output: None,
                        read: None,
                        write: None,
                    },
                    None,
                )
                .await?;
                tx.commit().await?;
                Err(err)
            }
            SendOutcome::Unknown => {
                if let Ok(mut tx) = self.store.write(&self.job, &fence).await
                    && tx
                        .finish_usage(
                            &invoice,
                            Receipt {
                                status: "unknown",
                                input: None,
                                output: None,
                                read: None,
                                write: None,
                            },
                            None,
                        )
                        .await
                        .is_ok()
                {
                    let _ = tx.commit().await;
                }
                Err(CoreError::UnknownEffect)
            }
            SendOutcome::Invalid(usage) => {
                let mut tx = self.store.write(&self.job, &fence).await?;
                tx.finish_usage(
                    &invoice,
                    Receipt {
                        status: "invalid",
                        input: usage.input,
                        output: usage.output,
                        read: usage.read,
                        write: usage.write,
                    },
                    None,
                )
                .await?;
                tx.commit().await?;
                Err(models::fail("模型整理未完整结束，原文已保留"))
            }
            SendOutcome::Succeeded(text, usage) => {
                let mut tx = self.store.write(&self.job, &fence).await?;
                tx.finish_usage(
                    &invoice,
                    Receipt {
                        status: "succeeded",
                        input: usage.input,
                        output: usage.output,
                        read: usage.read,
                        write: usage.write,
                    },
                    Some((&scope, input_est)),
                )
                .await?;
                tx.commit().await?;
                Ok(text)
            }
        }
    }
}

#[derive(Default)]
struct UsageCounts {
    input: Option<i64>,
    output: Option<i64>,
    read: Option<i64>,
    write: Option<i64>,
}

enum SendOutcome {
    NotSent(CoreError),
    Failed(CoreError),
    Unknown,
    Invalid(UsageCounts),
    Succeeded(String, UsageCounts),
}

fn prefers_max_completion_tokens(model: &str) -> bool {
    let tail = model.rsplit('/').next().unwrap_or(model);
    let bytes = tail.as_bytes();
    matches!(bytes.first(), Some(b'o' | b'O'))
        && matches!(bytes.get(1), Some(b'1' | b'3' | b'4'))
        && matches!(bytes.get(2), None | Some(b'-' | b'.'))
}

fn completion_url(provider: &str, endpoint: &str, network: &Network) -> Result<Url> {
    let base = network::endpoint(&json!(endpoint), network, Purpose::List)?;
    let mut url = Url::parse(&base).map_err(|_| CoreError::Invalid)?;
    let trimmed = url.path().trim_end_matches('/');
    let suffix = match provider {
        "anthropic" => {
            if trimmed.ends_with("/v1") {
                "/messages"
            } else {
                "/v1/messages"
            }
        }
        "openai" => {
            if trimmed.is_empty() {
                "/v1/chat/completions"
            } else {
                "/chat/completions"
            }
        }
        _ => return Err(CoreError::Invalid),
    };
    url.set_path(&format!("{trimmed}{suffix}"));
    Ok(url)
}

fn build_payload(
    anthropic: bool,
    model: &str,
    instruction: &str,
    content: &str,
    maximum: i64,
) -> Value {
    if anthropic {
        json!({
            "model": model,
            "system": instruction,
            "messages": [{"role": "user", "content": [{"type": "text", "text": content}]}],
            "max_tokens": maximum,
        })
    } else if prefers_max_completion_tokens(model) {
        json!({
            "model": model,
            "messages": [
                {"role": "system", "content": instruction},
                {"role": "user", "content": content},
            ],
            "max_completion_tokens": maximum,
            "stream": false,
        })
    } else {
        json!({
            "model": model,
            "messages": [
                {"role": "system", "content": instruction},
                {"role": "user", "content": content},
            ],
            "max_tokens": maximum,
            "stream": false,
        })
    }
}

fn secret_header(value: &str) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(value).map_err(|_| models::fail("API Key 格式无效"))?;
    header.set_sensitive(true);
    Ok(header)
}

fn build_request(
    http: &reqwest::Client,
    url: Url,
    anthropic: bool,
    api_key: &Zeroizing<String>,
    payload: &Value,
) -> Result<reqwest::Request> {
    let builder = http
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .body(payload.to_string());
    let builder = if anthropic {
        builder
            .header("x-api-key", secret_header(api_key.as_str())?)
            .header("anthropic-version", "2023-06-01")
    } else {
        let bearer = Zeroizing::new(format!("Bearer {}", api_key.as_str()));
        builder.header("Authorization", secret_header(bearer.as_str())?)
    };
    builder
        .build()
        .map_err(|_| models::fail("无法构建模型请求"))
}

fn count(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| (0..=MAX_SAFE_TOKENS).contains(n))
}

fn extract_usage(anthropic: bool, raw: &Value) -> UsageCounts {
    let usage = &raw["usage"];
    if anthropic {
        let read = count(&usage["cache_read_input_tokens"]);
        let write = count(&usage["cache_creation_input_tokens"]);
        let base = count(&usage["input_tokens"]);
        let input = base.map(|b| {
            b.saturating_add(read.unwrap_or(0))
                .saturating_add(write.unwrap_or(0))
        });
        UsageCounts {
            input,
            output: count(&usage["output_tokens"]),
            read,
            write,
        }
    } else {
        UsageCounts {
            input: count(&usage["prompt_tokens"]),
            output: count(&usage["completion_tokens"]),
            read: count(&usage["prompt_tokens_details"]["cached_tokens"]),
            write: count(&usage["prompt_tokens_details"]["cache_creation_tokens"]),
        }
    }
}

fn parse_reply(anthropic: bool, raw: &Value) -> SendOutcome {
    let usage = extract_usage(anthropic, raw);
    if anthropic {
        let Some(parts) = raw["content"].as_array() else {
            return SendOutcome::Unknown;
        };
        if parts.iter().any(|p| p["type"] == "tool_use") {
            return SendOutcome::Invalid(usage);
        }
        let text: String = parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect();
        let stop = raw["stop_reason"].as_str();
        if matches!(stop, Some("end_turn" | "stop_sequence" | "stop") | None)
            && !text.trim().is_empty()
        {
            SendOutcome::Succeeded(text, usage)
        } else {
            SendOutcome::Invalid(usage)
        }
    } else {
        if raw["base_resp"]["status_code"]
            .as_i64()
            .is_some_and(|code| code != 0)
        {
            return SendOutcome::Invalid(usage);
        }
        let Some(choice) = raw["choices"].as_array().and_then(|a| a.first()) else {
            return SendOutcome::Unknown;
        };
        let has_tools = choice["message"]
            .get("tool_calls")
            .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
        if has_tools {
            return SendOutcome::Invalid(usage);
        }
        let finish = choice["finish_reason"].as_str();
        let written = choice["message"]["content"].as_str();
        if finish == Some("stop")
            && let Some(text) = written.filter(|s| !s.trim().is_empty())
        {
            SendOutcome::Succeeded(text.to_owned(), usage)
        } else {
            SendOutcome::Invalid(usage)
        }
    }
}

async fn send_once(
    http: reqwest::Client,
    request: reqwest::Request,
    anthropic: bool,
) -> SendOutcome {
    send_observed(http, request, anthropic, &mut ResponseTiming::default()).await
}

#[derive(Default)]
struct ResponseTiming {
    headers_ms: Option<u128>,
    http_status: Option<u16>,
    transport_timeout: bool,
}

async fn send_observed(
    http: reqwest::Client,
    request: reqwest::Request,
    anthropic: bool,
    timing: &mut ResponseTiming,
) -> SendOutcome {
    let started = std::time::Instant::now();
    let response = match http.execute(request).await {
        Ok(resp) => resp,
        Err(err) => {
            timing.transport_timeout = err.is_timeout();
            if err.is_connect() && !err.is_timeout() {
                return SendOutcome::NotSent(models::fail("无法连接模型服务"));
            }
            return SendOutcome::Unknown;
        }
    };
    let status = response.status();
    timing.headers_ms = Some(started.elapsed().as_millis());
    timing.http_status = Some(status.as_u16());
    if !status.is_success() {
        let code = status.as_u16();
        // Definite pre-billing rejections do not stay unknown; 5xx and gateway errors do.
        if matches!(code, 400 | 401 | 403 | 404 | 422 | 429) {
            return SendOutcome::Failed(models::fail(format!("模型服务返回 {code}")));
        }
        return SendOutcome::Unknown;
    }
    let bytes = match provider::read(
        response,
        MAX_RESPONSE_BYTES,
        "模型响应过大",
        "读取模型响应失败",
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(_) => return SendOutcome::Unknown,
    };
    let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
        return SendOutcome::Unknown;
    };
    parse_reply(anthropic, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use core_store::postgres::fixture::{Database, call, isolated};
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn seed_finance(
        db: &Database,
        store: &PgStore,
        ctx: &WorkspaceContext,
        cipher: &WorkspaceCipher,
        provider: &str,
        endpoint: &str,
        model: &str,
    ) -> String {
        let fence = ctx.claim(store, &call()).await.unwrap();
        let encrypted = cipher.encrypt("SYNTHETIC_API_KEY_123456").unwrap();
        db.seed(
            store,
            ctx,
            &fence,
            &format!(
                "INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.secrets(wid,id,ciphertext)
                   VALUES(app.current_wid(),'model-key','{encrypted}');
                 INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                   VALUES(app.current_wid(),'default','personal','local-owner','Test','{provider}','{endpoint}','model-key','{model}','active',1,true,true,1);
                 INSERT INTO app.bots(wid,id,owner_user_id,status,model_connection_id)
                   VALUES(app.current_wid(),'fin-bot','local-owner','active','default');
                 INSERT INTO app.agent_roles(wid,workspace_id,owner_user_id,role,bot_id)
                   VALUES(app.current_wid(),'personal','local-owner','finance_assistant','fin-bot');"
            ),
        )
        .await;
        let mut tx = store.write(ctx, &fence).await.unwrap();
        let conv = tx.open_conversation("fin-bot", "Stock").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            store,
            ctx,
            &fence,
            &format!(
                "INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                   VALUES(app.current_wid(),'{conv}','fin-bot','private','{{}}',1);
                 INSERT INTO app.stock_history_aliases(wid,scope_id,session_id,bot_id,conversation_id,deleted_at)
                   VALUES(app.current_wid(),'scope','legacy-1','fin-bot','{conv}',NULL);"
            ),
        )
        .await;
        conv
    }

    #[tokio::test]
    async fn openai_and_anthropic_summaries_record_usage_once() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = core_store::test_support::workspace(db.wid, 1);
            let cipher = Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap());
            let calls = Arc::new(AtomicUsize::new(0));
            let hit = calls.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new()
                    .route(
                        "/v1/chat/completions",
                        post({
                            let hit = hit.clone();
                            move |Json(body): Json<Value>| {
                                let hit = hit.clone();
                                async move {
                                    hit.fetch_add(1, Ordering::SeqCst);
                                    assert!(body.get("tools").is_none());
                                    assert_eq!(body["stream"], false);
                                    Json(json!({
                                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "精简摘要"}}],
                                        "usage": {
                                            "prompt_tokens": 120,
                                            "completion_tokens": 30,
                                            "prompt_tokens_details": {"cached_tokens": 20}
                                        }
                                    }))
                                }
                            }
                        }),
                    )
                    .route(
                        "/v1/messages",
                        post({
                            let hit = hit.clone();
                            move |Json(body): Json<Value>| {
                                let hit = hit.clone();
                                async move {
                                    hit.fetch_add(1, Ordering::SeqCst);
                                    assert!(body.get("tools").is_none());
                                    Json(json!({
                                        "content": [{"type": "text", "text": "Anthropic 摘要"}],
                                        "stop_reason": "end_turn",
                                        "usage": {
                                            "input_tokens": 100,
                                            "cache_read_input_tokens": 15,
                                            "cache_creation_input_tokens": 5,
                                            "output_tokens": 25
                                        }
                                    }))
                                }
                            }
                        }),
                    );
                axum::serve(listener, app).await.unwrap();
            });

            let conv = seed_finance(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-4o").await;
            let summary = Summary::new(store.clone(), job.clone(), cipher.clone(), Network::Local);
            let out = summary
                .complete(
                    db.wid,
                    &conv,
                    "压缩历史",
                    json!([{"ref":"entry:1","text":"讨论标的"}]),
                    512,
                )
                .await
                .unwrap();
            assert_eq!(out, "精简摘要");
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let row: (String, String, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT purpose, status, input_tokens, output_tokens, cache_read
                 FROM app.assistant_usage WHERE wid=$1 AND conversation_id=$2",
            )
            .bind(db.wid)
            .bind(&conv)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(row, ("compact".into(), "succeeded".into(), Some(120), Some(30), Some(20)));

            // Switch connection to anthropic and verify Messages API + cache accounting.
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.model_connections SET provider_id='anthropic', default_model='claude-3-7-sonnet'
                 WHERE wid=app.current_wid() AND id='default'",
            )
            .await;
            let out2 = summary
                .complete(
                    db.wid,
                    &conv,
                    "压缩历史",
                    json!([{"ref":"entry:1","text":"讨论标的"}]),
                    512,
                )
                .await
                .unwrap();
            assert_eq!(out2, "Anthropic 摘要");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            let anthropic_row: (String, Option<i64>, Option<i64>, Option<i64>, Option<i64>) =
                sqlx::query_as(
                    "SELECT status, input_tokens, output_tokens, cache_read, cache_write
                     FROM app.assistant_usage WHERE wid=$1 AND model='claude-3-7-sonnet'",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(
                anthropic_row,
                ("succeeded".into(), Some(120), Some(25), Some(15), Some(5))
            );
            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn unclear_outcome_marks_unknown_and_never_retries() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = core_store::test_support::workspace(db.wid, 1);
            let cipher = Arc::new(WorkspaceCipher::from_root(&[9; 32], None).unwrap());
            let calls = Arc::new(AtomicUsize::new(0));
            let hit = calls.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move || {
                        let hit = hit.clone();
                        async move {
                            hit.fetch_add(1, Ordering::SeqCst);
                            StatusCode::BAD_GATEWAY
                        }
                    }),
                );
                axum::serve(listener, app).await.unwrap();
            });

            let conv =
                seed_finance(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-4o").await;
            let summary = Summary::new(store.clone(), job.clone(), cipher, Network::Local);
            let err = summary
                .complete(
                    db.wid,
                    &conv,
                    "压缩历史",
                    json!([{"ref":"entry:1","text":"讨论标的"}]),
                    512,
                )
                .await
                .unwrap_err();
            assert_eq!(err, CoreError::UnknownEffect);
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let status: String = sqlx::query_scalar(
                "SELECT status FROM app.assistant_usage WHERE wid=$1 AND conversation_id=$2",
            )
            .bind(db.wid)
            .bind(&conv)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(status, "unknown");
            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn connection_refused_cancels_unsent_reservation_and_public_network_blocks_loopback() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job, _) = core_store::test_support::workspace(db.wid, 1);
            let cipher = Arc::new(WorkspaceCipher::from_root(&[11; 32], None).unwrap());
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let endpoint = format!("http://{}", socket.local_addr().unwrap());

            let conv =
                seed_finance(&db, &store, &job, &cipher, "openai", &endpoint, "gpt-4o").await;

            // Public network policy must reject loopback before reserving usage.
            let public_summary = Summary::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Network::Public { exceptions: vec![] },
            );
            assert!(
                public_summary
                    .complete(
                        db.wid,
                        &conv,
                        "压缩历史",
                        json!([{"ref":"entry:1","text":"讨论标的"}]),
                        512,
                    )
                    .await
                    .is_err()
            );

            // Local policy reaches connect-refused and cleans up the unsent row.
            let local_summary = Summary::new(store.clone(), job.clone(), cipher, Network::Local);
            assert!(
                local_summary
                    .complete(
                        db.wid,
                        &conv,
                        "压缩历史",
                        json!([{"ref":"entry:1","text":"讨论标的"}]),
                        512,
                    )
                    .await
                    .is_err()
            );
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.assistant_usage WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(count, 0);
        })
        .await;
    }

    #[test]
    fn completion_token_model_detection_matches_legacy_o_series() {
        assert!(prefers_max_completion_tokens("o1"));
        assert!(prefers_max_completion_tokens("openai/o3-mini"));
        assert!(prefers_max_completion_tokens("o4.1"));
        assert!(!prefers_max_completion_tokens("o2"));
        assert!(!prefers_max_completion_tokens("o10"));
        assert!(!prefers_max_completion_tokens("gpt-4o"));
    }
}
