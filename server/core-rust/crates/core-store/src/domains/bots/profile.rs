use super::*;

pub struct PreparedAvatar {
    mime: &'static str,
    size: i64,
    ciphertext: String,
}
impl PreparedAvatar {
    pub fn new(key: &WorkspaceCipher, data: &Value) -> Result<Self> {
        let raw = data["data"].as_str().unwrap_or_default().trim();
        let (mime, bytes) = avatar(raw)?;
        let size = bytes.len() as i64;
        drop(bytes);
        Ok(Self {
            mime,
            size,
            ciphertext: key.encrypt(raw)?,
        })
    }
}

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
        // Match legacy store.ts createBot: every bot owns an inbox anchor in the
        // same transaction, strictly after lock_workflow and app.bots.
        sqlx::query(
            "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
          VALUES(app.current_wid(),$1,'local-owner','personal') ON CONFLICT(wid,bot_id) DO NOTHING",
        )
        .bind(&id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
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
        self.lock_workflow().await?;
        let id = text(&data["id"], 100)?;
        if action.local_only() {
            local(access.platform.is_some())?
        }
        let mut response = json!({"ok":true});
        let (event, detail) = match action {
            Action::Profile => {
                let name = text(&data["name"], 80)?;
                let instructions = instructions(&data["instructions"])?;
                let tags = expertise(data)?;
                let bot = self.lock_bot(id).await?;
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
                self.lock_bot(id).await?;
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
                self.lock_workflow().await?;
                self.lock_bot(id).await?;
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
                let bot = self.lock_bot(id).await?;
                if bot.status != "active" {
                    return Err(fail("助手已归档"));
                }
                let (old,ver)=sqlx::query_as::<_,(String,i64)>("SELECT appearance_json,version FROM app.bot_appearance WHERE wid=app.current_wid() AND bot_id=$1")
                    .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or_default();
                if editor_version(data) != Some(ver) {
                    return Err(fail("头像已在其他设备更新，请关闭后重新打开"));
                }
                let prev = serde_json::from_str(&old).ok();
                let prior = prev.as_ref().and_then(custom);
                self.lock_avatar_change(prior, custom(&next)).await?;
                let encoded = next.to_string();
                self.write_appearance(id, &encoded).await?;
                if let Some(a) = prior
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
                self.lock_workflow().await?;
                let bot = self.lock_bot(id).await?;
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
                // Validate selection and key without resolving runtime budgets
                // or decoding the catalog while the workflow lock is held.
                let book = self.selection_book(Some(id)).await?;
                book.resolve(&selected, core_domain::domains::models::Use::Bot)?
                    .connection
                    .key(key)?;
                response["selection"] = book.require(&connection)?.selected();
                let mut detail = saved;
                detail["connectionId"] = json!(connection);
                ("agent.model.update", detail)
            }
            _ => return Err(CoreError::Invalid),
        };
        self.bot_change(links, id, event, detail).await?;
        Ok(response)
    }
    /// All writers lock the old and new portraits in the same order as pruning.
    /// An already missing old avatar can still be replaced.
    pub async fn lock_avatar_change(&mut self, old: Option<&str>, new: Option<&str>) -> Result<()> {
        let ids: Vec<_> = old.into_iter().chain(new).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let found=sqlx::query_scalar::<_,String>("SELECT id FROM app.bot_custom_avatars
            WHERE wid=app.current_wid() AND id=ANY($1) AND workspace_id='personal' AND owner_user_id='local-owner'
            ORDER BY id FOR UPDATE")
            .bind(&ids).fetch_all(self.connection()).await.map_err(db_error)?;
        if new.is_some_and(|id| !found.iter().any(|s| s == id)) {
            return Err(fail("自定义头像不存在或已过期，请重新上传"));
        }
        Ok(())
    }
    pub async fn check_avatar(&mut self, id: &str) -> Result<()> {
        self.lock_avatar_change(None, Some(id)).await
    }
    /// D02 checks the version it validated on a read snapshot after locking
    /// both IDs, so a concurrently pruned or replaced image cannot be bound.
    pub async fn verify_avatar_version(&mut self, id: &str, revision: &str) -> Result<()> {
        let current=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bot_custom_avatars
            WHERE wid=app.current_wid() AND id=$1 AND xmin::text=$2 AND workspace_id='personal' AND owner_user_id='local-owner')")
            .bind(id).bind(revision).fetch_one(self.connection()).await.map_err(db_error)?;
        if !current {
            return Err(fail("自定义头像不存在或已过期，请重新上传"));
        }
        Ok(())
    }
    /// For callers that require the row to remain locked across a read.
    pub async fn locked_avatar_bytes(
        &mut self,
        key: &WorkspaceCipher,
        id: &str,
    ) -> Result<(&'static str, Vec<u8>)> {
        self.check_avatar(id).await?;
        self.avatar_bytes(key, id).await
    }
    async fn write_appearance(&mut self, id: &str, v: &str) -> Result<()> {
        sqlx::query("INSERT INTO app.bot_appearance(wid,bot_id,appearance_json,version) VALUES(app.current_wid(),$1,$2,1)
        ON CONFLICT(wid,bot_id) DO UPDATE SET appearance_json=excluded.appearance_json,version=bot_appearance.version+1")
            .bind(id).bind(v).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn upload_avatar(&mut self, links: &Ports, image: PreparedAvatar) -> Result<Value> {
        self.lock_workflow().await?;
        let PreparedAvatar {
            mime,
            size,
            ciphertext,
        } = image;
        self.prune_avatars().await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO app.bot_custom_avatars(wid,id,workspace_id,owner_user_id,mime,size,ciphertext,created_at)
        VALUES(app.current_wid(),$1,'personal','local-owner',$2,$3,$4,$5)")
            .bind(&id).bind(mime).bind(size).bind(ciphertext).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        links
            .update(
                self,
                &id,
                Update::Audit {
                    action: "agent.avatar.upload",
                    detail: json!({"mime":mime,"size":size}),
                },
            )
            .await?;
        Ok(json!({"id":id,"mime":mime,"size":size,"url":format!("/api/bots/avatars/{id}")}))
    }
    pub async fn drop_avatar(&mut self, id: &str, operation: Option<&str>) -> Result<()> {
        self.lock_avatar_change(Some(id), None).await?;
        self.remove_unreferenced(&[id.to_owned()], operation).await
    }
    async fn prune_avatars(&mut self) -> Result<()> {
        let ids = sqlx::query_scalar::<_, String>(&format!(
            "{AVATAR_REFS}, candidates AS (
            SELECT id,created_at,row_number() OVER (ORDER BY created_at DESC,id) AS n
            FROM app.bot_custom_avatars a WHERE wid=app.current_wid() AND workspace_id='personal'
            AND owner_user_id='local-owner' AND NOT EXISTS(SELECT FROM refs WHERE refs.id=a.id)
            ORDER BY created_at DESC,id LIMIT 42
        ) SELECT a.id FROM app.bot_custom_avatars a JOIN candidates c USING(id)
            WHERE a.wid=app.current_wid() AND (c.created_at<$1 OR c.n>10)
            ORDER BY a.id LIMIT 32 FOR UPDATE OF a SKIP LOCKED"
        ))
        .bind(now() - 86_400_000)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        self.remove_unreferenced(&ids, None).await
    }
    // Read references once more in a fresh snapshot *after* the row locks.
    async fn remove_unreferenced(&mut self, ids: &[String], operation: Option<&str>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let free = sqlx::query_scalar::<_, String>(&format!(
            "{AVATAR_REFS}
            SELECT id FROM app.bot_custom_avatars a WHERE wid=app.current_wid() AND id=ANY($1)
            AND workspace_id='personal' AND owner_user_id='local-owner'
            AND NOT EXISTS(SELECT FROM refs WHERE refs.id=a.id)"
        ))
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if free.is_empty() {
            return Ok(());
        }
        let mut objects = sqlx::query_as::<_, (String, String)>(
            "DELETE FROM app.bot_avatar_objects
            WHERE wid=app.current_wid() AND avatar_id=ANY($1) RETURNING object_key,avatar_id",
        )
        .bind(&free)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        objects.sort_unstable();
        for (key, id) in objects {
            self.queue_object(operation, &id, &key).await?;
        }
        sqlx::query(
            "DELETE FROM app.bot_custom_avatars WHERE wid=app.current_wid() AND id=ANY($1)",
        )
        .bind(&free)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}
// Include archived bots. Legacy preferences can contain invalid JSON.
const AVATAR_REFS:&str="WITH portraits AS MATERIALIZED (
    SELECT CASE WHEN appearance_json IS JSON AND pg_input_is_valid(appearance_json,'jsonb') THEN appearance_json::jsonb END AS v
    FROM app.bot_appearance WHERE wid=app.current_wid()
    UNION ALL
    SELECT CASE WHEN value_json IS JSON AND pg_input_is_valid(value_json,'jsonb') THEN value_json::jsonb->'appearance' END
    FROM app.user_preferences WHERE wid=app.current_wid() AND key='user.avatar'
), refs AS MATERIALIZED (SELECT v->>'id' AS id FROM portraits WHERE v->>'kind'='custom')";
impl<M: Send> PgTx<M> {
    pub async fn avatar_snapshot(&mut self, id: &str) -> Result<Option<(String, String)>> {
        if !valid_id(id) {
            return Ok(None);
        }
        sqlx::query_as("SELECT ciphertext,xmin::text FROM app.bot_custom_avatars
            WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner'")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn avatar_bytes(
        &mut self,
        key: &WorkspaceCipher,
        id: &str,
    ) -> Result<(&'static str, Vec<u8>)> {
        let (encoded, _) = self
            .avatar_snapshot(id)
            .await?
            .ok_or_else(|| error(404, "头像不存在"))?;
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
            AND NOT EXISTS(SELECT FROM app.agent_roles role WHERE (role.wid,role.bot_id)=(b.wid,b.id) AND role.role='finance_assistant')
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
                tools.retain(|name| name != "agent.feishuDelivery");
                policy["tools"] = Value::Array(tools);
                row["policy_json"] = Value::String(policy.to_string());
            }
        }
        Ok(rows)
    }
}
