//! Assistant `connector.call` executors for MCP `tools/call` and GitHub REST API.
//! Tokens are resolved only after authorization, kept in `Zeroizing<String>`,
//! never logged, and scrubbed alongside vault masks before returning.
use super::*;
use core_domain::domains::{
    connectors::{github, provider::McpCredentials},
    todos::invalid,
    vault::Masks,
};
use core_store::postgres::PgStore;
use serde_json::Map;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

pub struct AssistantCall<'a> {
    pub store: &'a PgStore,
    pub ctx: &'a WorkspaceContext,
    pub vault: &'a VaultKey,
    pub connector_id: &'a str,
    pub version: i64,
    pub task: &'a str,
    pub tool: &'a str,
    pub params: &'a Value,
    pub cancel: &'a CancellationToken,
}

struct LiveCheck<'a> {
    store: &'a PgStore,
    ctx: &'a WorkspaceContext,
    connector_id: &'a str,
    version: i64,
    task: &'a str,
    cancel: &'a CancellationToken,
}

impl provider::McpCheck for LiveCheck<'_> {
    fn before_send(&self) -> Pending<'_, ()> {
        Box::pin(async move {
            if self.cancel.is_cancelled() {
                return Err(CoreError::Busy);
            }
            let mut tx = self.store.read(self.ctx).await?;
            if !tx.connector_task_live(self.task).await? {
                return Err(CoreError::Forbidden);
            }
            let row = tx.assistant_connector(self.connector_id).await?;
            if row["version"].as_i64() != Some(self.version) {
                return Err(invalid(CHANGED));
            }
            Ok(())
        })
    }
}

fn scrub_string(s: &str, token: &str, masks: &Masks) -> String {
    let without = if token.is_empty() {
        s.to_owned()
    } else {
        s.replace(token, "[redacted]")
    };
    masks.redact(&without)
}

fn scrub_value(value: Value, token: &str, masks: &Masks) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_string(&s, token, masks)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| scrub_value(v, token, masks))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(scrub_string(&k, token, masks), scrub_value(v, token, masks));
            }
            Value::Object(out)
        }
        other => other,
    }
}

