use super::*;
#[cfg(all(test, feature = "test-support"))]
mod core_tests;
// Sent as a JSON number. Also recognize the old out-of-range pause on read.
const PAUSED: i64 = 9_007_199_254_740_991;
use core_domain::{domains::models::Book, legacy_crypto::WorkspaceCipher};

/// A toggle from an older client may echo the model but omit its provider.
/// Never silently rebind that selection to the server's new default.
fn selection(
    book: &Book,
    owner: &str,
    old: &Value,
    data: &Value,
    backup: bool,
) -> Result<(String, Option<String>)> {
    let (name, key, label) = if backup {
        ("fallbackModel", "fallbackConnectionId", "备用模型")
    } else {
        ("model", "modelConnectionId", "记忆模型")
    };
    let model = data
        .get(name)
        .unwrap_or(&old[name])
        .as_str()
        .map(str::trim)
        .filter(|m| m.encode_utf16().count() <= 200)
        .ok_or_else(|| error(format!("{label} ID 无效")))?;
    if model.is_empty() {
        return Ok((String::new(), None));
    }
    if data.get(key).is_none() && old[name] == model {
        return Ok((model.to_owned(), old[key].as_str().map(str::to_owned)));
    }
    let connection = match data.get(key) {
        None => book.default_connection(),
        Some(value) => value.as_str().and_then(|id| book.find(id)),
    }
    .filter(|c| {
        c.owner_user_id == owner
            && c.available()
            && c.credential_ref.as_deref().is_some_and(|s| !s.is_empty())
            && c.visible(model)
    })
    .ok_or_else(|| error(format!("{label}或供应商不可用，请重新选择")))?;
    Ok((model.to_owned(), Some(connection.id.clone())))
}
impl<M: Send> PgTx<M> {
    pub async fn memory_config(
        &mut self,
        owner: &str,
        kind: &str,
        key: Option<&WorkspaceCipher>,
    ) -> Result<Option<(Value, Option<String>)>> {
        self.check_owner(owner)?;
        let row:Option<(Value,Option<String>)>=sqlx::query_as("SELECT jsonb_build_object('version',r.version,'baseUrl',r.base_url,'model',r.model,'enabled',r.enabled=1,'format',r.format,'dimensions',r.dimensions,'hasKey',s.id IS NOT NULL),s.ciphertext
     FROM app.memory_retrieval_settings r LEFT JOIN app.secrets s ON s.id='retrieval-'||r.kind||'-key' WHERE r.kind=$1").bind(kind).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((v, encrypted)) = row else {
            return Ok(None);
        };
        let plain = match (key, encrypted) {
            (Some(k), Some(e)) => Some(k.decrypt(&e)?.to_string()),
            _ => None,
        };
        Ok(Some((v, plain)))
    }
    pub async fn memory_settings(&mut self, owner: &str) -> Result<Value> {
        self.check_owner(owner)?;
        let config: Option<Value> = opt!(
            self,
            "SELECT jsonb_build_object('enabled',enabled,'memoryModelSource',memory_model_source,'allowPlatformMuse',allow_platform_muse,'model',model,'modelConnectionId',model_connection_id,'fallbackModel',fallback_model,'fallbackConnectionId',fallback_connection_id,'organizerBotId',organizer_bot_id,'version',version) FROM app.workspace_memory_settings WHERE id=1"
        );
        Ok(config.unwrap_or_else(||json!({"enabled":0,"memoryModelSource":"custom","allowPlatformMuse":false,"model":"","version":0,"fallbackModel":"","organizerBotId":null,"modelConnectionId":null,"fallbackConnectionId":null})))
    }
    pub async fn memory_enabled(&mut self, owner: &str, bot: &str) -> Result<bool> {
        self.memory_bot(owner, bot).await?;
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.workspace_memory_settings w JOIN app.assistant_memory_settings a ON a.bot_id=$1 WHERE w.enabled=1 AND a.enabled=1)",
            bot
        ))
    }
    pub async fn memory_monitor(&mut self, owner: &str, bot: &str) -> Result<Value> {
        self.memory_bot(owner, bot).await?;
        let mut v:Value=val!(self,"SELECT jsonb_build_object('settings',(SELECT to_jsonb(a)-'wid' FROM app.assistant_memory_settings a WHERE bot_id=$1),
     'pending',(SELECT count(*) FROM app.chat_visible m JOIN app.assistant_memory_settings a USING(bot_id) WHERE bot_id=$1 AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=app.current_wid() AND p.kind='tasks' AND p.target_id=m.task_id) AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND m.seq>a.cursor_seq AND m.role IN ('user','assistant','peer') AND m.source_key NOT LIKE 'stock-history:%'),
     'compression',(SELECT jsonb_build_object('count',count(*),'largest',max(tokens_before)) FROM app.context_checkpoints WHERE bot_id=$1 AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=$1)),
     'historyRange',(SELECT jsonb_build_object('first',min(created_at),'last',max(created_at)) FROM app.chat_visible m JOIN app.assistant_memory_settings a USING(bot_id) WHERE bot_id=$1 AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=app.current_wid() AND p.kind='tasks' AND p.target_id=m.task_id) AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND m.seq<=a.cursor_seq),
     'imports',coalesce((SELECT jsonb_agg(to_jsonb(i)-'wid'-'legacy_seq') FROM app.assistant_memory_imports i WHERE bot_id=$1),'[]'),
     'steps',coalesce((SELECT jsonb_agg(to_jsonb(i)-'wid') FROM app.assistant_memory_steps i WHERE bot_id=$1),'[]'),
     'migration',(SELECT to_jsonb(i)-'wid'-'scan_progress' FROM app.assistant_memory_migrations i WHERE bot_id=$1 ORDER BY (state='running') DESC, (name='topics-v1') DESC,name LIMIT 1))",bot);
        let reader = Reader {
            owner,
            bot,
            public: false,
            search_allowed: true,
        };
        let rows = self
            .memory_counts(
                &reader,
                Pool::Memory,
                &Filter {
                    exact: true,
                    ..Default::default()
                },
            )
            .await?;
        v["counts"] = json!(
            rows["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|g| json!({"kind":g["projectKey"],"count":g["active"]}))
                .collect::<Vec<_>>()
        );
        let query=format!("WITH visible AS ({}) SELECT jsonb_build_object('ref','personal:'||id,'title',title,'kind','memory','version',version,'updatedAt',updated_at)
            FROM visible WHERE extra->>'botId'=$3 AND extra->>'kind'='topic' ORDER BY updated_at DESC,id LIMIT 100",
            super::read::permitted_memories_for(
                "SELECT wid,id FROM app.assistant_memories WHERE wid=app.current_wid() AND status='active' AND bot_id=$3 AND kind='topic'"
            ));
        let topics: Vec<Value> = vals!(self, &query, owner, false, bot);
        v["topics"] = json!(topics);
        if v["settings"]["cursor_offset"].as_i64().unwrap_or(0) > 0 {
            v["pending"] = json!(v["pending"].as_i64().unwrap_or(0) + 1);
        }
        if v["settings"].is_object() {
            v["settings"]["effective_daily_budget"] = Value::Null;
            let paused = v["settings"]["next_attempt"]
                .as_i64()
                .is_some_and(|n| n >= PAUSED);
            if paused {
                v["settings"]["next_attempt"] = json!(PAUSED);
            }
            v["settings"]["paused"] = json!(paused);
        }
        Ok(v)
    }
    pub async fn memory_core(&mut self, owner: &str, bot: &str) -> Result<Value> {
        self.core_for_audience(owner, bot, false).await
    }

    pub(in crate::domains) async fn prompt_memory(
        &mut self,
        bot: &str,
        public: bool,
    ) -> Result<String> {
        let disabled: bool = val!(self, "SELECT EXISTS(
            SELECT FROM app.assistant_memory_settings a WHERE a.bot_id=$1 AND a.version>0 AND
            (a.enabled<>1 OR NOT EXISTS(SELECT FROM app.workspace_memory_settings w WHERE w.enabled=1)))", bot);
        if disabled {
            return Ok("长期记忆已关闭；连续对话和原文历史检索仍可使用。".into());
        }
        if !self.memory_tool_search_allowed(bot).await? {
            return Ok("长期记忆检索已禁用".into());
        }
        let core = self.core_for_audience("local-owner", bot, public).await?;
        Ok(string(&core, "rendered").to_owned())
    }

    async fn core_for_audience(&mut self, owner: &str, bot: &str, public: bool) -> Result<Value> {
        let reader = Reader {
            owner,
            bot,
            public,
            search_allowed: true,
        };
        let (mut entries, allowed, has_residents) = self.core_entries(&reader).await?;
        let mut about = Vec::new();
        let mut topics = Vec::new();
        // Authorization is shared, rendering order and duplicates are per scope.
        for (v, prefix) in entries.iter_mut().zip(["", "[共享] "]) {
            if public {
                v["content"]["about"] = json!([]);
            }
            for line in v["content"]["about"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                about.push(format!("- {prefix}{line}"));
            }
            let mut visible = Vec::new();
            for t in v["content"]["topics"].as_array().into_iter().flatten() {
                let reference = string(t, "ref");
                if (public || !reference.is_empty()) && !allowed.contains(reference) {
                    continue;
                }
                let suffix = if reference.is_empty() {
                    String::new()
                } else {
                    format!(" ({reference})")
                };
                topics.push(format!(
                    "- {prefix}{} — {}{suffix}",
                    string(t, "title"),
                    string(t, "line")
                ));
                visible.push(t.clone());
            }
            v["content"]["topics"] = json!(visible);
        }
        let mut lines = vec![
            format!("核心记忆（版本 {}）", entries[0]["version"]),
            if about.is_empty() {
                "关于用户：暂无"
            } else {
                "关于用户："
            }
            .into(),
        ];
        lines.extend(about);
        let residents = if public || !has_residents {
            Vec::new()
        } else {
            self.residents(owner, bot).await?
        };
        let rendered = super::editor::render_core(lines, topics, residents);
        Ok(
            json!({"bot":entries[0],"workspace":entries[1],"limit":1500,"rendered":rendered,"tokens":tokens(&rendered)}),
        )
    }
}

