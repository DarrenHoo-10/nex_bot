use super::*;
fn sticker(row: &Value) -> Value {
    let url = if row["has_image"] == true {
        Some(format!(
            "/api/feishu/stickers/image?id={}&v={}",
            value(&row["id"]),
            row["updated_at"]
        ))
    } else {
        None
    };
    json!({"id":row["id"],"name":row["name"],"tags":parse(value(&row["tags_json"])),"usageHint":row["usage_hint"],"sourceKind":row["source_kind"],"hasImage":url.is_some(),"imageUrl":url,"useCount":row["use_count"],"lastUsedAt":row["last_used_at"],"createdAt":row["created_at"],"updatedAt":row["updated_at"]})
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_group_app(&mut self, connector: &str) -> Result<Value> {
        self.feishu_app(connector).await
    }

    pub async fn feishu_stickers(&mut self, only: Option<&str>) -> Result<Vec<Value>> {
        let w = self.context().wid();
        let rows = list!(
            self,
            "SELECT to_jsonb(s)||jsonb_build_object('has_image',i.sticker_id IS NOT NULL) FROM app.feishu_stickers s LEFT JOIN app.feishu_images i ON i.wid=s.wid AND i.sticker_id=s.id WHERE s.wid=$1 AND ($2::text IS NULL OR s.id=$2) ORDER BY use_count DESC,created_at DESC,id",
            w,
            only
        );
        Ok(rows.iter().map(sticker).collect())
    }
    pub async fn feishu_destinations(&mut self) -> Result<Value> {
        let w = self.context().wid();
        Ok(Value::Array(list!(
            self,
            "SELECT to_jsonb(d)-ARRAY['wid','actor_open_id','binding','ingest_until','member_profiles','member_sync_at'] FROM app.feishu_destinations d WHERE wid=$1 AND d.binding IS NULL
          AND EXISTS(SELECT FROM app.personal_feishu_apps a WHERE (a.wid,a.app_id)=(d.wid,d.app_id))
          AND NOT EXISTS(SELECT FROM app.feishu_shared_apps sh WHERE (sh.wid,sh.app_id)=(d.wid,d.app_id)) AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=d.wid AND q.app_id=d.app_id) ORDER BY app_id,chat_id",
            w
        )))
    }
    pub async fn feishu_subscriptions(&mut self) -> Result<Value> {
        Ok(json!([]))
    }
    async fn feishu_default_row(&mut self) -> Result<Option<(String, i64, i64)>> {
        let w = self.context().wid();
        Ok(row!(
            self,
            "SELECT config_json,version,updated_at FROM app.feishu_jev_settings WHERE wid=$1 AND id=1",
            w
        ))
    }
    pub async fn feishu_defaults(&mut self, configured: bool) -> Result<Value> {
        let (raw, version, ts) = self
            .feishu_default_row()
            .await?
            .unwrap_or_else(|| ("{}".into(), 1, 0));
        let patch = jev::merge(json!({}), &parse(&raw));
        Ok(
            json!({"config":jev::merge(jev::defaults(),&patch),"overrides":patch,"version":version,"updatedAt":(ts>0).then_some(ts),"apiKeyConfigured":configured}),
        )
    }
    pub async fn feishu_decisions(&mut self, q: &Query) -> Result<Value> {
        let w = self.context().wid();
        let app = self.feishu_group_app(&q.id).await?;
        let limit = q
            .limit
            .as_ref()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n != 0)
            .unwrap_or(50)
            .clamp(1, 200);
        let rows = list!(
            self,
            "SELECT jsonb_build_object('id',id,'chatId',chat_id,'messageId',message_id,'senderName',sender_name,'preview',preview,'outcome',outcome,'interaction',interaction_json::jsonb,'reason',reason,'named',named,'followup',followup,'banter',banter,'error',error,'createdAt',created_at) FROM app.feishu_jev_decisions WHERE wid=$1 AND app_id=$2 AND ($3='' OR chat_id=$3) ORDER BY created_at DESC,legacy_seq DESC LIMIT $4",
            w,
            value(&app["app_id"]),
            q.chat.trim(),
            limit
        );
        Ok(json!({"decisions":rows}))
    }
    pub async fn feishu_avatar_url(&mut self, q: &Query) -> Result<Option<String>> {
        let w = self.context().wid();
        let a = self.feishu_group_app(&q.id).await?;
        let url: Option<String> = opt!(
            self,
            "SELECT avatar_url FROM app.feishu_group_settings WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND in_group=1 AND avatar_url IS NOT NULL",
            w,
            value(&a["app_id"]),
            &q.chat
        );
        Ok(url.filter(|url| q.v.as_deref() == Some(&hash(url)[..16])))
    }
    pub async fn feishu_groups(
        &mut self,
        id: &str,
        chat: Option<&str>,
        configured: bool,
    ) -> Result<Vec<Value>> {
        let w = self.context().wid();
        let a = self.feishu_group_app(id).await?;
        let config = self.feishu_defaults(configured).await?;
        let rows = list!(
            self,
            "SELECT to_jsonb(s)||jsonb_build_object('claimed',d.chat_id IS NOT NULL) FROM app.feishu_group_settings s LEFT JOIN app.feishu_destinations d ON d.wid=s.wid AND d.app_id=s.app_id AND d.chat_id=s.chat_id AND d.chat_type='group' AND d.enabled=1 WHERE s.wid=$1 AND s.app_id=$2 AND s.in_group=1 AND ($3::text IS NULL OR s.chat_id=$3) ORDER BY s.name NULLS LAST,s.chat_id",
            w,
            value(&a["app_id"]),
            chat
        );
        Ok(rows.iter().map(|r|{
 let overrides=jev::merge(json!({}),&parse(value(&r["jev_config_json"])));
 let avatar=r["avatar_url"].as_str().filter(|u|official(u,true)).map(|u|format!("/api/feishu/group-avatar?id={id}&chat={}&v={}",value(&r["chat_id"]),&hash(u)[..16]));
 json!({"chatId":r["chat_id"],"name":r["name"],"kind":r["kind"],"members":r["members"],"avatarUrl":avatar,"claimed":r["claimed"],"trigger":r["trigger"],"replyInThread":r["reply_in_thread"]==1,"context":r["context"],"jevConfig":jev::merge(config["config"].clone(),&overrides),"jevOverrides":overrides,"jevKeyConfigured":configured,"version":r["version"]})
 }).collect())
    }
}
/// Validate and hash image bodies before opening the HTTP write transaction.
pub struct PreparedSticker {
    name: String,
    tags: String,
    hint: String,
    file: Option<String>,
    image_key: Option<String>,
    app: Option<String>,
    digest: String,
    pub(super) image: Option<(Vec<u8>, String)>,
}

