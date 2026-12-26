use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{CoreError, Result, legacy_crypto::WorkspaceCipher};
use serde_json::{Value, json};
use uuid::Uuid;
macro_rules! run{($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql).bind($tx.context().wid())$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()}}
macro_rules! one{($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?}}
macro_rules! all{($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?}}
fn id() -> String {
    Uuid::new_v4().to_string()
}

use core_domain::{
    access::Session,
    domains::connectors::{monitor::*, *},
};
mod oauth;
pub use oauth::Attempt;
const MONITOR: &str = "SELECT to_jsonb(m)-'wid' FROM app.personal_connector_monitors m WHERE wid=$1 AND owner_user_id='local-owner' AND workspace_id='personal'";
fn view(m: &Value) -> Value {
    json!({"id":m["id"],"connectorId":m["connector_id"],"botId":m["bot_id"],"name":m["name"],"repos":m["repos_json"],"ciMode":m["ci_mode"],"mutedRepos":m["muted_repos_json"],"ignoreBranches":m["ignore_branches_json"],"delivery":m["delivery"],"enabled":m["enabled"],"intervalSeconds":m["interval_seconds"],"webhookConfigured":!m["secret_enc"].is_null(),"lastRunAt":m["last_run_at"],"lastError":m["last_error"],"version":m["version"]})
}
impl<M: Send> PgTx<M> {
    pub async fn connector(&mut self, key: &str) -> Result<Value> {
        one!(self,"SELECT to_jsonb(c)-'wid' FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND workspace_id='personal' AND owner_user_id='local-owner' AND kind NOT IN ('feishu','wecom')",key).ok_or_else(||error("连接器不存在"))
    }
    pub async fn connector_list(&mut self) -> Result<Vec<Value>> {
        Ok(all!(
            self,
            "SELECT jsonb_build_object('id',id,'kind',CASE WHEN kind='feishu' THEN kind ELSE 'mcp' END,'provider',provider,'account',account,'name',name,'url',url,'transport',transport,'enabled',enabled,'version',version,'hasToken',credential IS NOT NULL,'tools',tools_json,'checkedAt',checked_at,'error',error,'grants','[]'::jsonb) FROM app.personal_connectors WHERE wid=$1 AND workspace_id='personal' AND owner_user_id='local-owner' AND kind<>'wecom' ORDER BY created_at,id LIMIT 1000"
        ))
    }
    pub async fn monitor_list(&mut self) -> Result<Vec<Value>> {
        Ok(all!(
            self,
            &format!("{MONITOR} ORDER BY created_at,legacy_seq LIMIT 20")
        )
        .iter()
        .map(view)
        .collect())
    }
    pub async fn monitor(&mut self, key: &str) -> Result<Value> {
        one!(self, &format!("{MONITOR} AND id=$2"), key).ok_or_else(|| error("监视配置不存在"))
    }
    pub async fn monitor_history(&mut self, connector: &str, key: &str) -> Result<Vec<Value>> {
        if self.monitor(key).await?["connector_id"] != connector {
            return Err(error("监视不属于此连接器"));
        }
        Ok(all!(
            self,
            "SELECT jsonb_build_object('kind',kind,'summary',summary,'recordedAt',delivered_at) FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 ORDER BY delivered_at DESC,legacy_seq DESC LIMIT 50",
            key
        ))
    }
}
impl PgWrite {
    async fn connector_owner(&mut self) -> Result<()> {
        one!(self,"SELECT to_jsonb(id) FROM app.users WHERE wid=$1 AND id='local-owner' AND status='active' FOR UPDATE").ok_or(CoreError::Forbidden)?;
        Ok(())
    }
    pub async fn connector_change(
        &mut self,
        op: &str,
        d: &Value,
        key: &WorkspaceCipher,
        private: bool,
        tools: &Value,
    ) -> Result<Value> {
        self.connector_owner().await?;
        let old = if d["id"].is_null() && op == "save" {
            Value::Null
        } else {
            self.connector(text(&d["id"], 100)?).await?
        };
        let cid = old["id"].as_str().map_or_else(id, String::from);
        let version = old["version"].as_i64().unwrap_or(0);
        if !old.is_null() && old["version"] != d["version"] {
            return Err(error(if op == "save" {
                "连接器已被修改，请刷新后重试"
            } else {
                STALE
            }));
        }
        run!(
            self,
            "UPDATE app.connector_attempts SET status='cancelled',verifier=NULL,device=NULL WHERE wid=$1 AND target=$2 AND status IN ('pending','exchanging')",
            &cid
        );
        match op {
            "delete" => {
                run!(
                    self,
                    "DELETE FROM app.personal_connectors WHERE wid=$1 AND id=$2",
                    &cid
                );
                if old["provider"] != "mcp" && old["credential"].is_string() {
                    let effect = self.connector_effect(&old, "revoke").await?;
                    return Ok(json!({"effect":effect,"row":old}));
                }
            }
            "toggle" => {
                let enabled = d["enabled"].as_bool().ok_or_else(|| error(STALE))?;
                run!(
                    self,
                    "UPDATE app.personal_connectors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2",
                    &cid,
                    enabled
                );
            }
            "save" => {
                if old["kind"] == "stock-finance" {
                    return Err(error("金融服务地址和凭据由已绑定的 Stock 实例管理"));
                }
                if old["provider"] == "gmail" {
                    return Err(error("Gmail 连接请使用 Google 重新授权"));
                }
                let gh = match s(&d["provider"]) {
                    "github" => true,
                    "mcp" => false,
                    _ => old["provider"] == "github",
                };
                if !old.is_null() && gh != (old["provider"] == "github") {
                    return Err(error(if gh {
                        "MCP 连接器不支持改为 GitHub，请移除后重新添加"
                    } else {
                        "GitHub 连接不支持改为自定义 MCP 服务"
                    }));
                }
                let name = if gh && d.get("name").is_none() {
                    "GitHub"
                } else {
                    text(&d["name"], 80)?
                };
                let url = if gh {
                    GH.to_owned()
                } else {
                    connector_url(text(&d["url"], 2048)?, private)?
                };
                let transport = if !gh && d["transport"] == "sse" {
                    "sse"
                } else {
                    "http"
                };
                let token = s(&d["token"]);
                if d.get("token").is_some()
                    && (!d["token"].is_string()
                        || token.encode_utf16().count() > 4096
                        || token.contains(['\r', '\n', '\0']))
                {
                    return Err(error("令牌格式无效"));
                }
                let credential = if !token.trim().is_empty() {
                    Some(key.encrypt(token.trim())?)
                } else if d["clearToken"] != true
                    && (gh || (old["url"] == url && old["transport"] == transport))
                {
                    old["credential"].as_str().map(String::from)
                } else {
                    None
                };
                let catalog = if gh { tools.clone() } else { json!([]) };
                run!(self,"INSERT INTO app.personal_connectors AS c(wid,id,name,url,transport,provider,credential,tools_json,enabled,created_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(wid,id) DO UPDATE SET name=excluded.name,url=excluded.url,transport=excluded.transport,credential=excluded.credential,tools_json=excluded.tools_json,enabled=excluded.enabled,version=c.version+1,checked_at=NULL,error=NULL",&cid,name,url,transport,if gh{"github"}else{"mcp"},credential,catalog,d["enabled"]!=false,now());
                return Ok(json!({"id":cid,"version":version+1}));
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
    pub async fn monitor_change(
        &mut self,
        op: &str,
        d: &Value,
        key: &WorkspaceCipher,
    ) -> Result<Value> {
        self.connector_owner().await?;
        let old = if d["id"].is_null() && op == "save" {
            Value::Null
        } else {
            one!(
                self,
                &format!("{MONITOR} AND id=$2 FOR UPDATE"),
                text(&d["id"], 100)?
            )
            .ok_or_else(|| error("监视配置不存在"))?
        };
        if !old.is_null() && old["version"] != d["version"] {
            return Err(error(CHANGED));
        }
        let mid = old["id"].as_str().map_or_else(id, String::from);
        match op {
            "delete" => {
                run!(
                    self,
                    "DELETE FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2",
                    &mid
                );
            }
            "toggle" => {
                run!(
                    self,
                    "UPDATE app.personal_connector_monitors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2",
                    &mid,
                    d["enabled"].as_bool().ok_or_else(|| error(CHANGED))?
                );
            }
            "save" => {
                if old.is_null() && self.monitor_list().await?.len() >= 20 {
                    return Err(error("最多可建 20 个监视配置"));
                }
                let fallback = |a: &str, b: &str| if d[a].is_null() { &old[b] } else { &d[a] };
                let cid = text(fallback("connectorId", "connector_id"), 100)?;
                let bot = text(fallback("botId", "bot_id"), 100)?;
                let name = fallback("name", "name");
                let name = if name.is_null() {
                    "GitHub 监视"
                } else {
                    text(name, 80)?
                };
                one!(self,"SELECT to_jsonb(id) FROM app.personal_connectors WHERE wid=$1 AND id=$2 AND enabled AND provider='github' AND owner_user_id='local-owner' AND workspace_id='personal'",cid).ok_or_else(||error("监视必须挂在已启用的 GitHub 连接器上"))?;
                one!(self,"SELECT to_jsonb(id) FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' AND status='active'",bot).ok_or_else(||error("投递目标助手不存在"))?;
                let watched = repos(&d["repos"]);
                if array(&watched).is_empty() {
                    return Err(error("请至少指定一个要监听的仓库（owner/name）"));
                }
                let ci = match s(&d["ciMode"]) {
                    k @ ("default_branch" | "all" | "off") => k,
                    _ => "mine",
                };
                let mode = if d["delivery"] == "task" {
                    "task"
                } else {
                    "notify"
                };
                let interval = d["intervalSeconds"]
                    .as_i64()
                    .or_else(|| s(&d["intervalSeconds"]).parse().ok())
                    .unwrap_or(300)
                    .clamp(60, 3600);
                let generate = d["regenerateWebhookSecret"] == true
                    || (old.is_null() && d["enableWebhook"] == true);
                let secret = if generate {
                    Some(hex(&random::<20>()?))
                } else {
                    None
                };
                let encrypted = secret.as_deref().map(|x| key.encrypt(x)).transpose()?;
                run!(self,"INSERT INTO app.personal_connector_monitors AS m(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,interval_seconds,secret_enc,created_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) ON CONFLICT(wid,id) DO UPDATE SET connector_id=excluded.connector_id,bot_id=excluded.bot_id,name=excluded.name,repos_json=excluded.repos_json,ci_mode=excluded.ci_mode,muted_repos_json=excluded.muted_repos_json,ignore_branches_json=excluded.ignore_branches_json,delivery=excluded.delivery,interval_seconds=excluded.interval_seconds,secret_enc=coalesce(excluded.secret_enc,m.secret_enc),version=m.version+1",&mid,cid,bot,name,watched,ci,repos(&d["mutedRepos"]),patterns(&d["ignoreBranches"]),mode,interval,encrypted,now());
                let mut out = view(&self.monitor(&mid).await?);
                if let Some(secret) = secret {
                    out["webhookSecret"] = json!(secret);
                    out["webhookPath"] = json!(format!("/hooks/github/{mid}"))
                }
                return Ok(out);
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
    pub async fn monitor_lock(&mut self, m: &Value, c: &Value) -> Result<()> {
        self.lock_workflow().await?;
        one!(self,"SELECT to_jsonb(c.id) FROM app.personal_connectors c JOIN app.personal_connector_monitors m ON c.wid=m.wid AND c.id=m.connector_id WHERE m.wid=$1 AND m.id=$2 AND m.version=$3 AND m.enabled AND c.enabled AND c.provider='github' AND c.credential IS NOT NULL AND c.id=$4 AND c.version=$5 FOR UPDATE OF c,m",s(&m["id"]),m["version"].as_i64(),s(&c["id"]),c["version"].as_i64()).ok_or(CoreError::Conflict)?;
        Ok(())
    }
    pub async fn monitor_receipt(
        &mut self,
        m: &Value,
        fingerprint: &str,
        kind: &str,
        summary: &str,
    ) -> Result<bool> {
        Ok(run!(
            self,
            "INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
            s(&m["id"]),
            fingerprint,
            kind,
            summary,
            now()
        ) == 1)
    }
    pub async fn monitor_intent(&mut self, m: &Value, item: &Item) -> Result<Option<Value>> {
        if one!(self,"SELECT to_jsonb(id) FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' AND owner_user_id='local-owner'",s(&m["bot_id"])).is_none(){return Ok(None)}
        if !item.aliases.is_empty()&&one!(self,"SELECT to_jsonb(kind) FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 AND fingerprint=ANY($3) LIMIT 1",s(&m["id"]),&item.aliases).is_some(){return Ok(None)}
        Ok(self
            .monitor_receipt(m, &item.fingerprint, item.kind, &item.summary)
            .await?
            .then(|| item.intent(m)))
    }
    pub async fn monitor_due(&mut self) -> Result<Option<Value>> {
        Ok(one!(self,"UPDATE app.personal_connector_monitors m SET last_run_at=$2 WHERE m.wid=$1 AND m.id=(
 SELECT a.id FROM app.personal_connector_monitors a JOIN app.personal_connectors c ON c.wid=a.wid AND c.id=a.connector_id WHERE a.wid=$1 AND a.enabled AND c.enabled AND c.provider='github' AND a.workspace_id='personal' AND a.owner_user_id='local-owner' AND (a.last_run_at IS NULL OR a.last_run_at+a.interval_seconds*1000<=$2) ORDER BY a.last_run_at NULLS FIRST,a.legacy_seq LIMIT 1 FOR UPDATE OF a SKIP LOCKED) RETURNING to_jsonb(m)-'wid'",now()))
    }
    pub async fn monitor_finish(
        &mut self,
        m: &Value,
        state: Option<&Value>,
        clear: &[String],
        failure: Option<&str>,
    ) -> Result<()> {
        if !clear.is_empty() {
            run!(
                self,
                "DELETE FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 AND fingerprint=ANY($3)",
                s(&m["id"]),
                clear
            );
        }
        run!(
            self,
            "UPDATE app.personal_connector_monitors SET state_json=coalesce($4,state_json),last_error=$5 WHERE wid=$1 AND id=$2 AND version=$3",
            s(&m["id"]),
            m["version"].as_i64(),
            state,
            failure
        );
        Ok(())
    }
}
