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
mod mail;
mod monitors;
pub use monitors::HookAnswer;
mod oauth;
mod verification;
pub use verification::SessionCheck as VerifiedSession;
mod work;
pub use work::ConnectorResult;
/// The sender and API use both kinds of transaction. Only writes may
/// lock the identity projection; read checks share the caller's snapshot.
pub trait ConnectorPort: Runtime<PgWrite> + SessionCheck<PgRead> {}
impl<T: Runtime<PgWrite> + SessionCheck<PgRead>> ConnectorPort for T {}
type Port = dyn ConnectorPort;
impl SessionCheck<PgRead> for Services<'_> {
    fn check_session<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
        version: i64,
    ) -> core_domain::domains::todos::Pending<'a, bool> {
        self.port.check_session(tx, id, version)
    }
}
impl SessionCheck<PgWrite> for Services<'_> {
    fn check_session<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> core_domain::domains::todos::Pending<'a, bool> {
        self.port.session(tx, id, version)
    }
}
impl<T: crate::domains::identity::ConnectorEvents> SessionCheck<PgRead>
    for crate::domains::identity::ConnectorLinks<T>
{
    fn check_session<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
        version: i64,
    ) -> core_domain::domains::todos::Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, false))
    }
}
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
impl PgWrite {
    async fn connector_lock(&mut self) -> Result<i64> {
        self.lock_workflow().await?;
        self.connector_now().await
    }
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
        sqlx::query_scalar("SELECT to_jsonb(c) FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND kind NOT IN ('feishu','wecom') FOR UPDATE")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("连接器不存在"))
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
                WHERE wid=$1 AND id=$2 AND kind NOT IN ('wecom','feishu')",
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
 FROM app.personal_connectors WHERE wid=$1 AND kind NOT IN ('wecom','feishu') ORDER BY created_at,id")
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
}
impl PgWrite {
    pub async fn connector_command(
        &mut self,
        svc: &Services<'_>,
        action: &str,
        v: &Value,
    ) -> Result<Answer> {
        let session = subject(self)?;
        let wid = self.context().wid();
        let now = self.connector_lock().await?;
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
        let version = num(&row, "version")?;
        let p = get(&row, "provider")?;
        match action {
            "toggle" => {
                let on = v["enabled"].as_bool().ok_or_else(|| invalid(CHANGED))?;
                sqlx::query("UPDATE app.personal_connectors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2").bind(wid).bind(id).bind(i64::from(on)).execute(self.connection()).await.map_err(db_error)?;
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
                if row["kind"] == "stock-finance" {
                    return svc
                        .port
                        .finance_test(self, id, version)
                        .await
                        .map(Answer::Done);
                }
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
        svc.port.audit(self, "connector.save", &item).await?;
        Ok(json!({"id":item,"version":version}))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
