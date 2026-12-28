use super::*;
use core_domain::domains::identity::random;

impl<M: Send> PgTx<M> {
    pub async fn feishu_cached_access(
        &mut self,
        app: &str,
        task: &str,
        other_group: bool,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<String>> {
        self.feishu_authorize_tool(task, true, other_group, None)
            .await?;
        let w = self.context().wid();
        let stored: Option<(String, Option<String>, Option<i64>)> = row!(
            self,
            "SELECT user_token,refresh_state,refresh_at FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND owner_open_id IS NOT NULL AND user_token IS NOT NULL AND connection<>'disabled'",
            w,
            app
        );
        let (token, state, at) = stored.ok_or(error("主人尚未完成飞书授权"))?;
        let v: Value = cipher.decrypt_json(&token)?;
        cached_token(&v, state.as_deref(), at, None)
    }
    /// Followers release their transaction before waiting for the leader.
    pub async fn feishu_refresh_observation(
        &mut self,
        app: &str,
        attempt: Uuid,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<String>> {
        let w = self.context().wid();
        let row: Option<(Option<String>, Option<String>, Option<Uuid>)> = row!(
            self,
            "SELECT user_token,refresh_state,refresh_attempt FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND owner_open_id IS NOT NULL AND connection<>'disabled'",
            w,
            app
        );
        let (encoded, state, active) = row.ok_or(CoreError::StaleFence)?;
        if active != Some(attempt) {
            return Err(CoreError::StaleFence);
        }
        match state.as_deref() {
            Some("sending") => Ok(None),
            Some("done") => {
                let v: Value = cipher.decrypt_json(&encoded.ok_or(CoreError::Internal)?)?;
                Ok(Some(text(&v["accessToken"], 16384)?.to_owned()))
            }
            Some("denied") => Err(CoreError::Unauthorized),
            _ => Err(CoreError::Busy),
        }
    }
    pub async fn feishu_scan(&mut self, token: &str) -> Result<Option<String>> {
        if !valid_token(token) {
            return Ok(None);
        }
        let w = self.context().wid();
        let url: Option<String> = opt!(
            self,
            "SELECT url FROM app.feishu_flows WHERE wid=$1 AND kind='register' AND stage IN ('qr','sending') AND scan_digest=$2 AND expires_at>$3 AND url IS NOT NULL",
            w,
            hash(token),
            now()
        );
        Ok(url.filter(|u| official(u, false)))
    }
    pub async fn feishu_flow_state(&mut self, cipher: &WorkspaceCipher) -> Result<Value> {
        let w = self.context().wid();
        let rows = list!(
            self,
            "SELECT to_jsonb(f)-ARRAY['wid','payload','scan_digest'] FROM app.feishu_flows f WHERE wid=$1 LIMIT 2",
            w
        );
        let mut out = json!({});
        for row in rows {
            let registration = row["kind"] == "register";
            let stage = match value(&row["stage"]) {
                "sending" | "preparing" if !registration => "polling",
                "sending" if row["url"].is_string() => "qr",
                "sending" => "preparing",
                "unknown" => "error",
                s => s,
            };
            let mut state = json!({"stage":stage});
            if !registration {
                state["id"] = row["owner_id"].clone()
            }
            if row["url"].is_string() {
                state["url"] = row["url"].clone();
                state["expiresAt"] = row["expires_at"].clone()
            }
            if stage == "qr"
                && let Some(token) = row["scan_cipher"].as_str()
            {
                state["scanPath"] = format!("/feishu/s/{}", cipher.decrypt(token)?.as_str()).into()
            }
            if stage == "error" {
                state["error"] = if row["stage"] == "unknown" {
                    "上次请求的结果不明，可取消或重新发起"
                } else if registration {
                    "飞书连接失败，请稍后重试"
                } else {
                    "飞书授权失败，请稍后重试"
                }
                .into()
            }
            out[if registration { "job" } else { "userAuth" }] = state;
        }
        Ok(out)
    }
    pub async fn feishu_private_ids(&mut self) -> Result<Vec<String>> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT a.app_id FROM app.personal_feishu_apps a JOIN app.bots b ON (b.wid,b.id)=(a.wid,a.bot_id) WHERE a.wid=$1 AND a.connection<>'disabled' AND b.status='active' AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE h.wid=a.wid AND (h.app_id=a.app_id OR h.connector_id=a.connector_id))
            AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(a.wid,a.bot_id) AND r.role='finance_assistant') ORDER BY a.created_at,a.connector_id").bind(w).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn next_feishu_flow(&mut self) -> Result<i64> {
        let w = self.context().wid();
        Ok(opt!(self,"SELECT next_at FROM app.feishu_flows WHERE wid=$1 AND stage IN ('preparing','qr','polling','sending') ORDER BY next_at LIMIT 1",w).unwrap_or(now()+60000))
    }
}
impl PgWrite {
    pub async fn feishu_manage(
        &mut self,
        action: &str,
        v: &Value,
        cipher: &WorkspaceCipher,
        shared: Option<&str>,
        hooks: &Services,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        if action == "save" {
            let app = text(&v["appId"], 100)?;
            let secret = text(&v["appSecret"], 300)?;
            let bot = text(&v["botId"], 100)?;
            let brand = if v["brand"] == "lark" {
                "lark"
            } else {
                "feishu"
            };
            if !app.starts_with("cli_") {
                return Err(error("App ID 无效"));
            }
            self.require_private_feishu(app).await?;
            if shared == Some(app) {
                return Err(error("该应用不能用作私人飞书应用"));
            }
            if val!(
                self,
                "SELECT EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2)",
                w,
                app
            ) {
                return Err(error("该应用已添加"));
            }
            if val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_cleanup WHERE wid=$1 AND app_id=$2)",
                w,
                app
            ) {
                return Err(error("该应用的历史记录正在清理，请稍后再添加"));
            }
            let connector = id();
            hooks
                .connector(
                    self,
                    Connector::Create {
                        id: &connector,
                        bot,
                        brand,
                    },
                )
                .await?;
            exec!(
                self,
                "INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,app_secret,bot_id,brand,created_at) VALUES($1,$2,$3,$4,$5,$6,$7)",
                w,
                &connector,
                app,
                cipher.encrypt(secret)?,
                bot,
                brand,
                now()
            );
            self.notify_on_commit(PRIVATE);
            return Ok(json!({"id":connector}));
        }
        if let Some((kind, op)) = action.split_once('/')
            && matches!(kind, "register" | "user-auth")
        {
            if op == "cancel" {
                exec!(
                    self,
                    "DELETE FROM app.feishu_flows WHERE wid=$1 AND kind=$2",
                    w,
                    kind
                );
                return Ok(json!({"ok":true}));
            }
            let owner = if kind == "register" {
                let bot = text(&v["botId"], 100)?;
                hooks.connector(self, Connector::ValidateBot(bot)).await?;
                bot
            } else {
                let id = text(&v["id"], 100)?;
                self.feishu_app(id).await?;
                id
            };
            let n = exec!(
                self,
                "INSERT INTO app.feishu_flows AS f(wid,kind,generation,stage,owner_id) VALUES($1,$2,$3,'preparing',$4) ON CONFLICT(wid,kind) DO UPDATE SET generation=excluded.generation,step_attempt=NULL,step_epoch=NULL,step_receipt=NULL,owner_id=excluded.owner_id,stage='preparing',payload=NULL,scan_digest=NULL,scan_cipher=NULL,url=NULL,expires_at=NULL,next_at=0,error=NULL WHERE f.stage IN ('done','error','unknown')",
                w,
                kind,
                Uuid::new_v4(),
                owner
            );
            if n != 1 {
                return Err(error(if kind == "register" {
                    "已有进行中的扫码，请先取消"
                } else {
                    "已有进行中的授权，请先取消"
                }));
            }
            self.notify_on_commit(AUTHORIZE);
            return Ok(json!({"started":true}));
        }
        let connector = text(&v["id"], 100)?;
        let a = self.feishu_app(connector).await?;
        let app = value(&a["app_id"]);
        if action == "bind/start" {
            let code = format!("{}", 100000 + u32::from_le_bytes(random()?) % 900000);
            if exec!(
                self,
                "UPDATE app.personal_feishu_apps SET bind_code=$3,bind_expires_at=$4 WHERE wid=$1 AND connector_id=$2 AND owner_open_id IS NULL",
                w,
                connector,
                hash(&code),
                now() + 600000
            ) != 1
            {
                return Err(error("已绑定主人"));
            }
            return Ok(json!({"code":code}));
        }
        let changed = error("连接器已变化，请刷新后重试");
        let version = number(&v["version"]).ok_or_else(|| changed.clone())?;
        match action {
            "receiver" => {
                let bot = text(&v["botId"], 100)?;
                hooks
                    .connector(
                        self,
                        Connector::Receiver {
                            id: connector,
                            version,
                            bot,
                        },
                    )
                    .await?;
                if a["bot_id"] != bot || matches!(value(&a["profile_status"]), "unknown" | "error")
                {
                    exec!(
                        self,
                        "UPDATE app.personal_feishu_apps SET bot_id=$3,profile_revision=profile_revision+1,profile_status='pending' WHERE wid=$1 AND connector_id=$2",
                        w,
                        connector,
                        bot
                    );
                    self.notify_on_commit(PROFILE)
                }
            }
            "toggle" => {
                let enabled = v["enabled"].as_bool().ok_or(changed)?;
                hooks
                    .connector(
                        self,
                        Connector::Toggle {
                            id: connector,
                            version,
                            enabled,
                        },
                    )
                    .await?;
                exec!(
                    self,
                    "UPDATE app.personal_feishu_apps SET connection=$3,socket_attempt=NULL,socket_epoch=NULL,socket_receipt=NULL,error=NULL WHERE wid=$1 AND connector_id=$2",
                    w,
                    connector,
                    if enabled { "idle" } else { "disabled" }
                );
            }
            "delete" => {
                exec!(
                    self,
                    "INSERT INTO app.feishu_cleanup(wid,app_id) VALUES($1,$2)",
                    w,
                    app
                );
                self.notify_on_commit("feishu.maintenance");
                exec!(
                    self,
                    "DELETE FROM app.feishu_flows WHERE wid=$1 AND kind='user-auth' AND owner_id=$2",
                    w,
                    connector
                );
                exec!(
                    self,
                    "DELETE FROM app.personal_feishu_apps WHERE wid=$1 AND connector_id=$2",
                    w,
                    connector
                );
                hooks
                    .connector(
                        self,
                        Connector::Delete {
                            id: connector,
                            version,
                        },
                    )
                    .await?;
            }
            _ => return Err(CoreError::Invalid),
        }
        self.notify_on_commit(PRIVATE);
        Ok(json!({"ok":true}))
    }
    // Take the same parent lock as D06 and the bot_scope trigger before
    // locking any application row, including in result registration.
    pub(super) async fn lock_application_bot(
        &mut self,
        app: Option<&str>,
        connector: Option<&str>,
    ) -> Result<()> {
        let w = self.context().wid();
        let status: Option<String> = opt!(
            self,
            "SELECT b.status FROM app.bots b JOIN app.personal_feishu_apps a
            ON (a.wid,a.bot_id)=(b.wid,b.id) WHERE a.wid=$1 AND (a.app_id=$2 OR a.connector_id=$3)
            FOR UPDATE OF b",
            w,
            app,
            connector
        );
        if status.is_some_and(|s| s != "active") {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    pub async fn claim_private_socket(
        &mut self,
        app: &str,
        attempt: Uuid,
        leased: bool,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if leased {
            return Err(CoreError::Forbidden);
        }
        self.require_private_feishu(app).await?;
        self.lock_application_bot(Some(app), None).await?;
        let w = self.context().wid();
        if exec!(
            self,
            "UPDATE app.personal_feishu_apps SET connection='busy',socket_attempt=$3,socket_epoch=$4,socket_receipt=NULL WHERE wid=$1 AND app_id=$2 AND connection<>'disabled'",
            w,
            app,
            attempt,
            self.fence().epoch() as i64
        ) != 1
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
    pub async fn feishu_connect_state(
        &mut self,
        app: &str,
        status: &str,
        info: Option<&Value>,
    ) -> Result<()> {
        self.lock_application_bot(Some(app), None).await?;
        let w = self.context().wid();
        if exec!(
            self,
            "UPDATE app.personal_feishu_apps SET connection=$3,groups_failures=CASE WHEN $3='connected' THEN 0 ELSE groups_failures END,groups_next_at=CASE WHEN $3='connected' THEN 0 ELSE groups_next_at END,bot_open_id=COALESCE($4,bot_open_id),bot_name=COALESCE($5,bot_name),bot_avatar=COALESCE($6,bot_avatar) WHERE wid=$1 AND app_id=$2 AND connection<>'disabled'",
            w,
            app,
            status,
            info.and_then(|i| i["open_id"].as_str()),
            info.and_then(|i| i["app_name"].as_str()),
            info.and_then(|i| i["avatar_url"].as_str())
        ) != 1
        {
            return Err(CoreError::Forbidden);
        }
        if status == "connected" {
            self.notify_on_commit("feishu.groups");
        }
        Ok(())
    }
    pub async fn claim_feishu_flow(&mut self, cipher: &WorkspaceCipher) -> Result<Option<Flow>> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.feishu_flows SET stage='unknown',payload=NULL,scan_digest=NULL,scan_cipher=NULL,url=NULL,expires_at=NULL WHERE wid=$1 AND stage='sending' AND next_at<=$2",
            w,
            now()
        );
        type FlowRow = (String, String, Uuid, Option<String>, Option<i64>, Uuid);
        let next: Option<FlowRow> = row!(
            self,
            "WITH due AS (SELECT kind FROM app.feishu_flows WHERE wid=$1 AND stage IN ('qr','preparing','polling') AND next_at<=$2 ORDER BY next_at,kind LIMIT 1 FOR UPDATE SKIP LOCKED) UPDATE app.feishu_flows SET stage='sending',step_attempt=gen_random_uuid(),step_epoch=$3,step_receipt=NULL,next_at=$2+60000 WHERE wid=$1 AND kind IN (SELECT kind FROM due) RETURNING kind,owner_id,generation,payload,expires_at,step_attempt",
            w,
            now(),
            self.fence().epoch() as i64
        );
        let Some((kind, owner, generation, payload, expires, attempt)) = next else {
            return Ok(None);
        };
        let payload = match payload.map(|s| cipher.decrypt_json(&s)).transpose() {
            Ok(v) => v,
            Err(_) => {
                exec!(
                    self,
                    "UPDATE app.feishu_flows SET stage='error',payload=NULL,scan_digest=NULL,scan_cipher=NULL,url=NULL WHERE wid=$1 AND kind=$2 AND generation=$3",
                    w,
                    &kind,
                    generation
                );
                return Ok(None);
            }
        };
        Ok(Some(Flow {
            attempt,
            kind,
            owner,
            generation,
            payload,
            expires,
        }))
    }
    pub async fn settle_feishu_flow(
        &mut self,
        flow: &Flow,
        step: Result<Step>,
        token: Option<&str>,
        cipher: &WorkspaceCipher,
        shared: Option<&str>,
        hooks: &Services,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        let row: Option<Uuid> = opt!(
            self,
            "SELECT generation FROM app.feishu_flows WHERE wid=$1 AND kind=$2 AND generation=$3 AND (stage='sending' OR (stage='unknown' AND $6 AND step_receipt IS NULL)) AND step_attempt=$4 AND step_epoch=$5 FOR UPDATE",
            w,
            &flow.kind,
            flow.generation,
            flow.attempt,
            self.fence().epoch() as i64,
            matches!(&step, Ok(Step::Registered { .. } | Step::Authorized { .. }))
        );
        if row.is_none() {
            return Ok(());
        }
        let stage = match step {
            Ok(Step::Wait {
                payload,
                url,
                until,
                delay,
            }) => {
                exec!(
                    self,
                    "UPDATE app.feishu_flows SET stage=$3,payload=$4,url=COALESCE($5,url),expires_at=$6,next_at=$7,scan_digest=COALESCE($8,scan_digest),scan_cipher=COALESCE($9,scan_cipher) WHERE wid=$1 AND kind=$2",
                    w,
                    &flow.kind,
                    if flow.kind == "register" {
                        "qr"
                    } else {
                        "polling"
                    },
                    cipher.encrypt_json(&payload)?,
                    url,
                    until,
                    now() + delay,
                    token.map(hash),
                    token.map(|s| cipher.encrypt(s)).transpose()?
                );
                return Ok(());
            }
            Ok(Step::Registered {
                app,
                secret,
                brand,
                owner,
            }) => {
                self.feishu_manage(
                    "save",
                    &json!({"appId":app,"appSecret":secret,"botId":flow.owner,"brand":brand}),
                    cipher,
                    shared,
                    hooks,
                )
                .await?;
                exec!(
                    self,
                    "UPDATE app.personal_feishu_apps SET owner_open_id=$3 WHERE wid=$1 AND app_id=$2",
                    w,
                    app,
                    owner
                );
                "done"
            }
            Ok(Step::Authorized { actor, grant }) => {
                if exec!(
                    self,
                    "UPDATE app.personal_feishu_apps SET owner_open_id=$3,user_token=$4,user_scopes_json=$5,user_token_expires_at=$6,refresh_state=NULL,refresh_receipt=NULL,refresh_attempt=NULL,bind_code=NULL,bind_expires_at=NULL WHERE wid=$1 AND connector_id=$2 AND (owner_open_id IS NULL OR owner_open_id=$3)",
                    w,
                    &flow.owner,
                    &actor,
                    cipher.encrypt_json(&grant)?,
                    grant["scope"].to_string(),
                    number(&grant["expiresAt"])
                ) == 1
                {
                    "done"
                } else {
                    "error"
                }
            }
            Err(CoreError::UnknownEffect) => "unknown",
            Err(_) => "error",
        };
        exec!(
            self,
            "UPDATE app.feishu_flows SET stage=$3,payload=NULL,url=NULL,expires_at=NULL,scan_digest=NULL,scan_cipher=NULL WHERE wid=$1 AND kind=$2",
            w,
            &flow.kind,
            stage
        );
        Ok(())
    }
    pub async fn feishu_queue_profile(&mut self, bot: &str) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.personal_feishu_apps SET profile_status='pending',profile_revision=profile_revision+1 WHERE wid=$1 AND bot_id=$2 AND bot_id IN (SELECT id FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' FOR UPDATE) AND profile_status IS DISTINCT FROM 'unknown' AND profile_status IS DISTINCT FROM 'sending'",
            w,
            bot
        );
        self.notify_on_commit(PROFILE);
        Ok(())
    }
    pub async fn feishu_claim_profile(&mut self) -> Result<Option<(String, String, String, i64)>> {
        let w = self.context().wid();
        Ok(row!(self,"WITH due AS MATERIALIZED (SELECT a.connector_id,a.bot_id FROM app.personal_feishu_apps a JOIN app.bots b ON (b.wid,b.id)=(a.wid,a.bot_id)
 WHERE a.wid=$1 AND a.profile_status='pending' AND a.connection<>'disabled' AND b.status='active' AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE h.wid=a.wid AND (h.app_id=a.app_id OR h.connector_id=a.connector_id))
            AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(a.wid,a.bot_id) AND r.role='finance_assistant') ORDER BY a.created_at,a.connector_id LIMIT 1 FOR UPDATE OF b SKIP LOCKED)
 UPDATE app.personal_feishu_apps SET profile_status='sending',profile_receipt=NULL,profile_started_at=$2,profile_epoch=$3 WHERE wid=$1 AND (connector_id,bot_id) IN (SELECT connector_id,bot_id FROM due) AND profile_status='pending' AND connection<>'disabled' RETURNING connector_id,app_id,bot_id,profile_revision",w,now(),self.fence().epoch() as i64))
    }
    pub async fn feishu_profile_finish(
        &mut self,
        id: &str,
        revision: i64,
        status: &str,
    ) -> Result<()> {
        self.lock_application_bot(None, Some(id)).await?;
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.personal_feishu_apps SET profile_status=$4 WHERE wid=$1 AND connector_id=$2 AND profile_revision=$3 AND (profile_status='sending' OR (profile_status='unknown' AND profile_receipt IS NULL AND profile_epoch=$5 AND $4='publication'))",
            w,
            id,
            revision,
            status,
            self.fence().epoch() as i64
        );
        Ok(())
    }
    pub async fn feishu_recover_profile(&mut self) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.personal_feishu_apps SET profile_status='unknown' WHERE wid=$1 AND profile_status='sending' AND bot_id IN (SELECT b.id FROM app.bots b WHERE b.wid=$1 AND b.status='active'
              AND EXISTS(SELECT FROM app.personal_feishu_apps a WHERE a.wid=b.wid AND a.bot_id=b.id AND a.profile_status='sending') ORDER BY b.id FOR UPDATE SKIP LOCKED)
            AND (profile_epoch IS DISTINCT FROM $2 OR profile_started_at IS NULL OR profile_started_at<$3-60000 OR profile_started_at>$3)",
            w,self.fence().epoch() as i64,now()
        );
        Ok(())
    }
}

