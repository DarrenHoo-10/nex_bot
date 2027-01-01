use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, Outcome, PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::Principal,
    domains::{
        connectors::{
            monitor::{self, Hook},
            provider::{Completion, Task},
            *,
        },
        external_bots::{prefix, sha},
        jobs::{get, num},
        todos::{invalid, optional, text},
        vault::VaultKey,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod aggregation;
pub use aggregation::EnqueueOutcome;
mod mail;
mod monitors;
pub use monitors::HookAnswer;
mod oauth;
mod verification;
pub use verification::SessionVerification;
mod work;
pub use work::{ConnectorResult, SENDING};
pub struct ConnectorTarget {
    pub id: String,
    pub kind: String,
    pub provider: String,
    pub transport: String,
    pub url: String,
    pub version: i64,
    pub token: zeroize::Zeroizing<String>,
}
type Port = dyn Runtime<PgWrite, PgRead>;
pub struct Services<'a> {
    pub port: &'a Port,
    pub key: &'a VaultKey,
    pub config: &'a Config,
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn subject<M: Send>(tx: &PgTx<M>) -> Result<(String, i64)> {
    let s = owner(tx.context())?;
    Ok((
        s.id.clone(),
        i64::try_from(s.version).map_err(|_| CoreError::Unauthorized)?,
    ))
}
fn job<M: Send>(tx: &PgTx<M>) -> Result<()> {
    if !matches!(tx.context().principal(), Principal::Job(_)) {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
fn stamp(r: &Value) -> String {
    sha(r["credential"].as_str().unwrap_or(""))
}
fn refreshable(provider: &str, credentials: &Value) -> bool {
    provider == "gmail"
        || provider == "github"
            && credentials["refreshToken"]
                .as_str()
                .is_some_and(|t| !t.is_empty())
}
fn secret(svc: &Services<'_>, row: &Value, now: i64) -> Result<Value> {
    let p = get(row, "provider")?;
    let Some(encrypted) = row["credential"].as_str() else {
        return if p == "mcp" {
            Ok(json!(""))
        } else {
            Err(invalid(if p == "github" { GH_AUTH } else { GMAIL_AUTH }))
        };
    };
    let plain = svc.key.decrypt(encrypted)?;
    if p == "mcp" {
        return Ok(json!(plain.as_str()));
    }
    credential(p, plain.as_bytes(), now)
}
impl<M: Send> PgTx<M> {
    async fn connector_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    async fn connector(&mut self, id: &str) -> Result<Value> {
        self.read_connector(id, true).await
    }
    // Ordinary monitor reads must not serialize unrelated monitors on a shared account.
    async fn read_connector(&mut self, id: &str, update: bool) -> Result<Value> {
        let mut sql = String::from("SELECT to_jsonb(c) FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND kind NOT IN ('feishu','wecom','stock-finance')
 AND NOT EXISTS(SELECT FROM app.stock_finance_bindings b WHERE (b.wid,b.connector_id)=(c.wid,c.id))
 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.connector_id)=(c.wid,c.id))");
        if update {
            sql.push_str(" FOR UPDATE");
        }
        sqlx::query_scalar(&sql)
            .bind(self.context().wid())
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or_else(|| invalid("连接器不存在"))
    }
}
impl<M: Send> crate::postgres::PgTx<M> {
    /// Verify the target before doing DNS I/O outside the transaction.
    pub async fn connector_needs_dns(&mut self, data: &Value) -> Result<bool> {
        owner(self.context())?;
        let previous = if data["id"].is_null() || data["id"] == "" {
            None
        } else {
            Some(
                sqlx::query_as::<_, (String, String)>(
                    "SELECT provider,kind FROM app.personal_connectors
                WHERE wid=$1 AND id=$2 AND kind NOT IN ('wecom','feishu','stock-finance')
 AND NOT EXISTS(SELECT FROM app.stock_finance_bindings b WHERE b.wid=$1 AND b.connector_id=personal_connectors.id)
 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE h.wid=$1 AND h.connector_id=personal_connectors.id)",
                )
                .bind(self.context().wid())
                .bind(text(&data["id"], 100)?)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .ok_or_else(|| invalid("连接器不存在"))?,
            )
        };
        if let Some((provider, kind)) = previous {
            return Ok(kind != "stock-finance"
                && provider == "mcp"
                && data["provider"] != "github");
        }
        Ok(data["provider"] != "github")
    }
    pub async fn connectors(&mut self) -> Result<Vec<Value>> {
        owner(self.context())?;
        let mut rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'kind','mcp','provider',provider,'account',account,'name',name,'url',url,'transport',transport,
 'enabled',enabled=1,'version',version,'hasToken',credential IS NOT NULL,'tools',tools_json::jsonb,'checkedAt',checked_at,
 'error',nullif(error,''),'grants','[]'::jsonb)
 FROM app.personal_connectors WHERE wid=$1 AND kind NOT IN ('wecom','feishu','stock-finance')
 AND NOT EXISTS(SELECT FROM app.stock_finance_bindings b WHERE b.wid=$1 AND b.connector_id=personal_connectors.id)
 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE h.wid=$1 AND h.connector_id=personal_connectors.id) ORDER BY created_at,id")
 .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)?;
        for item in &mut rows {
            if let Some(error) = item["error"].as_str() {
                item["error"] = json!(core_domain::error::public_failure_text(
                    error,
                    "连接失败，请稍后重试"
                ));
            }
        }
        Ok(rows)
    }

    /// Only private Feishu and ordinary enabled connectors are visible.
    pub async fn assistant_connectors(&mut self) -> Result<Vec<Value>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            owner(self.context())?;
        }
        type Row = (
            String,
            String,
            Option<String>,
            i64,
            String,
            Option<String>,
            bool,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT c.id, c.name, c.account, c.version, c.tools_json,
                    CASE WHEN c.kind='feishu' THEN (
                        SELECT coalesce(nullif(b.name,''), nullif(a.bot_name,''), a.app_id)
                        FROM app.personal_feishu_apps a
                        LEFT JOIN app.bots b ON (b.wid, b.id) = (a.wid, a.bot_id)
                        WHERE a.wid=c.wid AND a.connector_id=c.id
                        LIMIT 1
                    ) END,c.kind='feishu'
             FROM app.personal_connectors c
             WHERE c.wid=$1 AND c.enabled=1 AND c.kind NOT IN ('wecom','stock-finance')
               AND NOT EXISTS(SELECT FROM app.stock_finance_bindings f WHERE (f.wid,f.connector_id)=(c.wid,c.id))
               AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.connector_id)=(c.wid,c.id))
               AND (c.kind<>'feishu' OR EXISTS(SELECT FROM app.personal_feishu_apps a
                 WHERE (a.wid,a.connector_id)=(c.wid,c.id) AND a.connection<>'disabled'
                 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.app_id)=(a.wid,a.app_id))))
               AND (c.provider='mcp' OR c.credential IS NOT NULL OR c.kind='feishu')
             ORDER BY c.created_at, c.id",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, name, account, version, tools_json, feishu_label, feishu) in rows {
            let suffix = account
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| feishu_label.as_deref().filter(|s| !s.is_empty()));
            let display = match suffix {
                Some(s) => format!("{name} ({s})"),
                None => name,
            };
            let parsed = serde_json::from_str::<Vec<Value>>(&tools_json).unwrap_or_default();
            let raw_tools = if feishu && parsed.is_empty() {
                core_domain::domains::feishu::builtin_tools()
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            } else {
                parsed
            };
            let tools: Vec<String> = raw_tools
                .into_iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .filter(|name| !feishu || name != "feishu_delivery")
                .collect();
            out.push(json!({"id": id, "name": display, "version": version, "tools": tools}));
        }
        Ok(out)
    }

    /// Secret-free connector metadata for `connector.tools` and `connector.call`.
    pub async fn assistant_connector(&mut self, id: &str) -> Result<Value> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            owner(self.context())?;
        }
        let id_val = json!(id);
        let id = text(&id_val, 100)?;
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'kind',kind,'provider',provider,'name',name,
                'version',version,'enabled',enabled=1,'hasToken',credential IS NOT NULL,
                'tools',tools_json::jsonb)
             FROM app.personal_connectors c
             WHERE c.wid=$1 AND c.id=$2 AND c.enabled=1 AND c.kind NOT IN ('wecom','stock-finance')
               AND NOT EXISTS(SELECT FROM app.stock_finance_bindings f WHERE (f.wid,f.connector_id)=(c.wid,c.id))
               AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.connector_id)=(c.wid,c.id))
               AND (c.kind<>'feishu' OR EXISTS(SELECT FROM app.personal_feishu_apps a
                 WHERE (a.wid,a.connector_id)=(c.wid,c.id) AND a.connection<>'disabled'
                 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.app_id)=(a.wid,a.app_id))))
               AND (c.provider='mcp' OR c.credential IS NOT NULL OR c.kind='feishu')",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let mut row = row.ok_or_else(|| invalid("连接器不存在或未启用"))?;
        if row["kind"] == "feishu"
            && let Some(tools) = row["tools"].as_array_mut()
        {
            if tools.is_empty()
                && let Some(defaults) = core_domain::domains::feishu::builtin_tools().as_array()
            {
                *tools = defaults.clone();
            }
            tools.retain(|tool| tool["name"] != "feishu_delivery");
        }
        Ok(row)
    }

    /// Monitor list for a GitHub connector (used by `connector.call` `monitor.list`).
    pub async fn assistant_connector_monitors(
        &mut self,
        connector_id: &str,
        repo: Option<&str>,
        bot_id: Option<&str>,
    ) -> Result<Vec<Value>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            owner(self.context())?;
        }
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM (
                SELECT id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,
                       ignore_branches_json,delivery,enabled,interval_seconds,
                       secret_enc IS NOT NULL AS has_secret,last_run_at,last_error,
                       version,created_at,legacy_seq
                FROM app.personal_connector_monitors
                WHERE wid=$1 AND connector_id=$2
                  AND ($3::text IS NULL OR bot_id=$3)
             ) m ORDER BY created_at, legacy_seq",
        )
        .bind(self.context().wid())
        .bind(connector_id)
        .bind(bot_id)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let repo_filter = repo.map(str::trim).filter(|s| !s.is_empty());
        let mut views = Vec::new();
        for row in &rows {
            let view = monitor::view(row);
            if let Some(target) = repo_filter
                && !view["repos"].as_array().is_some_and(|list| {
                    list.iter()
                        .any(|r| r.as_str().is_some_and(|s| s.eq_ignore_ascii_case(target)))
                })
            {
                continue;
            }
            views.push(view);
        }
        Ok(views)
    }

    /// Checks that an assistant task and its bot are still live and not forgotten.
    pub async fn connector_task_live(&mut self, task: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             WHERE t.wid=$1 AND t.id=$2 AND t.ended_at IS NULL AND b.status='active'
               AND t.owner_user_id='local-owner'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id))",
        )
        .bind(self.context().wid())
        .bind(task)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    /// Resolves an enabled connector's endpoint and decrypted credential ONLY after
    /// verifying version and tool membership. The returned token is zeroized on drop.
    pub async fn assistant_connector_target(
        &mut self,
        svc: &Services<'_>,
        id: &str,
        expected_version: i64,
        tool: &str,
    ) -> Result<ConnectorTarget> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            owner(self.context())?;
        }
        let now = self.connector_now().await?;
        let row: Value = sqlx::query_scalar(
            "SELECT to_jsonb(c) FROM app.personal_connectors c
             WHERE c.wid=$1 AND c.id=$2 AND c.enabled=1 AND c.kind NOT IN ('stock-finance','wecom')
               AND NOT EXISTS(SELECT FROM app.stock_finance_bindings f WHERE (f.wid,f.connector_id)=(c.wid,c.id))
               AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.connector_id)=(c.wid,c.id))",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| invalid("连接器不存在或已停用"))?;
        let version = num(&row, "version")?;
        if version != expected_version {
            return Err(invalid(CHANGED));
        }
        let tools_json = row["tools_json"].as_str().unwrap_or("[]");
        let has_tool = serde_json::from_str::<Vec<Value>>(tools_json)
            .unwrap_or_default()
            .iter()
            .any(|item| item["name"] == tool);
        if !has_tool {
            return Err(invalid("连接器未提供此工具"));
        }
        let provider = get(&row, "provider")?.to_owned();
        let kind = get(&row, "kind")?.to_owned();
        let transport = get(&row, "transport")?.to_owned();
        let url = row["url"].as_str().unwrap_or("").to_owned();
        let token = match provider.as_str() {
            "mcp" => {
                let plain = secret(svc, &row, now)?;
                zeroize::Zeroizing::new(plain.as_str().unwrap_or("").to_owned())
            }
            "github" => {
                let cred = secret(svc, &row, now)?;
                let tok = cred["accessToken"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid(GH_AUTH))?;
                zeroize::Zeroizing::new(tok.to_owned())
            }
            _ => zeroize::Zeroizing::new(String::new()),
        };
        Ok(ConnectorTarget {
            id: id.to_owned(),
            kind,
            provider,
            transport,
            url,
            version,
            token,
        })
    }

    /// Resolves a GitHub monitor's callback URL and decrypted webhook secret
    /// for `github.webhook.create` only after checking monitor ownership and repo binding.
    pub async fn assistant_webhook_config(
        &mut self,
        svc: &Services<'_>,
        connector_id: &str,
        monitor_id: &str,
        repo: &str,
    ) -> Result<(String, zeroize::Zeroizing<String>)> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            owner(self.context())?;
        }
        let row: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.personal_connector_monitors m WHERE m.wid=$1 AND m.id=$2",
        )
        .bind(self.context().wid())
        .bind(monitor_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| invalid("监视配置不存在"))?;
        let enabled = row["enabled"].as_i64() == Some(1);
        let secret_enc = row["secret_enc"].as_str().filter(|s| !s.is_empty());
        let view = monitor::view(&row);
        let watches = view["repos"].as_array().is_some_and(|list| {
            list.iter()
                .any(|r| r.as_str().is_some_and(|s| s.eq_ignore_ascii_case(repo)))
        });
        if row["connector_id"] != connector_id || !enabled || secret_enc.is_none() || !watches {
            return Err(invalid("监视未启用 Webhook 或未绑定该连接器及仓库"));
        }
        let url = webhook_url(&svc.config.origin, monitor_id)?;
        let plain = svc.key.decrypt(secret_enc.ok_or(CoreError::Internal)?)?;
        Ok((url, plain))
    }
}
impl PgWrite {
    /// Assistant `monitor.create` inside the caller's locked transaction.
    pub async fn assistant_monitor_create(
        &mut self,
        svc: &Services<'_>,
        connector_id: &str,
        bot_id: &str,
        repo: &str,
        delivery: &str,
    ) -> Result<Value> {
        job(self)?;
        if !monitor::repo_name(repo) {
            return Err(invalid("仓库格式须为 owner/name"));
        }
        if !matches!(delivery, "notify" | "task") {
            return Err(invalid("投递方式无效"));
        }
        let wid = self.context().wid();
        let now = self.connector_now().await?;
        let existing = self
            .assistant_connector_monitors(connector_id, Some(repo), Some(bot_id))
            .await?;
        if let Some(found) = existing.into_iter().find(|m| {
            m["enabled"] == true
                && m["webhookConfigured"] == true
                && m["delivery"] == delivery
                && m["repos"].as_array().is_some_and(|r| r.len() == 1)
        }) {
            return Ok(json!({"monitorId": found["id"], "created": false}));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.personal_connector_monitors WHERE wid=$1")
                .bind(wid)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        if count >= 20 {
            return Err(invalid("最多可建 20 个监视配置"));
        }
        let valid_conn: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.personal_connectors WHERE wid=$1 AND id=$2 AND enabled=1 AND provider='github')",
        )
        .bind(wid)
        .bind(connector_id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !valid_conn {
            return Err(invalid("监视必须挂在已启用的 GitHub 连接器上"));
        }
        let valid_bot: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' AND status='active' FOR SHARE)",
        )
        .bind(wid)
        .bind(bot_id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !valid_bot {
            return Err(invalid("投递目标助手不存在"));
        }
        let mid = core_domain::site::account::try_monitor_id()?;
        let raw_secret = core_domain::domains::external_bots::secret()?[..40].to_string();
        let encrypted = svc.key.encrypt(&raw_secret)?;
        sqlx::query(
            "INSERT INTO app.personal_connector_monitors
                (wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,interval_seconds,secret_enc,created_at)
             VALUES($1,$2,$3,$4,$5,$6,'mine','[]','[]',$7,300,$8,$9)",
        )
        .bind(wid)
        .bind(&mid)
        .bind(connector_id)
        .bind(bot_id)
        .bind(prefix(repo, 80))
        .bind(json!([repo]).to_string())
        .bind(delivery)
        .bind(encrypted)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        svc.port
            .route(self, RouteChange::Monitor(&mid, true))
            .await?;
        svc.port.audit(self, "monitor.save", &mid).await?;
        Ok(json!({"monitorId": mid, "created": true}))
    }
    pub async fn connector_command(
        &mut self,
        svc: &Services<'_>,
        action: &str,
        v: &Value,
    ) -> Result<Answer> {
        let session = subject(self)?;
        let wid = self.context().wid();
        let now = self.connector_now().await?;
        if !svc.port.session(self, &session.0, session.1).await? {
            return Err(CoreError::Unauthorized);
        }
        match action {
            "oauth/start" => return self.connector_begin(svc, v, session, now).await,
            "oauth/cancel" => {
                return self
                    .connector_cancel(svc, text(&v["id"], 100)?, session, now)
                    .await
                    .map(Answer::Done);
            }
            "grant" => return Ok(Answer::Done(json!({"ok":true}))),
            "save" => return self.connector_save(svc, v, now).await.map(Answer::Done),
            _ => {}
        }
        let id = text(&v["id"], 100)?;
        let row = self.connector(id).await?;
        if v["version"] != row["version"] {
            return Err(invalid(if matches!(action, "test" | "test-refreshed") {
                "连接器已变化，请刷新后测试"
            } else {
                CHANGED
            }));
        }
        let p = get(&row, "provider")?;
        match action {
            "toggle" => {
                let on = v["enabled"].as_bool().ok_or_else(|| invalid(CHANGED))?;
                sqlx::query("UPDATE app.personal_connectors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2").bind(wid).bind(id).bind(i64::from(on)).execute(self.connection()).await.map_err(db_error)?;
                if !on {
                    let monitors: Vec<String> = sqlx::query_scalar(
                        "SELECT id FROM app.personal_connector_monitors WHERE wid=$1 AND connector_id=$2",
                    )
                    .bind(wid)
                    .bind(id)
                    .fetch_all(self.connection())
                    .await
                    .map_err(db_error)?;
                    for m in monitors {
                        self.cancel_pending_auto_events_for_monitor(&m, now).await?;
                    }
                }
            }
            "delete" => {
                self.close_unknown_work(svc, id, None).await?;
                let mut reply = None;
                if p != "mcp" && row["credential"].is_string() {
                    // Damaged or legacy credentials cannot prevent local disconnection.
                    reply = Some(match secret(svc, &row, now) {
                        Ok(credential) => {
                            let data = json!({"credential":credential,"account":row["account"]});
                            Answer::Pending(
                                self.queue_connector(
                                    svc,
                                    work::Intent::connector("revoke", &row, &data)?,
                                    now,
                                )
                                .await?,
                            )
                        }
                        Err(_) => Answer::Done(warning(p)),
                    });
                }
                let monitors:Vec<String>=sqlx::query_scalar("SELECT id FROM app.personal_connector_monitors WHERE wid=$1 AND connector_id=$2").bind(wid).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
                for m in monitors {
                    self.close_unknown_work(svc, &m, Some("scan")).await?;
                    self.cancel_pending_auto_events_for_monitor(&m, now).await?;
                    svc.port
                        .route(self, RouteChange::Monitor(&m, false))
                        .await?
                }
                sqlx::query("DELETE FROM app.personal_connectors WHERE wid=$1 AND id=$2")
                    .bind(wid)
                    .bind(id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                if let Some(answer) = reply {
                    return Ok(answer);
                }
            }
            "test" | "test-refreshed" => {
                let c = secret(svc, &row, now)?;
                if action == "test"
                    && refreshable(p, &c)
                    && c["expiresAt"].as_i64().is_none_or(|t| t <= now + 60000)
                {
                    return self
                        .refresh_connector(svc, &row, now)
                        .await
                        .map(Answer::Refresh);
                }
                let ticket = self
                    .queue_connector(
                        svc,
                        work::Intent::connector(
                            "test",
                            &row,
                            &json!({"refreshed":action=="test-refreshed"}),
                        )?,
                        now,
                    )
                    .await?;
                return Ok(Answer::Pending(ticket));
            }
            _ => return Err(CoreError::NotFound),
        }
        Ok(Answer::Done(json!({"ok":true})))
    }
    async fn connector_save(&mut self, svc: &Services<'_>, v: &Value, now: i64) -> Result<Value> {
        let wid = self.context().wid();
        let prev = if !v["id"].is_null() && v["id"] != "" {
            self.connector(text(&v["id"], 100)?).await?
        } else {
            Value::Null
        };
        if prev["kind"] == "stock-finance" {
            return Err(invalid("金融服务地址和凭据由已绑定的 Stock 实例管理"));
        }
        if prev["provider"] == "gmail" {
            return Err(invalid("Gmail 连接请使用 Google 重新授权"));
        }
        let github = match v["provider"].as_str() {
            Some("github") => true,
            Some("mcp") => false,
            _ => prev["provider"] == "github",
        };
        if !prev.is_null() && github != (prev["provider"] == "github") {
            return Err(invalid(if github {
                "MCP 连接器不支持改为 GitHub，请移除后重新添加"
            } else {
                "GitHub 连接不支持改为自定义 MCP 服务"
            }));
        }
        if !prev.is_null() && prev["version"] != v["version"] {
            return Err(invalid("连接器已被修改，请刷新后重试"));
        }
        let name = if github && v.get("name").is_none() {
            "GitHub"
        } else {
            text(&v["name"], 80)?
        };
        let url = if github {
            GITHUB.into()
        } else {
            connector_url(&v["url"], svc.config.allow_private)?
        };
        let transport = if !github && v["transport"] == "sse" {
            "sse"
        } else {
            "http"
        };
        if v.get("token").is_some_and(|t| {
            t.as_str()
                .is_none_or(|s| s.contains(['\r', '\n', '\0']) || s.encode_utf16().count() > 4096)
        }) {
            return Err(invalid("令牌格式无效"));
        }
        let token = optional(&v["token"], 4096)?;
        let encrypted = if !token.is_empty() {
            Some(svc.key.encrypt(token)?)
        } else if v["clearToken"] == true || prev["url"] != url || prev["transport"] != transport {
            None
        } else {
            prev["credential"].as_str().map(str::to_owned)
        };
        let item = prev["id"].as_str().map_or_else(id, String::from);
        let provider = if github { "github" } else { "mcp" };
        let version:i64=sqlx::query_scalar("INSERT INTO app.personal_connectors AS c(wid,id,name,url,transport,provider,enabled,credential,tools_json,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
 ON CONFLICT(wid,id) DO UPDATE SET name=$3,url=$4,transport=$5,enabled=$7,credential=$8,tools_json=$9,version=c.version+1,checked_at=NULL,error=NULL RETURNING version")
 .bind(wid).bind(&item).bind(name).bind(url).bind(transport).bind(provider).bind(i64::from(v["enabled"]!=false)).bind(encrypted).bind(tools(provider)?.to_string()).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        if !prev.is_null() && github {
            self.cancel_pending_auto_events_for_connector(&item, now)
                .await?;
        }
        svc.port.audit(self, "connector.save", &item).await?;
        Ok(json!({"id":item,"version":version}))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