impl Connectors {
    /// Execute one MCP `tools/call` outside any database transaction.
    /// Enforces `connector_url` + pinned DNS (`allow_private` = false in prod),
    /// rechecks live task/version before & after dispatch, and returns
    /// `CoreError::UnknownEffect` for any failure after the call was dispatched.
    pub async fn call_mcp(&self, req: AssistantCall<'_>) -> Result<Value> {
        let svc = self.services(req.vault);
        let mut tx = req.store.read(req.ctx).await?;
        if !tx.connector_task_live(req.task).await? {
            return Err(CoreError::Forbidden);
        }
        let target = tx
            .assistant_connector_target(&svc, req.connector_id, req.version, req.tool)
            .await?;
        drop(tx);
        if target.provider != "mcp" {
            return Err(invalid("连接器类型不匹配"));
        }
        let checked_url = connector_url(&json!(target.url), self.config.allow_private)?;
        let pinned =
            connector_addresses(&*self.transport, &checked_url, self.config.allow_private).await?;
        let live = LiveCheck {
            store: req.store,
            ctx: req.ctx,
            connector_id: req.connector_id,
            version: req.version,
            task: req.task,
            cancel: req.cancel,
        };
        let creds = McpCredentials::new(&checked_url, target.token.as_str())?.with_check(&live);
        let dispatched = AtomicBool::new(false);
        let call_fut = self.transport.mcp_call(provider::McpCall {
            url: &checked_url,
            transport: &target.transport,
            credentials: creds,
            pinned,
            tool: req.tool,
            arguments: req.params.clone(),
            dispatched: &dispatched,
        });
        let raw = tokio::select! {
            biased;
            () = req.cancel.cancelled() => {
                return Err(if dispatched.load(Ordering::SeqCst) {
                    CoreError::UnknownEffect
                } else {
                    CoreError::Busy
                });
            }
            res = call_fut => match res {
                Ok(v) => v,
                Err(_) if dispatched.load(Ordering::SeqCst) => return Err(CoreError::UnknownEffect),
                Err(e @ CoreError::Legacy { .. }) => return Err(e),
                Err(_) => return Err(invalid("连接器连接失败或授权已变化，未发送工具调用。")),
            }
        };
        let Some(content) = raw["content"].as_array() else {
            return Err(CoreError::UnknownEffect);
        };
        let mut tx = req.store.read(req.ctx).await?;
        let still_live = tx.connector_task_live(req.task).await?;
        let still_same = tx
            .assistant_connector(req.connector_id)
            .await
            .ok()
            .and_then(|r| r["version"].as_i64())
            == Some(req.version);
        if !still_live || !still_same {
            return Err(CoreError::UnknownEffect);
        }
        let masks = tx.vault_masks(req.vault).await?;
        drop(tx);

        let token = target.token.as_str();
        let text = content
            .iter()
            .filter_map(|item| {
                if item["type"] == "text" {
                    item["text"]
                        .as_str()
                        .map(|t| scrub_string(t, token, &masks))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut images = Vec::new();
        for item in content {
            if images.len() >= 2 {
                break;
            }
            if item["type"] != "image" {
                continue;
            }
            let Some(mime) = item["mimeType"]
                .as_str()
                .filter(|m| matches!(*m, "image/png" | "image/jpeg" | "image/webp"))
            else {
                continue;
            };
            let Some(data) = item["data"].as_str() else {
                continue;
            };
            let tainted = (!token.is_empty() && data.contains(token)) || masks.contains(data);
            if !tainted {
                images.push(json!({"type": "image", "data": data, "mimeType": mime}));
            }
        }
        let mut out = json!({
            "text": text,
            "images": images,
            "isError": raw["isError"] == true,
        });
        if let Some(structured) = raw.get("structuredContent").filter(|v| !v.is_null()) {
            out["structured"] = scrub_value(structured.clone(), token, &masks);
        }
        Ok(out)
    }

    /// Execute one of the 18 GitHub REST API assistant tools outside any DB transaction.
    /// Write tools mark `dispatched` before POST/PUT so timeout or disconnect yields
    /// `CoreError::UnknownEffect` without auto-retrying.
    pub async fn call_github(&self, req: AssistantCall<'_>) -> Result<Value> {
        github::validate(req.tool, req.params)?;
        let svc = self.services(req.vault);
        let mut tx = req.store.read(req.ctx).await?;
        if !tx.connector_task_live(req.task).await? {
            return Err(CoreError::Forbidden);
        }
        let target = tx
            .assistant_connector_target(&svc, req.connector_id, req.version, req.tool)
            .await?;
        if target.provider != "github" {
            return Err(invalid("连接器类型不匹配"));
        }
        let webhook = if req.tool == "github.webhook.create" {
            let mid = req.params["monitorId"]
                .as_str()
                .ok_or_else(|| invalid("标识无效"))?;
            let repo = req.params["repo"]
                .as_str()
                .ok_or_else(|| invalid("仓库格式须为 owner/name"))?;
            Some(
                tx.assistant_webhook_config(&svc, req.connector_id, mid, repo)
                    .await?,
            )
        } else {
            None
        };
        drop(tx);

        let origin = (!self.config.origin.trim().is_empty()).then_some(self.config.origin.as_str());
        let webhook_ref = webhook
            .as_ref()
            .map(|(url, secret)| (url.as_str(), secret.as_str()));
        let dispatched = AtomicBool::new(false);
        let is_write = github::is_write_tool(req.tool);
        let fut = github::call(
            &*self.transport,
            req.tool,
            req.params,
            target.token.as_str(),
            origin,
            webhook_ref,
            &dispatched,
        );
        let result = tokio::select! {
            biased;
            () = req.cancel.cancelled() => {
                return Err(if dispatched.load(Ordering::SeqCst) {
                    CoreError::UnknownEffect
                } else {
                    CoreError::Busy
                });
            }
            timed = timeout(Duration::from_secs(45), fut) => match timed {
                Ok(Ok(v)) => v,
                Ok(Err(e @ CoreError::UnknownEffect)) => return Err(e),
                Ok(Err(e @ CoreError::Legacy { .. })) => return Err(e),
                Ok(Err(e)) => {
                    return Err(if is_write && dispatched.load(Ordering::SeqCst) {
                        CoreError::UnknownEffect
                    } else {
                        e
                    });
                }
                Err(_) => {
                    return Err(if dispatched.load(Ordering::SeqCst) {
                        CoreError::UnknownEffect
                    } else {
                        CoreError::Timeout
                    });
                }
            }
        };
        let mut tx = req.store.read(req.ctx).await?;
        let still_live = tx.connector_task_live(req.task).await?;
        let still_same = tx
            .assistant_connector(req.connector_id)
            .await
            .ok()
            .and_then(|r| r["version"].as_i64())
            == Some(req.version);
        if !still_live || !still_same {
            return Err(if is_write {
                CoreError::UnknownEffect
            } else {
                invalid(CHANGED)
            });
        }
        let masks = tx.vault_masks(req.vault).await?;
        drop(tx);

        let masked = masks.mask_deep(&result).0;
        Ok(json!({
            "text": masked.to_string(),
            "structured": masked,
            "isError": false,
        }))
    }
}