impl PgWrite {
    /// D17 calls on demand before an owner-only operation. Hold no database
    /// locks while exchanging a rotating refresh token. Only an explicit
    /// invalid_grant invalidates the saved credentials.
    pub async fn feishu_user_access(
        &mut self,
        app: &str,
        task: &str,
        other_group: bool,
        cipher: &WorkspaceCipher,
    ) -> Result<Access> {
        self.feishu_access_for_request(app, task, other_group, cipher, None)
            .await
    }
    /// If OpenAPI explicitly refused this token, a concurrent rotation can
    /// already have supplied a different one. Avoid rotating it a second time.
    pub async fn feishu_access_for_request(
        &mut self,
        app: &str,
        task: &str,
        other_group: bool,
        cipher: &WorkspaceCipher,
        rejected: Option<&str>,
    ) -> Result<Access> {
        self.feishu_authorize_tool(task, true, other_group, None)
            .await?;
        self.lock_application_bot(Some(app), None).await?;
        let w = self.context().wid();
        type GrantRow = (
            String,
            Option<String>,
            Option<Uuid>,
            Option<i64>,
            Option<i64>,
        );
        let row: Option<GrantRow> = row!(
            self,
            "SELECT user_token,refresh_state,refresh_attempt,refresh_epoch,refresh_at FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND owner_open_id IS NOT NULL AND user_token IS NOT NULL AND connection<>'disabled' FOR UPDATE",
            w,
            app
        );
        let (stored, status, active, epoch, at) = row.ok_or(error("主人尚未完成飞书授权"))?;
        let v: Value = cipher.decrypt_json(&stored)?;
        if status.as_deref() == Some("sending") {
            let t = now();
            if let Some(attempt) = active
                && epoch == Some(self.fence().epoch() as i64)
                && at.is_some_and(|start| (t - 60000..=t).contains(&start))
            {
                return Ok(Access::Wait(attempt));
            }
            exec!(
                self,
                "UPDATE app.personal_feishu_apps SET refresh_state='unknown',refresh_at=$3 WHERE wid=$1 AND app_id=$2",
                w,
                app,
                t
            );
            return Ok(Access::Backoff);
        }
        if let Some(token) = cached_token(&v, status.as_deref(), at, rejected)? {
            return Ok(Access::Ready(token));
        }
        let attempt = Uuid::new_v4();
        exec!(
            self,
            "UPDATE app.personal_feishu_apps SET refresh_state='sending',refresh_receipt=NULL,refresh_attempt=$3,refresh_epoch=$4,refresh_at=$5 WHERE wid=$1 AND app_id=$2",
            w,
            app,
            attempt,
            self.fence().epoch() as i64,
            now()
        );
        Ok(Access::Refresh {
            attempt,
            token: text(&v["refreshToken"], 16384)?.to_owned(),
        })
    }
    pub async fn feishu_refresh_result(
        &mut self,
        app: &str,
        attempt: Uuid,
        cipher: &WorkspaceCipher,
        result: Result<&Value>,
    ) -> Result<()> {
        self.lock_application_bot(Some(app), None).await?;
        let w = self.context().wid();
        let state = match result {
            Ok(_) => "done",
            Err(CoreError::Unauthorized) => "denied",
            Err(CoreError::StaleFence | CoreError::Busy) => "not_started",
            Err(_) => "unknown",
        };
        let v = result.ok();
        let n=exec!(self,"UPDATE app.personal_feishu_apps SET refresh_state=$5,refresh_at=$9,
 user_token=CASE WHEN $5 IN ('unknown','not_started') THEN user_token ELSE $6 END,
 user_token_expires_at=CASE WHEN $5 IN ('unknown','not_started') THEN user_token_expires_at ELSE $7 END,
 user_scopes_json=CASE WHEN $5 IN ('unknown','not_started') THEN user_scopes_json ELSE $8 END
 WHERE wid=$1 AND app_id=$2 AND (refresh_state='sending' OR (refresh_state='unknown' AND refresh_receipt IS NULL AND $5='done')) AND refresh_attempt=$3 AND refresh_epoch=$4",w,app,attempt,self.fence().epoch() as i64,state,v.map(|x|cipher.encrypt_json(x)).transpose()?,v.and_then(|x|number(&x["expiresAt"])),v.map_or("[]".into(),|x|x["scope"].to_string()),now());
        if n != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    /// Delete at most one batch in this transaction. Children referencing a
    /// delivery must be gone before deleting the part used to locate them.
    async fn clean_removed_feishu(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let Some(app): Option<String> = opt!(
            self,
            "SELECT app_id FROM app.feishu_cleanup WHERE wid=$1 ORDER BY app_id LIMIT 1 FOR UPDATE SKIP LOCKED",
            w
        ) else {
            return Ok(false);
        };
        let ids = sqlx::query_scalar::<_, String>(REMOVED_PARTS)
            .bind(w)
            .bind(&app)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        if !ids.is_empty() {
            exec!(self, REMOVE_WAITING, w, &ids);
            exec!(self, REMOVE_RECONCILIATIONS, w, &ids);
            exec!(self, REMOVE_PARTS, w, &ids, &app);
            return Ok(true);
        }
        for table in [
            "personal_feishu_messages",
            "personal_feishu_outbound",
            "feishu_group_settings",
            "feishu_users",
            "feishu_chat_history",
            "feishu_jev_decisions",
            "feishu_task_actions",
            "feishu_sticker_keys",
            "feishu_topic_aliases",
            "feishu_destinations",
            "feishu_subscriptions",
        ] {
            let sql = format!(
                "DELETE FROM app.{table} WHERE wid=$1 AND ctid IN
                (SELECT ctid FROM app.{table} WHERE wid=$1 AND app_id=$2 LIMIT 64 FOR UPDATE)"
            );
            if exec!(self, &sql, w, &app) > 0 {
                return Ok(true);
            }
        }
        exec!(
            self,
            "DELETE FROM app.feishu_cleanup WHERE wid=$1 AND app_id=$2",
            w,
            &app
        );
        Ok(true)
    }
    pub async fn feishu_maintenance(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let cleaning = self.clean_removed_feishu().await?;
        let n = exec!(
            self,
            "DELETE FROM app.feishu_nonce WHERE wid=$1 AND nonce IN (SELECT nonce FROM app.feishu_nonce WHERE wid=$1 AND deadline<=$2 ORDER BY deadline LIMIT 256)",
            w,
            now()
        );
        exec!(
            self,
            "UPDATE app.personal_feishu_apps SET refresh_state='unknown',refresh_at=$3::bigint+60000 WHERE wid=$1 AND refresh_state='sending' AND bot_id IN (SELECT b.id FROM app.bots b WHERE b.wid=$1 AND b.status='active'
              AND EXISTS(SELECT FROM app.personal_feishu_apps a WHERE a.wid=b.wid AND a.bot_id=b.id AND a.refresh_state='sending') ORDER BY b.id FOR UPDATE SKIP LOCKED) AND (refresh_epoch IS DISTINCT FROM $2 OR refresh_at IS NULL OR refresh_at<$3 OR refresh_at>$3+60000)",
            w,
            self.fence().epoch() as i64,
            now() - 60000
        );
        self.feishu_recover_profile().await?;
        Ok(self.probe_feishu_inbound().await? || cleaning || n == 256)
    }
}
pub enum Access {
    Ready(String),
    Refresh { attempt: Uuid, token: String },
    Wait(Uuid),
    Backoff,
}

fn cached_token(
    v: &Value,
    status: Option<&str>,
    at: Option<i64>,
    rejected: Option<&str>,
) -> Result<Option<String>> {
    let t = now();
    let remaining = number(&v["expiresAt"])
        .unwrap_or_default()
        .saturating_sub(t);
    if status == Some("sending") {
        return Ok(None);
    }
    const REFRESH_BACKOFF_MS: i64 = 5000;
    let backoff = matches!(status, Some("unknown" | "not_started"))
        && at.is_some_and(|start| start <= t && t.saturating_sub(start) < REFRESH_BACKOFF_MS);
    let token = value(&v["accessToken"]);
    if !token.is_empty()
        && Some(token) != rejected
        && remaining > 15000
        && (remaining > 300000 || backoff || rejected.is_some())
    {
        return Ok(Some(text(&v["accessToken"], 16384)?.to_owned()));
    }
    if backoff {
        return Err(CoreError::Busy);
    }
    Ok(None)
}

impl<M: Send> PgTx<M> {
    pub async fn feishu_custom_avatar(
        &mut self,
        bot: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<(&'static str, Vec<u8>)>> {
        let w = self.context().wid();
        let profile: Option<String> = opt!(
            self,
            "SELECT appearance_json FROM app.bot_appearance WHERE wid=$1 AND bot_id=$2",
            w,
            bot
        );
        let Some(profile) = profile else {
            return Ok(None);
        };
        let appearance = parse(&profile);
        let Some(id) = core_domain::domains::bots::custom(&appearance) else {
            return Ok(None);
        };
        let encoded:String=opt!(self,"SELECT ciphertext FROM app.bot_custom_avatars WHERE wid=$1 AND id=$2 AND workspace_id='personal' AND owner_user_id='local-owner'",w,id).ok_or(CoreError::NotFound)?;
        core_domain::domains::bots::avatar(&cipher.decrypt(&encoded)?).map(Some)
    }
}

// Find the bounded parent batch before touching either child table.
// These keys match feishu_removed_parts, feishu_waiting_part and feishu_evidence.
pub(super) const REMOVED_PARTS: &str = "SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 ORDER BY id LIMIT 64 FOR UPDATE";
pub(super) const REMOVE_WAITING: &str =
    "DELETE FROM app.feishu_reply_waiting WHERE wid=$1 AND waiting_for=ANY($2::text[])";
pub(super) const REMOVE_RECONCILIATIONS: &str =
    "DELETE FROM app.feishu_delivery_reconciliations WHERE wid=$1 AND part_id=ANY($2::text[])";
pub(super) const REMOVE_PARTS: &str =
    "DELETE FROM app.feishu_delivery_parts WHERE wid=$1 AND id=ANY($2::text[]) AND app_id=$3";

impl crate::postgres::PgRead {
    /// Owner state projection. Credentials, provider errors and receipts
    /// never enter the app list, even in an intermediate JSON object.
    pub async fn feishu_state(&mut self, cipher: &WorkspaceCipher) -> Result<Value> {
        let mut state = self.feishu_flow_state(cipher).await?;
        let w = self.context().wid();
        state["apps"]=Value::Array(list!(self,"SELECT jsonb_build_object(
            'id',a.connector_id,'appId',a.app_id,'brand',a.brand,'status',CASE WHEN b.status='archived' AND a.connection<>'disabled' THEN 'idle' ELSE a.connection END,
            'error',CASE WHEN a.error IS NOT NULL THEN '飞书连接失败，请稍后重试' END,
            'ownerBound',coalesce(a.owner_open_id<>'',false),'botId',a.bot_id,'botName',coalesce(b.name,''),
            'enabled',c.enabled=1,'version',c.version,'name',nullif(a.bot_name,''),
            'avatarUrl',nullif(a.bot_avatar,''),'profileStatus',a.profile_status,
            'groupCount',(SELECT count(*) FROM app.feishu_group_settings g WHERE g.wid=a.wid AND g.app_id=a.app_id AND g.in_group=1),
            'userAuthorized',coalesce(a.user_token<>'',false),'userScopes',a.user_scopes_json::jsonb,
            'userExpiresAt',a.user_token_expires_at)
          FROM app.personal_feishu_apps a
          JOIN app.personal_connectors c ON (c.wid,c.id)=(a.wid,a.connector_id)
          JOIN app.bots b ON (b.wid,b.id)=(a.wid,a.bot_id)
          WHERE a.wid=$1 AND b.status<>'deleted' AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE h.wid=a.wid AND (h.app_id=a.app_id OR h.connector_id=a.connector_id))
            AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(a.wid,a.bot_id) AND r.role='finance_assistant') ORDER BY a.created_at,a.connector_id",w));
        Ok(state)
    }
}