impl PgWrite {
    pub async fn save_memory_config(
        &mut self,
        owner: &str,
        v: &Value,
        key: Option<&WorkspaceCipher>,
        secret: Option<&str>,
    ) -> Result<()> {
        self.check_manager(owner)?;
        let kind = string(v, "kind");
        if !matches!(kind, "embedding" | "rerank") {
            return Err(error("检索设置类型无效"));
        }
        let stale = || error("检索设置已变化，请刷新");
        let version = v["version"]
            .as_i64()
            .filter(|v| *v >= 0)
            .ok_or_else(stale)?;
        let reset = v["reset"] == true;
        let cipher = if reset {
            None
        } else {
            secret
                .map(|value| key.ok_or(CoreError::MissingService)?.encrypt(value))
                .transpose()?
        };
        let changed = if reset {
            let deleted = exec!(
                self,
                "DELETE FROM app.memory_retrieval_settings WHERE kind=$1 AND version=$2",
                kind,
                version
            );
            if version == 0 && deleted == 0 {
                let exists: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.memory_retrieval_settings WHERE kind=$1)",
                    kind
                );
                if !exists {
                    return Ok(());
                }
            }
            deleted
        } else {
            // Reset removes the row. A stale edit must never re-create it.
            let sql = if version == 0 {
                "INSERT INTO app.memory_retrieval_settings VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,1,$7)
                 ON CONFLICT(wid,kind) DO UPDATE SET enabled=$2,format=$3,base_url=$4,model=$5,dimensions=$6,
                   updated_at=$7,version=1 WHERE memory_retrieval_settings.version=$8"
            } else {
                "UPDATE app.memory_retrieval_settings SET enabled=$2,format=$3,base_url=$4,model=$5,dimensions=$6,
                   updated_at=$7,version=version+1 WHERE kind=$1 AND version=$8"
            };
            exec!(
                self,
                sql,
                kind,
                i64::from(v["enabled"] == true),
                v["format"].as_str(),
                string(v, "baseUrl"),
                string(v, "model"),
                v["dimensions"].as_i64().filter(|x| *x > 0),
                now(),
                version
            )
        };
        if changed != 1 {
            return Err(stale());
        }
        let name = format!("retrieval-{kind}-key");
        if let Some(enc) = cipher {
            exec!(
                self,
                "INSERT INTO app.secrets VALUES(app.current_wid(),$1,$2)
              ON CONFLICT(wid,id) DO UPDATE SET ciphertext=excluded.ciphertext",
                name,
                enc
            );
        } else {
            exec!(self, "DELETE FROM app.secrets WHERE id=$1", name);
        }
        if kind == "embedding" {
            exec!(
                self,
                "DELETE FROM app.assistant_memory_steps WHERE step='embed'"
            );
        }
        self.notify_on_commit("memory.due");
        Ok(())
    }
    pub async fn save_memory_settings(&mut self, owner: &str, v: &Value) -> Result<()> {
        self.save_memory_settings_with_organizer(owner, v, None)
            .await
    }
    pub async fn save_memory_settings_with_organizer(
        &mut self,
        owner: &str,
        v: &Value,
        queue: Option<&dyn Organizer<PgWrite>>,
    ) -> Result<()> {
        self.check_manager(owner)?;
        let actions = ["resumeBotId", "closeWorkId", "retryForgetId"]
            .iter()
            .filter(|k| v.get(**k).is_some())
            .count();
        if actions > 1 {
            return Err(CoreError::Invalid);
        }
        if actions == 1 {
            if !matches!(self.context().principal(), Principal::User(_)) {
                return Err(CoreError::Forbidden);
            }
            if v.get("resumeBotId").is_some() {
                let bot = required(v, "resumeBotId", 100)?;
                self.memory_bot(owner, bot).await?;
                if exec!(self,"UPDATE app.assistant_memory_settings SET next_attempt=0,last_error=NULL,updated_at=$3
                    WHERE bot_id=$1 AND next_attempt>=$2 AND NOT EXISTS(SELECT FROM app.memory_work WHERE bot_id=$1)",
                    bot, PAUSED, now())!=1 {
                    return Err(CoreError::Conflict);
                }
            } else if v.get("closeWorkId").is_some() {
                let key = required(v, "closeWorkId", 100)?;
                // Close accepted-but-unanswered jobs as well. The
                // memory_closed trigger records the terminal unknown state.
                exec!(
                    self,
                    "UPDATE app.memory_work SET uncertain=true WHERE id=$1 AND bot_id IN (SELECT id FROM app.bots WHERE owner_user_id=$2)",
                    key,
                    owner
                );
                let bot: Option<String> = opt!(
                    self,
                    "DELETE FROM app.memory_work w WHERE w.id=$1 AND w.bot_id IN (SELECT id FROM app.bots WHERE owner_user_id=$2) RETURNING bot_id",
                    key,
                    owner
                );
                let bot = bot.ok_or(CoreError::Conflict)?;
                exec!(
                    self,
                    "UPDATE app.assistant_memory_settings SET next_attempt=$2,last_error='结果不明，已关闭' WHERE bot_id=$1",
                    bot,
                    PAUSED
                );
            } else {
                let key = required(v, "retryForgetId", 100)?;
                if exec!(
                    self,
                    "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
                    key
                ) != 1
                {
                    return Err(CoreError::Conflict);
                }
                exec!(
                    self,
                    "UPDATE app.memory_erasure_progress SET phase='stop',cursor_key='',rescan_count=0,reduction=0,successes=0 WHERE rule_id=$1",
                    key
                );
            }
            self.notify_on_commit("memory.due");
            return Ok(());
        }
        if !string(v, "botId").is_empty() {
            return Err(error("记忆已改为统一开关，请更新客户端后设置"));
        }
        let old = self.memory_settings(owner).await?;
        if v["version"] != old["version"] {
            return Err(error("记忆设置已变化，请刷新"));
        }
        let enabled = i64::from(v["enabled"].as_bool().ok_or(error("记忆开关无效"))?);
        let model_source = v
            .get("memoryModelSource")
            .unwrap_or(&old["memoryModelSource"])
            .as_str()
            .filter(|s| matches!(*s, "custom" | "platform"))
            .ok_or_else(|| error("无效的记忆模型来源"))?;
        // A platform switch does not depend on the availability of an old personal
        // provider. Ignore stale model fields echoed by a client in platform mode.
        let (primary, backup) = if model_source == "platform" {
            let saved = |name: &str, link: &str| {
                (
                    string(&old, name).to_owned(),
                    old[link].as_str().map(str::to_owned),
                )
            };
            (
                saved("model", "modelConnectionId"),
                saved("fallbackModel", "fallbackConnectionId"),
            )
        } else {
            let book = self.model_book(None).await?;
            (
                selection(&book, owner, &old, v, false)?,
                selection(&book, owner, &old, v, true)?,
            )
        };
        let get = |k| {
            v.get(k)
                .unwrap_or(&old[k])
                .as_str()
                .filter(|s| !s.is_empty())
        };
        if let Some(bot) = get("organizerBotId")
            && !self.memory_organizer_available(owner, bot).await?
        {
            return Err(error("请选择可用的外部整理助手"));
        }
        let consent = enabled == 1
            && model_source == "platform"
            && v.get("allowPlatformMuse")
                .unwrap_or(&old["allowPlatformMuse"])
                .as_bool()
                .unwrap_or(false);
        let cancel = get("organizerBotId") != old["organizerBotId"].as_str()
            || enabled == 0 && old["enabled"] == 1;
        if cancel
            && queue.is_none()
            && (get("organizerBotId").is_some() || old["organizerBotId"].is_string())
        {
            return Err(CoreError::MissingService);
        }
        let version = old["version"].as_i64().ok_or(CoreError::Internal)?;
        let sql = if version == 0 {
            "INSERT INTO app.workspace_memory_settings(wid,id,enabled,model,model_connection_id,fallback_model,fallback_connection_id,organizer_bot_id,version,memory_model_source,allow_platform_muse)
             VALUES(app.current_wid(),1,$1,$2,$3,$4,$5,$6,1,$8,$9) ON CONFLICT(wid,id) DO UPDATE
             SET enabled=$1,model=$2,model_connection_id=$3,fallback_model=$4,fallback_connection_id=$5,
                 organizer_bot_id=$6,version=1,memory_model_source=$8,allow_platform_muse=$9 WHERE workspace_memory_settings.version=$7"
        } else {
            "UPDATE app.workspace_memory_settings SET enabled=$1,model=$2,model_connection_id=$3,
                fallback_model=$4,fallback_connection_id=$5,organizer_bot_id=$6,memory_model_source=$8,allow_platform_muse=$9,version=version+1
             WHERE id=1 AND version=$7"
        };
        if exec!(
            self,
            sql,
            enabled,
            primary.0,
            primary.1,
            backup.0,
            backup.1,
            get("organizerBotId"),
            version,
            model_source,
            consent
        ) != 1
        {
            return Err(error("记忆设置已变化，请刷新"));
        }
        // A revision change withdraws every outstanding platform grant.
        // Never preserve uncommitted material across an opt-out.
        let released: Vec<(String,i64)> = sqlx::query_as("WITH stopped AS (
          UPDATE app.knowledge_attempts SET status='cancelled',envelope=NULL,finished_at=$1
          WHERE wid=app.current_wid() AND status IN ('running','received') AND settings_version=$2
          RETURNING id,lane,source_id,source_version
        ), release_memory AS (
          DELETE FROM app.memory_work m USING stopped a WHERE m.wid=app.current_wid()
            AND a.lane='memory' AND m.id=a.source_id AND m.organizer IS NULL
        ), mark_usage AS (
          UPDATE app.assistant_usage u SET status='unknown',finished_at=$1 FROM stopped a
          WHERE u.wid=app.current_wid() AND u.id=a.id AND u.status='running'
        ) UPDATE app.memory_model_results q SET status='dropped',reply=NULL FROM stopped a WHERE q.wid=app.current_wid()
            AND a.lane='library' AND q.request=a.source_id AND q.attempt=a.source_version AND q.status='sending'
          RETURNING q.request,q.attempt").bind(now()).bind(version).fetch_all(self.connection()).await.map_err(db_error)?;
        for (key, attempt) in released {
            self.library_reconciled_attempt(&key, attempt).await?;
        }
        self.notify_on_commit("knowledge.model");
        if cancel && let Some(queue) = queue {
            queue.cancel(self).await?;
        }
        exec!(
            self,
            "DELETE FROM app.memory_work WHERE NOT uncertain AND bot_id IN (SELECT id FROM app.bots WHERE owner_user_id=$1)",
            owner
        );
        exec!(self,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,cursor_seq,episode_cursor,updated_at)
     SELECT b.wid,b.id,$1,coalesce((SELECT max(seq) FROM app.message WHERE bot_id=b.id),0),coalesce((SELECT max(created_at) FROM app.conversation_episodes WHERE bot_id=b.id),0),$2 FROM app.bots b
     WHERE b.owner_user_id=$3 AND b.status NOT IN ('deleted','archived')
     ON CONFLICT(wid,bot_id) DO UPDATE SET enabled=excluded.enabled,updated_at=excluded.updated_at,version=assistant_memory_settings.version+1,last_error=NULL,next_attempt=0,
       cursor_seq=CASE WHEN $4 THEN excluded.cursor_seq ELSE assistant_memory_settings.cursor_seq END,
       cursor_offset=CASE WHEN $4 THEN 0 ELSE assistant_memory_settings.cursor_offset END,
       episode_cursor=CASE WHEN $4 THEN excluded.episode_cursor ELSE assistant_memory_settings.episode_cursor END",
       enabled,now(),owner,old["enabled"]==0&&enabled==1);
        exec!(
            self,
            "DELETE FROM app.assistant_memory_steps WHERE bot_id IN (SELECT id FROM app.bots WHERE owner_user_id=$1)",
            owner
        );
        self.notify_on_commit("memory.due");
        Ok(())
    }
    pub async fn save_memory_core(&mut self, owner: &str, v: &Value) -> Result<Value> {
        self.check_manager(owner)?;
        let bot = required(v, "botId", 100)?;
        let old = self.memory_core(owner, bot).await?;
        let (scope, k) = if v["scope"] == "workspace" {
            ("workspace", "")
        } else {
            ("bot", bot)
        };
        if old[scope]["version"] != v["version"] {
            return Err(error("核心记忆已被更新，请按最新版本重新提交"));
        }
        let content = super::editor::parse_core(v)?;
        if content == old[scope]["content"] {
            return Ok(old);
        }
        let version = v["version"].as_i64().ok_or(CoreError::Invalid)?;
        let sql = if version == 0 {
            "INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),$1,$2,$3,1,$4)
             ON CONFLICT(wid,scope,bot_id) DO UPDATE SET content=$3,version=1,updated_at=$4
             WHERE assistant_core_memory.version=$5"
        } else {
            "UPDATE app.assistant_core_memory SET content=$3,version=version+1,updated_at=$4
             WHERE scope=$1 AND bot_id=$2 AND version=$5"
        };
        if exec!(self, sql, scope, k, content.to_string(), now(), version) != 1 {
            return Err(error("核心记忆已被更新，请按最新版本重新提交"));
        }
        let view = self.memory_core(owner, bot).await?;
        if view["tokens"].as_u64().unwrap_or(1501) > 1500 || view[scope]["content"] != content {
            return Err(error("核心记忆超过限制或包含不可用引用"));
        }
        Ok(view)
    }
    pub async fn memory_import(&mut self, owner: &str, data: &Value) -> Result<Value> {
        self.check_manager(owner)?;
        let bot = required(data, "botId", 100)?;
        if !self.memory_enabled(owner, bot).await? {
            return Err(error("请先开启长期记忆"));
        }
        let range = if data.get("fromTime").is_some() {
            ("fromTime", "toTime", "created_at")
        } else {
            ("from", "to", "seq")
        };
        let from = data[range.0].as_i64().ok_or(CoreError::Invalid)?;
        let to = data[range.1]
            .as_i64()
            .filter(|n| *n >= from)
            .ok_or(CoreError::Invalid)?;
        let cursor: i64 = val!(
            self,
            "SELECT cursor_seq FROM app.assistant_memory_settings WHERE bot_id=$1",
            bot
        );
        let (lo, hi) = if range.2 == "seq" {
            if from < 1 || to > cursor {
                return Err(error("请选择已处理位置之前的有效消息范围"));
            }
            (from, to)
        } else {
            if from < 0 {
                return Err(error("日期范围无效"));
            }
            sqlx::query_as::<_,(i64,i64)>("SELECT min(seq),max(seq) FROM app.chat_visible m WHERE bot_id=$1 AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=app.current_wid() AND p.kind='tasks' AND p.target_id=m.task_id) AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND created_at BETWEEN $2 AND $3 AND seq<=$4 AND role IN ('user','assistant','peer') AND content<>'[已遗忘]' HAVING count(*)>0")
            .bind(bot).bind(from).bind(to).bind(cursor).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(error("该时间段没有可导入的历史"))?
        };
        exec!(
            self,
            "INSERT INTO app.assistant_memory_imports(wid,id,bot_id,from_seq,to_seq) VALUES(app.current_wid(),$1,$2,$3,$4)",
            id(),
            bot,
            lo,
            hi
        );
        self.notify_on_commit("memory.due");
        Ok(json!({"queued":true}))
    }
}

