use super::*;
use std::collections::BTreeSet;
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
        let w = self.context().wid();
        let shared: Option<Value> = opt!(
            self,
            "SELECT (to_jsonb(a)-'wid')||jsonb_build_object('shared',true) FROM app.feishu_shared_apps a WHERE wid=$1 AND connector_id=$2",
            w,
            connector
        );
        if let Some(a) = shared {
            return Ok(a);
        }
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
    pub async fn feishu_image(&mut self, key: &str) -> Result<(Vec<u8>, String)> {
        let w = self.context().wid();
        row!(self,"SELECT i.bytes,s.mime FROM app.feishu_images i JOIN app.feishu_stickers s ON s.wid=i.wid AND s.id=i.sticker_id WHERE i.wid=$1 AND i.sticker_id=$2",w,key).ok_or(CoreError::Legacy{status:404,message:"表情包图片不存在".into(),code:None})
    }
    pub async fn feishu_destinations(&mut self) -> Result<Value> {
        let w = self.context().wid();
        Ok(Value::Array(list!(
            self,
            "SELECT to_jsonb(d)-ARRAY['wid','actor_open_id','binding','ingest_until','member_profiles','member_sync_at'] FROM app.feishu_destinations d WHERE wid=$1 AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=d.wid AND q.app_id=d.app_id) ORDER BY app_id,chat_id",
            w
        )))
    }
    pub async fn feishu_subscriptions(&mut self) -> Result<Value> {
        let w = self.context().wid();
        Ok(Value::Array(list!(
            self,
            "SELECT (to_jsonb(s)-'wid')||jsonb_build_object('kinds',kinds_json::jsonb,'scenarios',scenarios_json::jsonb) FROM app.feishu_subscriptions s WHERE wid=$1 AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=s.wid AND q.app_id=s.app_id) ORDER BY updated_at DESC,id",
            w
        )))
    }
    pub async fn feishu_defaults(&mut self, configured: bool) -> Result<Value> {
        let w = self.context().wid();
        let existing: Option<(String, i64, i64)> = row!(
            self,
            "SELECT config_json,version,updated_at FROM app.feishu_jev_settings WHERE wid=$1 AND id=1",
            w
        );
        let (raw, version, ts) = existing.unwrap_or_else(|| ("{}".into(), 1, 0));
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
impl PgWrite {
    async fn lock_feishu_settings(&mut self) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "INSERT INTO app.feishu_limits(wid) VALUES($1) ON CONFLICT DO NOTHING",
            w
        );
        let _: Uuid = val!(
            self,
            "SELECT wid FROM app.feishu_limits WHERE wid=$1 FOR UPDATE",
            w
        );
        Ok(())
    }
    pub async fn feishu_sticker(&mut self, action: &str, v: &Value) -> Result<Value> {
        let w = self.context().wid();
        self.lock_feishu_settings().await?;
        let hint = clip(value(&v["usageHint"]).trim(), 200);
        let tags = json!(words(&v["tags"], 24, 32)).to_string();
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
                return Ok(json!({"ok":true}));
            }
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
        let name = text(&v["name"], 80)?;
        let raw = value(&v["data"]).trim();
        let file = v["stickerFileKey"].as_str().filter(|s| !s.is_empty());
        let image = (!raw.is_empty()).then(|| sticker_bytes(raw)).transpose()?;
        let (kind, digest) = match (&image, file) {
            (Some((bytes, _)), _) => (
                if file.is_some() {
                    "feishu_sticker"
                } else {
                    "local_image"
                },
                image_digest(bytes),
            ),
            (None, Some(k)) => ("feishu_sticker", hash(&format!("feishu_sticker:{k}"))),
            _ => return Err(error("请提供表情包图片或飞书表情标识")),
        };
        let old: Option<String> = opt!(
            self,
            "SELECT id FROM app.feishu_stickers WHERE wid=$1 AND content_hash=$2 ORDER BY id LIMIT 1",
            w,
            &digest
        );
        let created = old.is_none();
        let key = old.unwrap_or_else(id);
        if created {
            let count: i64 = val!(
                self,
                "SELECT COUNT(*) FROM app.feishu_stickers WHERE wid=$1",
                w
            );
            if count >= 200 {
                return Err(error("表情包数量已达上限（最多 200 个）"));
            }
            let size: i64 = val!(
                self,
                "SELECT COALESCE(SUM(octet_length(bytes)),0)::bigint FROM app.feishu_images WHERE wid=$1",
                w
            );
            if size + image.as_ref().map_or(0, |i| i.0.len() as i64) > 100 * 1024 * 1024 {
                return Err(error("表情包总容量已达上限（最多 100 MB）"));
            }
            exec!(
                self,
                "INSERT INTO app.feishu_stickers(wid,id,name,tags_json,usage_hint,source_kind,mime,content_hash,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)",
                w,
                &key,
                name,
                tags,
                hint,
                kind,
                image.as_ref().map_or("image/png", |i| i.1.as_str()),
                digest,
                now()
            );
            if let Some((bytes, _)) = image {
                exec!(
                    self,
                    "INSERT INTO app.feishu_images VALUES($1,$2,$3)",
                    w,
                    &key,
                    bytes
                );
            }
        }
        if let (Some(f), Some(app)) = (file, v["appId"].as_str().filter(|s| !s.is_empty())) {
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
        if let (Some(k), Some(app)) = (v["imageKey"].as_str(), v["appId"].as_str()) {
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
            .ok_or(CoreError::Internal)?;
        Ok(json!({"created":created,"sticker":row}))
    }
    pub async fn feishu_subscribe(&mut self, v: &Value) -> Result<Value> {
        let w = self.context().wid();
        let app = text(&v["appId"], 100)?;
        let chat = text(&v["chatId"], 200)?;
        let instance = text(&v["instanceId"], 200)?;
        let audience = if v["audience"] == "public" {
            "public"
        } else {
            "private"
        };
        let kind:String=opt!(self,"SELECT chat_type FROM app.feishu_destinations d LEFT JOIN app.personal_feishu_apps a USING(wid,app_id) WHERE d.wid=$1 AND d.app_id=$2 AND d.chat_id=$3 AND d.enabled=1 AND ((a.connection<>'disabled' AND d.actor_open_id=a.owner_open_id AND d.binding IS NULL) OR d.binding->>'actorOpenId'=d.actor_open_id) FOR UPDATE OF d",w,app,chat).ok_or(error("目的地尚未由本人绑定"))?;
        if kind == "group" && audience != "public" {
            return Err(error("群目的地只允许已核实的公开视图"));
        }
        let sorted = |key: &str| {
            v[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| text(s, 100))
                .collect::<Result<BTreeSet<_>>>()
        };
        let kinds = sorted("kinds")?;
        let scenarios = if v["scenarios"].is_array() {
            sorted("scenarios")?
        } else {
            BTreeSet::from(["proactive"])
        };
        if kinds.is_empty() && v["enabled"] != false {
            return Err(error("请选择投递内容类型"));
        }
        let key = hash(&format!("{app}:{chat}:{instance}"));
        opt!(self,"INSERT INTO app.feishu_subscriptions AS s(wid,id,app_id,chat_id,instance_id,kinds_json,scenarios_json,audience,enabled,version,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,1,$10)
 ON CONFLICT(wid,id) DO UPDATE SET kinds_json=excluded.kinds_json,scenarios_json=excluded.scenarios_json,audience=excluded.audience,enabled=excluded.enabled,version=s.version+1,updated_at=excluded.updated_at WHERE s.version=$11 RETURNING to_jsonb(s)-'wid'",w,key,app,chat,instance,json!(kinds).to_string(),json!(scenarios).to_string(),audience,i64::from(v["enabled"]!=false),now(),number(&v["version"])).ok_or(error("订阅已变化，请回读后重试"))
    }
    pub async fn save_feishu_defaults(&mut self, v: &Value, configured: bool) -> Result<Value> {
        let w = self.context().wid();
        self.lock_feishu_settings().await?;
        let prev = self.feishu_defaults(configured).await?;
        if !prev["updatedAt"].is_null()
            && v.get("version").is_some()
            && number(&v["version"]) != number(&prev["version"])
        {
            return Err(error("Jev 默认配置已变化，请刷新后重试"));
        }
        let patch = if v["reset"] == true {
            json!({})
        } else {
            jev::merge(prev["overrides"].clone(), v.get("config").unwrap_or(v))
        };
        exec!(
            self,
            "INSERT INTO app.feishu_jev_settings AS j VALUES($1,1,$2,1,$3) ON CONFLICT(wid,id) DO UPDATE SET config_json=excluded.config_json,version=j.version+1,updated_at=excluded.updated_at",
            w,
            patch.to_string(),
            now()
        );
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