impl PreparedSticker {
    pub fn parse(v: &Value) -> Result<Self> {
        let name = text(&v["name"], 80)?.to_owned();
        let raw = value(&v["data"]).trim();
        let file = v["stickerFileKey"].as_str().filter(|s| !s.is_empty());
        let image = (!raw.is_empty()).then(|| sticker_bytes(raw)).transpose()?;
        let digest = match (&image, file) {
            (Some((bytes, _)), _) => image_digest(bytes),
            (None, Some(k)) => hash(&format!("feishu_sticker:{k}")),
            _ => return Err(error("请提供表情包图片或飞书表情标识")),
        };
        Ok(Self {
            name,
            tags: json!(words(&v["tags"], 24, 32)).to_string(),
            hint: clip(value(&v["usageHint"]).trim(), 200).into(),
            file: file.map(str::to_owned),
            image_key: v["imageKey"].as_str().map(str::to_owned),
            app: v["appId"].as_str().map(str::to_owned),
            digest,
            image,
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }
}

impl PgWrite {
    pub async fn feishu_sticker(&mut self, action: &str, v: &Value) -> Result<Value> {
        let w = self.context().wid();
        if action == "update" || action == "delete" {
            let key = text(&v["id"], 100)?;
            if action == "delete" {
                if exec!(
                    self,
                    "DELETE FROM app.feishu_stickers WHERE wid=$1 AND id=$2",
                    w,
                    key
                ) == 0
                {
                    return Err(error("表情包不存在"));
                }
                self.notify_on_commit(IMAGES);
                return Ok(json!({"ok":true}));
            }
            let hint = clip(value(&v["usageHint"]).trim(), 200);
            let tags = json!(words(&v["tags"], 24, 32)).to_string();
            let name = v.get("name").map(|s| text(s, 80)).transpose()?;
            exec!(
                self,
                "UPDATE app.feishu_stickers SET name=COALESCE($3,name),tags_json=COALESCE($4,tags_json),usage_hint=COALESCE($5,usage_hint),updated_at=$6 WHERE wid=$1 AND id=$2",
                w,
                key,
                name,
                v.get("tags").map(|_| tags),
                v.get("usageHint").map(|_| hint),
                now()
            );
            let row = self
                .feishu_stickers(Some(key))
                .await?
                .pop()
                .ok_or(error("表情包不存在"))?;
            return Ok(json!({"sticker":row}));
        }
        self.create_feishu_sticker(PreparedSticker::parse(v)?).await
    }

    pub async fn create_feishu_sticker(&mut self, input: PreparedSticker) -> Result<Value> {
        let w = self.context().wid();
        let PreparedSticker {
            name,
            tags,
            hint,
            file,
            image_key,
            app,
            digest,
            image,
        } = input;
        let kind = if file.is_some() {
            "feishu_sticker"
        } else {
            "local_image"
        };
        // A concurrent INSERT can win after the statement snapshot. Fetch
        // its id in a new statement, also covering legacy duplicate hashes.
        let mut key = id();
        let created = exec!(
            self,
            "INSERT INTO app.feishu_stickers(wid,id,name,tags_json,usage_hint,source_kind,mime,content_hash,created_at,updated_at)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)
             ON CONFLICT(wid,content_hash) WHERE managed_digest DO NOTHING",
            w,
            &key,
            name,
            tags,
            hint,
            kind,
            image.as_ref().map_or("image/png", |i| i.1.as_str()),
            &digest,
            now()
        ) == 1;
        if !created {
            key = opt!(
                self,
                "SELECT id FROM app.feishu_stickers WHERE wid=$1 AND content_hash=$2 ORDER BY id LIMIT 1",
                w,
                &digest
            ).ok_or(CoreError::Conflict)?;
        } else if let Some((bytes, _)) = image {
            exec!(
                self,
                "INSERT INTO app.feishu_images(wid,sticker_id,bytes) VALUES($1,$2,$3)",
                w,
                &key,
                bytes
            );
            self.notify_on_commit(IMAGES);
        }
        if let (Some(f), Some(app)) = (file, app.as_deref().filter(|s| !s.is_empty())) {
            exec!(
                self,
                "INSERT INTO app.feishu_sticker_keys(wid,sticker_id,app_id,sticker_file_key,updated_at) VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,sticker_id,app_id) DO UPDATE SET sticker_file_key=excluded.sticker_file_key,updated_at=excluded.updated_at",
                w,
                &key,
                app,
                f,
                now()
            );
        }
        if let (Some(k), Some(app)) = (image_key, app) {
            exec!(
                self,
                "INSERT INTO app.feishu_sticker_keys(wid,sticker_id,app_id,image_key,updated_at) VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,sticker_id,app_id) DO UPDATE SET image_key=excluded.image_key,updated_at=excluded.updated_at",
                w,
                &key,
                app,
                k,
                now()
            );
        }
        let row = self
            .feishu_stickers(Some(&key))
            .await?
            .pop()
            .ok_or(CoreError::Conflict)?;
        Ok(json!({"created":created,"sticker":row}))
    }
    pub async fn feishu_subscribe(&mut self, _: &Value) -> Result<Value> {
        Err(CoreError::Forbidden)
    }
    pub async fn save_feishu_defaults(&mut self, v: &Value, configured: bool) -> Result<Value> {
        let w = self.context().wid();
        let prev = self.feishu_default_row().await?;
        // GET exposes version 1 even before the first save. Consume it on
        // insert too, so two clients holding that initial snapshot cannot win.
        let version = prev.as_ref().map_or(1, |row| row.1);
        let stale = || error("Jev 默认配置已变化，请刷新后重试");
        if v.get("version").is_some() && number(&v["version"]) != Some(version) {
            return Err(stale());
        }
        let patch = if v["reset"] == true {
            json!({})
        } else {
            let base = prev
                .as_ref()
                .map_or_else(|| json!({}), |row| jev::merge(json!({}), &parse(&row.0)));
            jev::merge(base, v.get("config").unwrap_or(v))
        };
        let written = if prev.is_some() {
            exec!(
                self,
                "UPDATE app.feishu_jev_settings SET config_json=$2,version=version+1,updated_at=$3
                 WHERE wid=$1 AND id=1 AND version=$4",
                w,
                patch.to_string(),
                now(),
                version
            )
        } else {
            exec!(
                self,
                "INSERT INTO app.feishu_jev_settings(wid,id,config_json,version,updated_at)
                 VALUES($1,1,$2,2,$3) ON CONFLICT(wid,id) DO NOTHING",
                w,
                patch.to_string(),
                now()
            )
        };
        if written != 1 {
            return Err(stale());
        }
        self.feishu_defaults(configured).await
    }
    pub async fn save_feishu_group(&mut self, v: &Value, configured: bool) -> Result<Value> {
        let w = self.context().wid();
        let id = text(&v["id"], 100)?;
        let a = self.feishu_group_app(id).await?;
        let app = value(&a["app_id"]);
        let chat = text(&v["chatId"], 100)?;
        let trigger = value(&v["trigger"]);
        if !matches!(trigger, "always" | "topic" | "ambient" | "never" | "jev") {
            return Err(error("触发方式无效"));
        }
        if v.get("replyInThread").is_some_and(|b| !b.is_boolean()) {
            return Err(error("回复方式无效"));
        }
        let context = v["context"]
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 2000)
            .ok_or(error("系统上下文最多 2000 字"))?
            .trim();
        let (current,version):(String,i64)=row!(self,"SELECT jev_config_json,version FROM app.feishu_group_settings WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND in_group=1 FOR UPDATE",w,app,chat).ok_or(error("群不存在，请刷新"))?;
        if Some(version) != number(&v["version"]) {
            return Err(error("设置已变化，请刷新后重试"));
        }
        let patch = if v.get("jevConfig") == Some(&Value::Null) {
            json!({})
        } else {
            jev::merge(jev::merge(json!({}), &parse(&current)), &v["jevConfig"])
        };
        if a["shared"] == true {
            let valid: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1 AND binding IS NOT NULL AND chat_type='group')",
                w,
                app,
                chat
            );
            if !valid {
                return Err(CoreError::Forbidden);
            }
        } else {
            let owner = a["owner_open_id"].as_str().ok_or(error("请先绑定主人"))?;
            exec!(
                self,
                "INSERT INTO app.feishu_destinations AS d(wid,app_id,chat_id,chat_type,actor_open_id) VALUES($1,$2,$3,'group',$4) ON CONFLICT(wid,app_id,chat_id) DO UPDATE SET enabled=1,actor_open_id=excluded.actor_open_id,version=d.version+1 WHERE d.enabled=0 AND d.binding IS NULL",
                w,
                app,
                chat,
                owner
            );
        }
        exec!(
            self,
            "UPDATE app.feishu_group_settings SET trigger=$4,reply_in_thread=COALESCE($5,reply_in_thread),context=$6,jev_config_json=$7,version=version+1,updated_at=$8 WHERE wid=$1 AND app_id=$2 AND chat_id=$3",
            w,
            app,
            chat,
            trigger,
            v["replyInThread"].as_bool().map(i64::from),
            context,
            patch.to_string(),
            now()
        );
        self.feishu_groups(id, Some(chat), configured)
            .await?
            .pop()
            .ok_or(CoreError::Internal)
    }
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_next_group_refresh(&mut self) -> Result<Option<(String, i64)>> {
        let w = self.context().wid();
        Ok(row!(
            self,
            "SELECT app_id,groups_next_at FROM app.personal_feishu_apps WHERE wid=$1 AND connection='connected' AND groups_failures<5 AND bot_id IN (SELECT id FROM app.bots WHERE wid=$1 AND status='active') ORDER BY groups_next_at,app_id LIMIT 1",
            w
        ))
    }
    pub async fn feishu_group_cache(&mut self, app: &str) -> Result<i64> {
        let w = self.context().wid();
        let latest: Option<i64> = opt!(
            self,
            "SELECT refreshed_at FROM app.feishu_group_settings WHERE wid=$1 AND app_id=$2 AND in_group=1 AND refreshed_at IS NOT NULL ORDER BY refreshed_at DESC LIMIT 1",
            w,
            app
        );
        Ok(latest.unwrap_or_default() + 300000)
    }
}
impl PgWrite {
    pub async fn feishu_group_refresh_result(&mut self, app: &str, success: bool) -> Result<()> {
        let w = self.context().wid();
        self.lock_application_bot(Some(app), None).await?;
        exec!(self,"UPDATE app.personal_feishu_apps SET groups_next_at=$3+CASE WHEN $4 THEN 300000 ELSE (30000::bigint << least(groups_failures,4)) END,
           groups_failures=CASE WHEN $4 THEN 0 ELSE groups_failures+1 END WHERE wid=$1 AND app_id=$2 AND connection='connected'",w,app,now(),success);
        Ok(())
    }
    pub async fn feishu_group_page(
        &mut self,
        app: &str,
        page: &[Value],
        complete: Option<&[String]>,
    ) -> Result<()> {
        let w = self.context().wid();
        if !val!(
            self,
            "SELECT EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled')",
            w,
            app
        ) {
            return Err(CoreError::Forbidden);
        }
        for chat in page {
            let Some(cid) = chat["chat_id"].as_str() else {
                continue;
            };
            let kind = if chat["chat_mode"] == "topic" || chat["group_message_type"] == "thread" {
                "topic"
            } else {
                "group"
            };
            let name = chat["name"].as_str().map(|s| clip(s, 200));
            let avatar = chat["avatar"].as_str().filter(|s| official(s, true));
            exec!(self,"INSERT INTO app.feishu_group_settings AS s(wid,app_id,chat_id,name,kind,members,avatar_url,in_group,refreshed_at,updated_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,1,$8,$8) ON CONFLICT(wid,app_id,chat_id) DO UPDATE SET name=COALESCE(excluded.name,s.name),kind=excluded.kind,members=COALESCE(excluded.members,s.members),avatar_url=COALESCE(excluded.avatar_url,s.avatar_url),in_group=1,refreshed_at=excluded.refreshed_at",w,app,cid,name,kind,number(&chat["user_count"]),avatar,now());
        }
        if let Some(seen) = complete {
            exec!(
                self,
                "UPDATE app.feishu_group_settings SET in_group=0 WHERE wid=$1 AND app_id=$2 AND in_group=1 AND NOT(chat_id=ANY($3))",
                w,
                app,
                seen
            );
        }
        Ok(())
    }
}
