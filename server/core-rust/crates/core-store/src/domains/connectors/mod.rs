use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, Outcome, PgWrite, db_error},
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
mod oauth;
mod work;
type Port = dyn Runtime<PgWrite>;
pub struct Services<'a> {
    pub port: &'a Port,
    pub key: &'a VaultKey,
    pub config: &'a Config,
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn subject(tx: &PgWrite) -> Result<(String, i64)> {
    let s = owner(tx.context())?;
    Ok((
        s.id.clone(),
        i64::try_from(s.version).map_err(|_| CoreError::Unauthorized)?,
    ))
}
fn job(tx: &PgWrite) -> Result<()> {
    if !matches!(tx.context().principal(), Principal::Job(_)) {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
fn stamp(r: &Value) -> String {
    sha(r["credential"].as_str().unwrap_or(""))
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
        return Ok(json!(
            std::str::from_utf8(&plain).map_err(|_| CoreError::Internal)?
        ));
    }
    credential(p, &plain, now)
}
impl PgWrite {
    async fn connector_lock(&mut self) -> Result<i64> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('connectors:'||$1::uuid::text,0))",
        )
        .bind(self.context().wid())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn connector(&mut self, id: &str) -> Result<Value> {
        sqlx::query_scalar("SELECT to_jsonb(c) FROM app.personal_connectors c WHERE wid=$1 AND id=$2 AND kind NOT IN ('feishu','wecom') FOR UPDATE")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("连接器不存在"))
    }
    pub async fn connectors(&mut self) -> Result<Vec<Value>> {
        owner(self.context())?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'kind','mcp','provider',provider,'account',account,'name',name,'url',url,'transport',transport,
 'enabled',enabled=1,'version',version,'hasToken',credential IS NOT NULL,'tools',tools_json::jsonb,'checkedAt',checked_at,
 'error',CASE WHEN nullif(error,'') IS NOT NULL THEN '连接失败，请稍后重试' END,'grants','[]'::jsonb)
 FROM app.personal_connectors WHERE wid=$1 AND kind NOT IN ('wecom','feishu') ORDER BY created_at,id")
 .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows)
    }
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
            "oauth/cancel" | "oauth/status" => {
                return self
                    .connector_status(
                        svc,
                        text(&v["id"], 100)?,
                        session,
                        action.ends_with("cancel"),
                        now,
                    )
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
                let pending = if p != "mcp" && row["credential"].is_string() {
                    let data = json!({"credential":secret(svc,&row,now)?,"account":row["account"]});
                    Some(
                        self.queue_connector(
                            svc,
                            work::Intent::connector("revoke", &row, &data)?,
                            now,
                        )
                        .await?,
                    )
                } else {
                    None
                };
                let monitors:Vec<String>=sqlx::query_scalar("SELECT id FROM app.personal_connector_monitors WHERE wid=$1 AND connector_id=$2").bind(wid).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
                for m in monitors {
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
                if let Some(pending) = pending {
                    return Ok(Answer::Pending(pending));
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
                    && p == "gmail"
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
            Some(svc.key.encrypt(token.as_bytes())?)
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
