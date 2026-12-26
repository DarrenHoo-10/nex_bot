use super::*;

impl PgWrite {
    pub async fn create_bot(
        &mut self,
        links: &Ports,
        data: &Value,
        external: bool,
    ) -> Result<String> {
        let name = text(&data["name"], 80)?;
        let initial = data.get("appearance").map(appearance).transpose()?;
        if !external && initial.as_ref().is_some_and(|v| v["kind"] == "external") {
            return Err(fail("请选择有效的头像"));
        }
        let instructions = instructions(&data["instructions"])?;
        self.lock_workflow().await?;
        let connection: Option<String> = if external {
            None
        } else {
            sqlx::query_scalar("SELECT id FROM app.model_connections WHERE wid=app.current_wid() AND (is_default OR id='default') AND status<>'revoked' ORDER BY is_default DESC LIMIT 1")
                .fetch_optional(self.connection()).await.map_err(db_error)?
        };
        let id = Uuid::new_v4().to_string();
        if let Some(avatar) = initial.as_ref().and_then(custom) {
            self.check_avatar(avatar).await?;
        }
        sqlx::query("INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,instructions,status,model_connection_id,created_at)
          VALUES(app.current_wid(),$1,'personal','local-owner',$2,$3,'active',$4,$5)")
            .bind(&id).bind(name).bind(instructions).bind(connection).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        if let Some(v) = initial {
            self.write_appearance(&id, &v.to_string()).await?;
        }
        let (mode, policy) = if external {
            ("ask", json!({"tools":[],"inheritDefaults":false}))
        } else {
            (
                "allow_scoped",
                json!({"tools":skills::CATALOG.basic_actions,"inheritDefaults":true}),
            )
        };
        sqlx::query("INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode)
          VALUES(app.current_wid(),$1,'personal','local-owner',$2,$3)").bind(&id).bind(policy.to_string()).bind(mode).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.bot_public_profiles(wid,bot_id,workspace_id,owner_user_id) VALUES(app.current_wid(),$1,'personal','local-owner')")
            .bind(&id).execute(self.connection()).await.map_err(db_error)?;
        links
            .update(self, &id, Update::Created { external })
            .await?;
        Ok(id)
    }
    pub async fn update_bot(
        &mut self,
        links: &Ports,
        key: &WorkspaceCipher,
        action: Action,
        access: &Access,
        data: &Value,
    ) -> Result<Value> {
        let id = text(&data["id"], 100)?;
        if action.local_only() {
            local(access.platform.is_some())?
        }
        if matches!(action, Action::Model | Action::Approval) {
            self.lock_workflow().await?;
        }
        let bot = self.lock_bot(id).await?;
        let mut response = json!({"ok":true});
        let (event, detail) = match action {
            Action::Profile => {
                let name = text(&data["name"], 80)?;
                let instructions = instructions(&data["instructions"])?;
                let tags = expertise(data)?;
                if bot.status != "active" || editor_version(data) != Some(bot.version) {
                    return Err(fail("助手已被更新，请刷新"));
                }
                sqlx::query("UPDATE app.bots SET name=$2,instructions=$3,version=version+1 WHERE wid=app.current_wid() AND id=$1")
                    .bind(id).bind(name).bind(instructions).execute(self.connection()).await.map_err(db_error)?;
                if let Some(tags) = tags {
                    sqlx::query("UPDATE app.bot_public_profiles SET expertise_json=$2 WHERE wid=app.current_wid() AND bot_id=$1")
                        .bind(id).bind(json!(tags).to_string()).execute(self.connection()).await.map_err(db_error)?;
                }
                if name != bot.name {
                    links.update(self, id, Update::ProfileChanged).await?
                }
                ("agent.profile.update", json!({"version":bot.version+1}))
            }
            Action::Policy => {
                let policy = policy(data)?;
                let ver = editor_version(data)
                    .filter(|v| *v > 0)
                    .ok_or_else(|| fail("权限已变化，请刷新"))?;
                let n=sqlx::query("UPDATE app.bot_policies SET policy_json=$2,approval_mode='allow_scoped',version=version+1 WHERE wid=app.current_wid() AND bot_id=$1 AND version=$3")
                    .bind(id).bind(policy.to_string()).bind(ver).execute(self.connection()).await.map_err(db_error)?.rows_affected();
                if n != 1 {
                    return Err(fail("权限已变化，请刷新"));
                }
                (
                    "agent.policy.update",
                    json!({"version":ver+1,"tools":policy["tools"]}),
                )
            }
            Action::Approval => {
                let mode = data["mode"]
                    .as_str()
                    .filter(|v| matches!(*v, "standard" | "full"))
                    .ok_or_else(|| fail("权限模式无效"))?;
                if !version(&data["version"], links.approval_version(self, id).await?) {
                    return Err(fail("权限模式已变化，请刷新"));
                }
                links
                    .update(
                        self,
                        id,
                        Update::Approval {
                            mode,
                            version: &data["version"],
                        },
                    )
                    .await?;
                ("agent.approval_mode.update", json!({"mode":mode}))
            }
            Action::Appearance => {
                let next = appearance(&data["appearance"])?;
                if next["kind"] == "external" && access.platform.as_deref() != next["id"].as_str() {
                    return Err(fail("请选择有效的头像"));
                }
                if bot.status != "active" {
                    return Err(fail("助手已归档"));
                }
                let (old,ver)=sqlx::query_as::<_,(String,i64)>("SELECT appearance_json,version FROM app.bot_appearance WHERE wid=app.current_wid() AND bot_id=$1")
                    .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or_default();
                if editor_version(data) != Some(ver) {
                    return Err(fail("头像已在其他设备更新，请关闭后重新打开"));
                }
                if let Some(avatar) = custom(&next) {
                    self.check_avatar(avatar).await?
                }
                let encoded = next.to_string();
                self.write_appearance(id, &encoded).await?;
                if let Ok(prev) = serde_json::from_str(&old)
                    && let Some(a) = custom(&prev)
                    && Some(a) != custom(&next)
                {
                    self.drop_avatar(a, None).await?
                }
                if old != encoded {
                    links.update(self, id, Update::ProfileChanged).await?
                }
                ("agent.appearance.update", json!({"version":ver+1}))
            }
            Action::Model => {
                if bot.status != "active" {
                    return Err(fail("助手已归档"));
                }
                let (connection, saved) = self
                    .save_bot_model(
                        &Bot {
                            id,
                            connection: bot.connection.as_deref(),
                            external: false,
                        },
                        data,
                    )
                    .await?;
                sqlx::query("UPDATE app.bots SET model_connection_id=$2 WHERE wid=app.current_wid() AND id=$1")
                    .bind(id).bind(&connection).execute(self.connection()).await.map_err(db_error)?;
                let selected = Bot {
                    id,
                    connection: Some(&connection),
                    external: false,
                };
                self.task_model(key, &selected, None, None).await?;
                response["selection"] = self
                    .model_book(Some(id))
                    .await?
                    .require(&connection)?
                    .selected();
                let mut detail = saved;
                detail["connectionId"] = json!(connection);
                ("agent.model.update", detail)
            }
            _ => return Err(CoreError::Invalid),
        };
        self.bot_change(links, id, event, detail).await?;
        Ok(response)
    }
    /// D02 calls this before linking a user portrait, under the same lock
    /// used by the last-reference check.
    pub async fn check_avatar(&mut self, id: &str) -> Result<()> {
        sqlx::query_scalar::<_,String>("SELECT id FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' FOR UPDATE")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||fail("自定义头像不存在或已过期，请重新上传"))?;
        Ok(())
    }
    async fn write_appearance(&mut self, id: &str, v: &str) -> Result<()> {
        sqlx::query("INSERT INTO app.bot_appearance(wid,bot_id,appearance_json,version) VALUES(app.current_wid(),$1,$2,1)
        ON CONFLICT(wid,bot_id) DO UPDATE SET appearance_json=excluded.appearance_json,version=bot_appearance.version+1")
            .bind(id).bind(v).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn upload_avatar(
        &mut self,
        links: &Ports,
        key: &WorkspaceCipher,
        v: &Value,
    ) -> Result<Value> {
        let raw = v["data"].as_str().unwrap_or_default().trim();
        let (mime, bytes) = avatar(raw)?;
        self.prune_avatars().await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO app.bot_custom_avatars(wid,id,workspace_id,owner_user_id,mime,size,ciphertext,created_at)
        VALUES(app.current_wid(),$1,'personal','local-owner',$2,$3,$4,$5)")
            .bind(&id).bind(mime).bind(bytes.len() as i64).bind(key.encrypt(raw)?).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        links
            .update(
                self,
                &id,
                Update::Audit {
                    action: "agent.avatar.upload",
                    detail: json!({"mime":mime,"size":bytes.len()}),
                },
            )
            .await?;
        Ok(json!({"id":id,"mime":mime,"size":bytes.len(),"url":format!("/api/bots/avatars/{id}")}))
    }
    /// Both the user portrait and every bot (including archived bots) count.
    async fn avatar_referenced(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bot_appearance WHERE wid=app.current_wid()
          AND CASE WHEN appearance_json IS JSON THEN appearance_json::jsonb @> jsonb_build_object('kind','custom','id',$1::text) ELSE false END)
          OR EXISTS(SELECT FROM app.user_preferences WHERE wid=app.current_wid() AND key='user.avatar'
          AND value_json::jsonb->'appearance' @> jsonb_build_object('kind','custom','id',$1::text))")
          .bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn drop_avatar(&mut self, id: &str, operation: Option<&str>) -> Result<()> {
        let found=sqlx::query_scalar::<_,String>("SELECT id FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' FOR UPDATE")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if found.is_none() || self.avatar_referenced(id).await? {
            return Ok(());
        }
        let key=sqlx::query_scalar::<_,String>("DELETE FROM app.bot_avatar_objects WHERE wid=app.current_wid() AND avatar_id=$1 RETURNING object_key").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(key) = key {
            self.queue_object(operation, id, &key).await?;
        }
        sqlx::query("DELETE FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND id=$1")
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    async fn prune_avatars(&mut self) -> Result<()> {
        let ids=sqlx::query_as::<_,(String,i64)>("SELECT id,created_at FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND workspace_id='personal' AND owner_user_id='local-owner' ORDER BY created_at DESC,id").fetch_all(self.connection()).await.map_err(db_error)?;
        let mut kept = 0;
        for (id, at) in ids {
            if self.avatar_referenced(&id).await? {
                continue;
            }
            if at < now() - 86400000 || kept >= 10 {
                self.drop_avatar(&id, None).await?
            } else {
                kept += 1
            }
        }
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn avatar_bytes(
        &mut self,
        key: &WorkspaceCipher,
        id: &str,
    ) -> Result<(&'static str, Vec<u8>)> {
        let absent = || error(404, "头像不存在");
        if !valid_id(id) {
            return Err(absent());
        }
        let encoded=sqlx::query_scalar::<_,String>("SELECT ciphertext FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner'")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(absent)?;
        avatar(&key.decrypt(&encoded)?)
    }
}

impl<M: Send> PgTx<M> {
    /// D03/D07 join inbox metadata and D09 settings to these fields. Local
    /// tools reflect policyTools(), while external bots keep the stored policy.
    pub async fn bot_profiles(&mut self, external: &[String]) -> Result<Vec<Value>> {
        let mut rows=sqlx::query_scalar::<_,Value>("SELECT json_build_object(
            'id',b.id,'name',b.name,'instructions',b.instructions,'version',b.version,
            'memory_epoch',b.memory_epoch,'created_at',b.created_at,'replaces_id',r.bot_id,
            'appearance_json',a.appearance_json,'appearance_version',coalesce(a.version,0),
            'policy_json',p.policy_json,'policy_version',p.version,'expertise_json',x.expertise_json)
            FROM app.bots b
            LEFT JOIN app.bot_appearance a ON a.wid=b.wid AND a.bot_id=b.id
            LEFT JOIN app.bot_policies p ON p.wid=b.wid AND p.bot_id=b.id
            LEFT JOIN app.bot_public_profiles x ON x.wid=b.wid AND x.bot_id=b.id
            LEFT JOIN app.bot_lifecycle_operations r ON r.wid=b.wid AND r.replacement_id=b.id
            WHERE b.wid=app.current_wid() AND b.status='active' AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
            ORDER BY b.created_at,b.legacy_seq")
            .fetch_all(self.connection()).await.map_err(db_error)?;
        for row in &mut rows {
            if let Some(raw) = row["policy_json"].as_str()
                && !external.iter().any(|id| row["id"] == *id)
            {
                let mut policy: Value =
                    serde_json::from_str(raw).map_err(|_| CoreError::Internal)?;
                if !policy.is_object() {
                    return Err(CoreError::Internal);
                }
                let mut tools = skills::CATALOG.actions.clone();
                for action in &skills::CATALOG.universal_actions {
                    if !tools.contains(action) {
                        tools.push(action.clone())
                    }
                }
                policy["tools"] = Value::Array(tools);
                row["policy_json"] = Value::String(policy.to_string());
            }
        }
        Ok(rows)
    }
}
