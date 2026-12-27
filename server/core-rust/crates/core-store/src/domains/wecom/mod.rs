use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{CoreError, Result, legacy_crypto::WorkspaceCipher};
use serde_json::{Value, json};
use uuid::Uuid;
macro_rules! run {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql).bind($tx.context().wid())$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()}}
macro_rules! one {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?}}
macro_rules! all {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?}}

use crate::domains::conversations::{Publication, Services};
use core_domain::{
    domains::wecom::*,
    legacy_digest::{canonical, hash},
};
mod delivery;
mod inventory;
mod queue;
mod results;
pub use delivery::*;
pub use results::ChannelResult;
const APP: &str = "SELECT (to_jsonb(a)-'wid')||jsonb_build_object('version',c.version,'enabled',c.enabled=1,'bot_status',b.status,'bot_name',b.name) FROM app.personal_wecom_apps a JOIN app.personal_connectors c ON c.wid=a.wid AND c.id=a.connector_id JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id WHERE a.wid=$1 AND c.kind='wecom' AND c.owner_user_id='local-owner' AND c.workspace_id='personal' AND b.owner_user_id=c.owner_user_id AND b.workspace_id=c.workspace_id AND b.status<>'deleted'";
fn checked_version(row: Value, expected: &Value) -> Result<Value> {
    if row["version"] != *expected {
        return Err(invalid(STALE));
    }
    Ok(row)
}
impl<M: Send> PgTx<M> {
    async fn wecom_check_owner(
        &mut self,
        target: Uuid,
        op: &str,
        account: &str,
        id: &str,
    ) -> Result<()> {
        let at = now();
        match op {
            "held" | "dial" => {
                let lease = one!(
                    self,
                    "SELECT jsonb_build_array(target_wid=$3 AND connector_id=$4,expires_at)
                     FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id=$2
                       AND (expires_at IS NULL OR expires_at>$5)",
                    account,
                    target,
                    id,
                    at
                );
                let Some(lease) = lease else {
                    return Err(CoreError::NotFound);
                };
                if lease[0] != true {
                    return Err(invalid(DUPLICATE));
                }
                if let Some(expiry) = lease[1].as_i64() {
                    // Never extend a live provisional claim on reconnect.
                    // Wait for expiry if there is too little time to dial.
                    if op == "held" || expiry <= at + 30000 {
                        return Err(CoreError::Busy);
                    }
                }
            }
            "available" => {
                if one!(
                    self,
                    "SELECT to_jsonb(connector_id) FROM control.wecom_registry
                    WHERE wid=$1 AND wecom_bot_id=$2 AND (expires_at IS NULL OR expires_at>$3)
                      AND (target_wid<>$4 OR connector_id<>$5)",
                    account,
                    at,
                    target,
                    id
                )
                .is_some()
                {
                    return Err(invalid(DUPLICATE));
                }
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(())
    }
    pub async fn wecom_app(&mut self, id: &str) -> Result<Value> {
        self.load_wecom_app(id, false).await
    }
    async fn load_wecom_app(&mut self, id: &str, lock: bool) -> Result<Value> {
        let suffix = if lock { " FOR UPDATE OF a,c" } else { "" };
        one!(self, &format!("{APP} AND a.connector_id=$2{suffix}"), id)
            .ok_or_else(|| invalid(STALE))
    }
    pub async fn wecom_app_at_version(&mut self, id: &str, version: &Value) -> Result<Value> {
        checked_version(self.wecom_app(id).await?, version)
    }
    pub async fn wecom_page(&mut self, after: &str) -> Result<Vec<Value>> {
        Ok(all!(
            self,
            &format!("{APP} AND a.connector_id>$2 ORDER BY a.connector_id LIMIT 64"),
            after
        ))
    }
    pub async fn wecom_state(&mut self, key: &WorkspaceCipher) -> Result<Value> {
        let mut apps = vec![];
        let mut cursor = (i64::MIN, String::new());
        loop {
            let rows = all!(
                self,
                &format!(
                    "{APP} AND (a.created_at,a.connector_id)>($2,$3) ORDER BY a.created_at,a.connector_id LIMIT 64"
                ),
                cursor.0,
                &cursor.1
            );
            for row in &rows {
                let enabled = row["enabled"] == true;
                let binding = if enabled && row["bind_expires_at"].as_i64().unwrap_or(0) > now() {
                    row["bind_code"]
                        .as_str()
                        .map(|x| key.decrypt(x))
                        .transpose()
                } else {
                    Ok(None)
                };
                let error = if binding.is_err() {
                    Some("绑定码不可用，请重新生成")
                } else {
                    row["error"].as_str().map(|e| match e {
                        "此机器人已在其他位置连接"
                        | "企业微信连接失败，请检查配置"
                        | "企业微信连接失败，请检查 BotID、Secret 和网络" => e,
                        _ => "连接失败，请稍后重试",
                    })
                };
                let code = binding.ok().flatten();
                apps.push(json!({
                    "id":row["connector_id"], "wecomBotId":row["wecom_bot_id"],
                    "name":row["name"], "botId":row["bot_id"], "botName":row["bot_name"],
                    "connection":row["connection"], "enabled":enabled, "version":row["version"],
                    "error":error, "ownerBound":row["owner_userid"].is_string(),
                    "bindCode":code.as_ref().map(|x|x.as_str()),
                    "bindExpiresAt":code.as_ref().map(|_|&row["bind_expires_at"])
                }));
                cursor = (
                    row["created_at"].as_i64().ok_or(CoreError::Invalid)?,
                    s(&row["connector_id"]).into(),
                );
            }
            if rows.len() < 64 {
                break;
            }
        }
        Ok(json!({"apps":apps}))
    }
}
impl PgWrite {
    pub async fn wecom_registry(
        &mut self,
        target: Uuid,
        op: &str,
        account: &str,
        id: &str,
    ) -> Result<()> {
        self.require_wecom_account(target).await?;
        let at = now();
        match op{
            "held" | "dial" | "available" => self.wecom_check_owner(target,op,account,id).await?,
            "cancel"=>{
                run!(self,"DELETE FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id=$2
                  AND target_wid=$3 AND connector_id=$4 AND expires_at IS NOT NULL",account,target,id);
            }
            "claim"=>{
                if run!(self,"INSERT INTO control.wecom_registry AS r(wid,wecom_bot_id,target_wid,connector_id,expires_at) VALUES($1,$2,$3,$4,$5)
                ON CONFLICT(wid,wecom_bot_id) DO UPDATE SET target_wid=excluded.target_wid,connector_id=excluded.connector_id,
                expires_at=CASE WHEN r.expires_at IS NULL THEN NULL WHEN r.expires_at>$6 THEN r.expires_at ELSE excluded.expires_at END
                WHERE (r.target_wid=excluded.target_wid AND r.connector_id=excluded.connector_id) OR r.expires_at<=$6",account,target,id,at+WINDOW,at)!=1{return Err(invalid(DUPLICATE))}
            }
            "verify"=>{
                if run!(self,"UPDATE control.wecom_registry SET expires_at=NULL WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3 AND connector_id=$4 AND (expires_at IS NULL OR expires_at>$5)",account,target,id,at)!=1{return Err(invalid(DUPLICATE))}
            }
            "release"=>{run!(self,"DELETE FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3 AND connector_id=$4",account,target,id);}
            _=>return Err(CoreError::Invalid)
        }
        Ok(())
    }
    pub async fn wecom_expire(&mut self) -> Result<bool> {
        Ok(run!(
            self,
            "DELETE FROM control.wecom_registry WHERE wid=$1 AND ctid = ANY(ARRAY(SELECT ctid FROM control.wecom_registry WHERE wid=$1 AND expires_at<=$2 ORDER BY expires_at LIMIT 100 FOR UPDATE SKIP LOCKED))",
            now()
        ) == 100)
    }
    pub async fn wecom_change(
        &mut self,
        op: &str,
        id: &str,
        d: &Value,
        key: &WorkspaceCipher,
        chat: &Services,
    ) -> Result<Value> {
        self.change_settings(op, id, d, key, Some(chat)).await
    }
    /// Pausing an existing receiver is a local, version-checked update.
    /// It must remain possible without acquiring a new registry lease.
    pub async fn wecom_disable(
        &mut self,
        id: &str,
        d: &Value,
        key: &WorkspaceCipher,
    ) -> Result<Value> {
        if d["enabled"] != false {
            return Err(invalid("启用状态无效"));
        }
        self.change_settings("toggle", id, d, key, None).await
    }
    async fn change_settings(
        &mut self,
        op: &str,
        id: &str,
        d: &Value,
        key: &WorkspaceCipher,
        chat: Option<&Services>,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let new = op == "save" && d["id"].is_null();
        let app = if new {
            Value::Null
        } else {
            checked_version(self.load_wecom_app(id, true).await?, &d["version"])?
        };
        match op {
            "save" => {
                let chat = chat.ok_or(CoreError::MissingService)?;
                let field = |k: &str, prev: &str| if d[k].is_null() { &app[prev] } else { &d[k] };
                let bot = text(field("botId", "bot_id"), 100)?;
                if one!(self,"SELECT to_jsonb(id) FROM app.bots WHERE wid=$1 AND id=$2 AND workspace_id='personal' AND owner_user_id='local-owner' AND status='active' FOR SHARE",bot).is_none() || chat.external(self,bot).await?{return Err(invalid("助手不存在"))}
                let name = optional(field("name", "name"), 80)?;
                let name = (!name.is_empty()).then_some(name);
                let secret = optional(&d["secret"], 512)?;
                let account = text(field("wecomBotId", "wecom_bot_id"), 128)?;
                if !new && app["wecom_bot_id"] != account {
                    return Err(invalid("更换 BotID 需添加新连接"));
                }
                if new && secret.is_empty() {
                    return Err(invalid("请输入 Secret"));
                }
                let secret = if secret.is_empty() {
                    s(&app["bot_secret"]).into()
                } else {
                    key.encrypt(secret)?
                };
                if new {
                    let at = now();
                    run!(
                        self,
                        "INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,name,kind,transport,url,created_at) VALUES($1,$2,'personal','local-owner',$3,'wecom','http',$4,$5)",
                        id,
                        name.unwrap_or("企业微信"),
                        ENDPOINT,
                        at
                    );
                    if run!(
                        self,
                        "INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,name,bot_id,connection,created_at,bind_code,bind_expires_at) VALUES($1,$2,$3,$4,$5,$6,'idle',$7,$8,$9) ON CONFLICT DO NOTHING",
                        id,
                        account,
                        secret,
                        name,
                        bot,
                        at,
                        key.encrypt(&code()?)?,
                        at + WINDOW
                    ) != 1
                    {
                        return Err(invalid(DUPLICATE));
                    }
                } else {
                    run!(
                        self,
                        "UPDATE app.personal_wecom_apps SET name=$3,bot_id=$4,bot_secret=$5,request_claim=(verified_at IS NULL AND connection<>'disabled'),connection=CASE WHEN connection='disabled' THEN connection ELSE 'idle' END,error=NULL WHERE wid=$1 AND connector_id=$2",
                        id,
                        name,
                        bot,
                        secret
                    );
                }
                Ok(json!({"id":id}))
            }
            "start" => {
                if app["owner_userid"].is_string() || app["enabled"] != true {
                    return Err(invalid("当前连接无法生成绑定码"));
                }
                let code = code()?;
                run!(
                    self,
                    "UPDATE app.personal_connectors SET version=version+1 WHERE wid=$1 AND id=$2",
                    id
                );
                run!(
                    self,
                    "UPDATE app.personal_wecom_apps SET bind_code=$3,bind_expires_at=$4,bind_attempts=0 WHERE wid=$1 AND connector_id=$2",
                    id,
                    key.encrypt(&code)?,
                    now() + WINDOW
                );
                Ok(json!({"code":code}))
            }
            "toggle" => {
                let enabled = d["enabled"]
                    .as_bool()
                    .ok_or_else(|| invalid("启用状态无效"))?;
                if enabled && app["bot_status"] != "active" {
                    return Err(invalid("请选择有效的接收助手"));
                }
                run!(
                    self,
                    "UPDATE app.personal_connectors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2",
                    id,
                    i64::from(enabled)
                );
                run!(
                    self,
                    "UPDATE app.personal_wecom_apps SET connection=$3,request_claim=($3='idle' AND verified_at IS NULL),error=NULL WHERE wid=$1 AND connector_id=$2",
                    id,
                    if enabled { "idle" } else { "disabled" }
                );
                Ok(json!({"ok":true}))
            }
            "delete" => {
                run!(
                    self,
                    "DELETE FROM app.personal_wecom_apps WHERE wid=$1 AND connector_id=$2",
                    id
                );
                run!(
                    self,
                    "DELETE FROM app.personal_connectors WHERE wid=$1 AND id=$2",
                    id
                );
                Ok(json!({"ok":true}))
            }
            _ => Err(CoreError::Invalid),
        }
    }
    async fn wecom_confirm_claim(&mut self, r: &Receiver) -> Result<bool> {
        self.lock_workflow().await?;
        Ok(run!(
            self,
            "UPDATE app.personal_wecom_apps a SET request_claim=false
            FROM app.personal_connectors c WHERE a.wid=$1 AND a.connector_id=$2
            AND a.request_claim AND a.receiver_generation=$3 AND c.wid=a.wid AND c.id=a.connector_id
            AND c.version=$4 AND c.enabled=1 AND a.verified_at IS NULL",
            &r.id,
            r.generation,
            r.version
        ) == 1)
    }
    pub async fn wecom_live(&mut self, r: &Receiver) -> Result<Value> {
        // Also reached by failure notices and reservations outside the
        // approval path. Lock before taking either the app or connector row.
        self.lock_workflow().await?;
        one!(self,&format!("{APP} AND a.connector_id=$2 AND a.bot_id=$3 AND a.receiver_generation=$4 AND a.wecom_bot_id=$5 AND c.version=$6 AND c.enabled=1 AND b.status='active' AND a.connection='connected' FOR UPDATE OF a,c"),&r.id,&r.bot,r.generation,&r.account,r.version).ok_or_else(||invalid(CHANGED))
    }
    pub async fn wecom_status(
        &mut self,
        r: &Receiver,
        status: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if run!(
            self,
            "UPDATE app.personal_wecom_apps a SET connection=$6,error=$7,verified_at=CASE WHEN $6='connected' THEN coalesce(a.verified_at,$8) ELSE a.verified_at END FROM app.personal_connectors c,app.bots b WHERE a.wid=$1 AND a.connector_id=$2 AND a.bot_id=$3 AND a.receiver_generation=$4 AND c.wid=a.wid AND c.id=a.connector_id AND c.version=$5 AND c.enabled=1 AND c.kind='wecom' AND c.workspace_id='personal' AND c.owner_user_id='local-owner' AND b.wid=a.wid AND b.id=a.bot_id AND b.workspace_id=c.workspace_id AND b.owner_user_id=c.owner_user_id AND b.status='active'",
            &r.id,
            &r.bot,
            r.generation,
            r.version,
            status,
            error,
            now()
        ) != 1
        {
            return Err(invalid(CHANGED));
        }
        Ok(())
    }
}
#[cfg(all(test, feature = "test-support"))]
mod tests;
