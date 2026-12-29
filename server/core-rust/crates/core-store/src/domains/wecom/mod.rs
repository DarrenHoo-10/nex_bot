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
mod bridge;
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
        cut: Uuid,
        epoch: i64,
        target: Uuid,
        op: &str,
        account: &str,
        id: &str,
    ) -> Result<()> {
        let db_now: i64 = sqlx::query_scalar(
            "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let at = db_now.max(now());
        let fence = self
            .load_connector_fence(cut, epoch, target, id, false)
            .await?;
        let conn_row = self.load_connector_registry_row(target, id, false).await?;
        if fence
            .as_ref()
            .is_some_and(|f| f.has_bridge_gen() || f.wecom_bot_id != account)
            || conn_row
                .as_ref()
                .is_some_and(|cr| cr.wecom_bot_id != account)
        {
            return Err(invalid(DUPLICATE));
        }
        let bot_row = if conn_row.is_some() {
            conn_row
        } else {
            self.load_registry_row(account, false).await?
        };
        let same_live_verified = bot_row.as_ref().is_some_and(|r| {
            r.target_wid == target
                && r.connector_id == id
                && r.generation == 0
                && r.expires_at.is_none()
        });
        match op {
            "held" | "dial" => {
                let Some(r) = bot_row else {
                    return Err(CoreError::NotFound);
                };
                if r.target_wid != target || r.connector_id != id || r.generation != 0 {
                    if r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > at) {
                        return Err(invalid(DUPLICATE));
                    }
                    return Err(CoreError::NotFound);
                }
                if let Some(r_exp) = r.expires_at {
                    let eff = fence
                        .as_ref()
                        .and_then(|f| f.provisional_expires_at)
                        .map_or(r_exp, |p| p.min(r_exp));
                    if eff <= at {
                        return Err(CoreError::NotFound);
                    }
                    // Never extend a live provisional claim on reconnect.
                    // Wait for expiry if there is too little time to dial.
                    if op == "held" || eff <= at + 30000 {
                        return Err(CoreError::Busy);
                    }
                }
            }
            "available" => {
                if !same_live_verified && let Some(f) = &fence {
                    match f.provisional_expires_at {
                        None => return Err(expired()),
                        Some(pinned) => {
                            let eff = match &bot_row {
                                Some(r)
                                    if r.target_wid == target
                                        && r.connector_id == id
                                        && r.expires_at.is_some() =>
                                {
                                    pinned.min(r.expires_at.unwrap_or(pinned))
                                }
                                _ => pinned,
                            };
                            if eff <= at {
                                return Err(expired());
                            }
                        }
                    }
                }
                if let Some(r) = &bot_row {
                    if r.target_wid == target && r.connector_id == id && r.generation == 0 {
                        if r.expires_at.is_some_and(|e| e <= at) {
                            return Err(expired());
                        }
                    } else if r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > at) {
                        return Err(invalid(DUPLICATE));
                    }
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
                        | "企业微信连接失败，请检查 BotID、Secret 和网络"
                        | EXPIRED
                        | UNOWNED => e,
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
        if matches!(op, "held" | "dial" | "available") {
            self.require_wecom_account(target).await?;
            let cut = self.fence().cut_id();
            let epoch = self.fence().cut_epoch() as i64;
            return self
                .wecom_check_owner(cut, epoch, target, op, account, id)
                .await;
        }
        if !matches!(op, "claim" | "verify" | "cancel" | "release") {
            return Err(CoreError::Invalid);
        }
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        // Share Level 2 (`wecom:conn`) serialization with N bridge writes, then
        // re-check write authority, wall clock, and account status after locking.
        self.lock_wecom_conn(cut, epoch, target, id).await?;
        let at = self.validate_wecom_write_and_clock().await?;
        self.require_wecom_account(target).await?;
        let fence = self
            .load_connector_fence(cut, epoch, target, id, true)
            .await?;
        match op {
            "cancel" => {
                if fence.as_ref().is_some_and(bridge::FenceRow::has_bridge_gen) {
                    return Ok(());
                }
                run!(
                    self,
                    "DELETE FROM control.wecom_registry
                     WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3 AND connector_id=$4
                       AND generation=0 AND expires_at IS NOT NULL",
                    account,
                    target,
                    id
                );
            }
            "claim" => {
                if let Some(f) = &fence
                    && (f.has_bridge_gen() || f.wecom_bot_id != account)
                {
                    return Err(invalid(DUPLICATE));
                }
                let conn_row = self.load_connector_registry_row(target, id, true).await?;
                if let Some(cr) = &conn_row
                    && cr.wecom_bot_id != account
                {
                    return Err(invalid(DUPLICATE));
                }
                let mut row = if conn_row.is_some() {
                    conn_row
                } else {
                    self.load_registry_row(account, true).await?
                };
                // Live verified same-entity row stays permanently verified.
                if let Some(r) = &row
                    && r.target_wid == target
                    && r.connector_id == id
                    && r.expires_at.is_none()
                {
                    if r.generation != 0 {
                        return Err(invalid(DUPLICATE));
                    }
                    return Ok(());
                }
                // Verified cutover import (`provisional_expires_at IS NULL`) whose live
                // verified row is absent cannot be treated as a new provisional lease or
                // permanent verified proof.
                if let Some(f) = &fence
                    && f.provisional_expires_at.is_none()
                {
                    if let Some(r) = &row
                        && (r.target_wid != target || r.connector_id != id)
                        && (r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > at))
                    {
                        return Err(invalid(DUPLICATE));
                    }
                    return Err(expired());
                }
                // Only a brand-new UUID entity (`fence.is_none()`) starts a fresh
                // `at + WINDOW` deadline; existing entities take the stricter bound of
                // the pinned fence deadline and any existing same-entity row.
                let mut pinned = match &fence {
                    Some(f) => f.provisional_expires_at.unwrap_or(0),
                    None => at.saturating_add(WINDOW),
                };
                if let Some(r) = &row
                    && r.target_wid == target
                    && r.connector_id == id
                {
                    if r.generation != 0 {
                        return Err(invalid(DUPLICATE));
                    }
                    if let Some(old_exp) = r.expires_at {
                        pinned = pinned.min(old_exp);
                    }
                }
                if pinned <= at {
                    return Err(expired());
                }
                let mut cur_at = at;
                loop {
                    match row {
                        Some(r) if r.target_wid == target && r.connector_id == id => {
                            if r.generation != 0 {
                                return Err(invalid(DUPLICATE));
                            }
                            let next_exp = r.expires_at.map_or(pinned, |old| old.min(pinned));
                            if next_exp <= cur_at {
                                return Err(expired());
                            }
                            run!(
                                self,
                                "UPDATE control.wecom_registry
                                 SET expires_at=$3, generation=0, claim_op_id=NULL
                                 WHERE wid=$1 AND wecom_bot_id=$2",
                                account,
                                next_exp
                            );
                            self.upsert_connector_fence(
                                cut,
                                epoch,
                                target,
                                id,
                                cur_at,
                                bridge::FenceUpdate {
                                    wecom_bot_id: account,
                                    provisional_expires_at: Some(pinned),
                                    max_generation: 0,
                                    released_generation: 0,
                                    active_claim_op_id: None,
                                },
                            )
                            .await?;
                            break;
                        }
                        Some(r) => {
                            if r.expires_at.is_none() || r.expires_at.is_some_and(|e| e > cur_at) {
                                return Err(invalid(DUPLICATE));
                            }
                            if pinned <= cur_at {
                                return Err(expired());
                            }
                            run!(
                                self,
                                "UPDATE control.wecom_registry
                                 SET target_wid=$3, connector_id=$4, expires_at=$5, generation=0, claim_op_id=NULL
                                 WHERE wid=$1 AND wecom_bot_id=$2",
                                account,
                                target,
                                id,
                                pinned
                            );
                            self.upsert_connector_fence(
                                cut,
                                epoch,
                                target,
                                id,
                                cur_at,
                                bridge::FenceUpdate {
                                    wecom_bot_id: account,
                                    provisional_expires_at: Some(pinned),
                                    max_generation: 0,
                                    released_generation: 0,
                                    active_claim_op_id: None,
                                },
                            )
                            .await?;
                            break;
                        }
                        None => {
                            if pinned <= cur_at {
                                return Err(expired());
                            }
                            let inserted = run!(
                                self,
                                "INSERT INTO control.wecom_registry
                                    (wid,wecom_bot_id,target_wid,connector_id,expires_at,generation,claim_op_id)
                                 VALUES($1,$2,$3,$4,$5,0,NULL)
                                 ON CONFLICT(wid,wecom_bot_id) DO NOTHING",
                                account,
                                target,
                                id,
                                pinned
                            );
                            if inserted == 1 {
                                self.upsert_connector_fence(
                                    cut,
                                    epoch,
                                    target,
                                    id,
                                    cur_at,
                                    bridge::FenceUpdate {
                                        wecom_bot_id: account,
                                        provisional_expires_at: Some(pinned),
                                        max_generation: 0,
                                        released_generation: 0,
                                        active_claim_op_id: None,
                                    },
                                )
                                .await?;
                                break;
                            }
                            // Another connector just inserted `account`; re-read under FOR UPDATE.
                            cur_at = self.validate_wecom_write_and_clock().await?;
                            row = self.load_registry_row(account, true).await?;
                            if row.is_none() {
                                return Err(invalid(DUPLICATE));
                            }
                        }
                    }
                }
            }
            "verify" => {
                if let Some(f) = &fence
                    && (f.has_bridge_gen() || f.wecom_bot_id != account)
                {
                    return Err(invalid(DUPLICATE));
                }
                let existing = self.load_registry_row(account, true).await?;
                let Some(r) = existing else {
                    if fence
                        .as_ref()
                        .and_then(|f| f.provisional_expires_at)
                        .is_some_and(|p| p <= at)
                    {
                        return Err(expired());
                    }
                    return Err(invalid(DUPLICATE));
                };
                if r.target_wid != target || r.connector_id != id || r.generation != 0 {
                    return Err(invalid(DUPLICATE));
                }
                if let Some(r_exp) = r.expires_at {
                    let eff = fence
                        .as_ref()
                        .and_then(|f| f.provisional_expires_at)
                        .map_or(r_exp, |p| p.min(r_exp));
                    if eff <= at {
                        return Err(expired());
                    }
                }
                run!(
                    self,
                    "UPDATE control.wecom_registry SET expires_at=NULL
                     WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3 AND connector_id=$4
                       AND generation=0",
                    account,
                    target,
                    id
                );
            }
            "release" => {
                if fence.as_ref().is_some_and(bridge::FenceRow::has_bridge_gen) {
                    return Ok(());
                }
                run!(
                    self,
                    "DELETE FROM control.wecom_registry
                     WHERE wid=$1 AND wecom_bot_id=$2 AND target_wid=$3 AND connector_id=$4
                       AND generation=0",
                    account,
                    target,
                    id
                );
            }
            _ => return Err(CoreError::Invalid),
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
    /// Pause all enabled WeCom receivers bound to an archived bot inside the
    /// same workflow transaction (matching Node `wecom.pauseReceiver`).
    pub async fn wecom_pause_bot(&mut self, bot: &str) -> Result<u64> {
        self.lock_workflow().await?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT a.connector_id
             FROM app.personal_wecom_apps a
             JOIN app.personal_connectors c ON c.wid=a.wid AND c.id=a.connector_id
             WHERE a.wid=$1 AND a.bot_id=$2 AND c.kind='wecom'
               AND c.workspace_id='personal' AND c.owner_user_id='local-owner'
               AND c.enabled=1
             FOR UPDATE OF a,c",
        )
        .bind(self.context().wid())
        .bind(bot)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if ids.is_empty() {
            return Ok(0);
        }
        run!(
            self,
            "UPDATE app.personal_connectors SET enabled=0,version=version+1
             WHERE wid=$1 AND id=ANY($2)",
            &ids
        );
        run!(
            self,
            "UPDATE app.personal_wecom_apps
             SET connection='disabled',request_claim=false,error=NULL
             WHERE wid=$1 AND connector_id=ANY($2)",
            &ids
        );
        Ok(ids.len() as u64)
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