#[cfg(test)]
#[test]
fn provider_binding_survives_toggles_and_rejects_unavailable_models() {
    let connection=serde_json::from_value(json!({
       "id":"current","owner_user_id":"local-owner","workspace_id":"personal","display_name":"Fixture",
       "provider_id":"synthetic","endpoint":"https://test.invalid","default_model":"a","is_default":true,
       "version":1,"models":["a"],"models_version":1,"image_models":[],"image_version":0,"names":{},"options":{},
       "status":"active","enabled":true,"credential_ref":"fixture"
    })).unwrap();
    let book = Book(vec![connection]);
    let old = json!({"model":"a","modelConnectionId":"pinned","fallbackModel":""});
    let resolve = |v: &Value, backup| selection(&book, "local-owner", &old, v, backup);
    assert_eq!(
        resolve(&json!({"model":"a","enabled":false}), false)
            .unwrap()
            .1
            .as_deref(),
        Some("pinned")
    );
    assert_eq!(
        resolve(&json!({"fallbackModel":"a"}), true)
            .unwrap()
            .1
            .as_deref(),
        Some("current")
    );
    assert_eq!(resolve(&json!({"model":""}), false).unwrap().1, None);
    assert!(resolve(&json!({"model":"a","modelConnectionId":"missing"}), false).is_err());
    assert!(resolve(&json!({"fallbackModel":"hidden"}), true).is_err());
    assert!(selection(&book, "other", &old, &json!({"fallbackModel":"a"}), true).is_err());
}
