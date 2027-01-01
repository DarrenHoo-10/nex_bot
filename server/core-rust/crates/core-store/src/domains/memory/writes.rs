use super::*;

fn default_title(body: &str) -> String {
    clip(
        body.lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches('#')
            .trim(),
        80,
    )
}
fn default_access(key: &str, title: &str, content: &str) -> &'static str {
    let personal = [
        "关于我",
        "个人档案",
        "个人资料",
        "个人偏好",
        "个人隐私",
        "个人日记",
        "私人笔记",
        "家庭成员",
        "家庭关系",
        "亲属",
        "体检",
        "病历",
        "健康档案",
        "财务",
        "资产",
        "收入",
        "银行",
        "账单",
        "账号",
        "密码",
        "证件",
        "身份证",
        "护照",
    ];
    if key.starts_with("nexagent-")
        || personal.iter().any(|t| title.contains(t))
        || restricted(title)
        || restricted(content)
    {
        "L3"
    } else {
        "L1"
    }
}
impl PgWrite {
    pub async fn memory_document_write(
        &mut self,
        owner: &str,
        data: &Value,
        call: Option<&str>,
    ) -> Result<Value> {
        self.write_document_mode(owner, data, call, None).await
    }
    /// D08 owns the tool state and outbox. D27 still records the causal
    /// document receipt for erasure, without preempting D08 settlement.
    pub async fn memory_tool_document(
        &mut self,
        reader: &Reader<'_>,
        data: &Value,
        call: &str,
    ) -> Result<Value> {
        let mut input = data.clone();
        input["botId"] = json!(reader.bot);
        self.write_document_mode(reader.owner, &input, Some(call), Some(reader.public))
            .await
    }
    async fn write_document_mode(
        &mut self,
        owner: &str,
        data: &Value,
        call: Option<&str>,
        tool_public: Option<bool>,
    ) -> Result<Value> {
        self.check_manager(owner)?;
        let bot = required(data, "botId", 100)?;
        self.memory_bot(owner, bot).await?;
        if let Some(call) = call {
            if val!(self,"SELECT EXISTS(SELECT FROM app.tool_calls c WHERE c.wid=app.current_wid() AND c.id=$1 AND
               (EXISTS(SELECT FROM app.memory_pending_targets t WHERE t.wid=c.wid AND t.kind='tasks' AND t.target_id=c.task_id)
                OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)))",call){
                return Err(CoreError::Conflict)
            }
            let saved:Option<Value>=opt!(self,"SELECT jsonb_build_object('documentId',memory_document_id,'version',committed_version,'saved',true)
        FROM app.memory_write_receipts WHERE tool_call_id=$1 AND owner_user_id=$2 AND bot_id=$3",call,owner,bot);
            if let Some(mut v) = saved {
                if tool_public.is_some() {
                    v["ref"] = json!(format!("memory:{}", string(&v, "documentId")));
                }
                return Ok(v);
            }
        }
        let key = if data["documentId"].is_string() {
            required(data, "documentId", 100)?.to_owned()
        } else {
            id()
        };
        let title = required(data, "title", 200)?;
        let body = required(data, "content", 50_000)?;
        validate_content(title, body)?;
        let v = data
            .get("expectedVersion")
            .map_or(Some(0), Value::as_i64)
            .filter(|v| *v >= 0 && *v < 9007199254740991)
            .ok_or(error("记忆版本无效"))?;
        let scope = if data["scope"] == "workspace" {
            "workspace"
        } else {
            "bot"
        };
        let level = if data.get("accessLevel").is_some() {
            string(data, "accessLevel").to_uppercase()
        } else {
            default_access(&key, title, body).to_owned()
        };
        if !matches!(level.as_str(), "L1" | "L2" | "L3") {
            return Err(error("权限级别无效，请使用 L1、L2 或 L3"));
        }
        let mut source = json!({"actor":if call.is_some(){"agent"}else{"owner"},"callId":call});
        let mut book = None;
        if let Some(public) = tool_public {
            source["publicTopic"] = json!(public);
            if v > 0 {
                book = self.lock_page_books(owner, &key, None).await?;
                if public && !self.memory_public_writer(&key).await? {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        let source = source.to_string();
        let digest = hash(body);
        let storage = format!("memory/{key}");
        let changed = if v == 0 {
            exec!(self,"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
        VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,'active',$9,$9,$10) ON CONFLICT DO NOTHING",
        &key,owner,scope,(scope=="bot").then_some(bot),title,&storage,&digest,&source,now(),level)
        } else {
            // Check the old call and its review in the conditional update.
            // An editor can still hold a matching version after D07 withdraws it.
            let sql=format!("UPDATE app.memory_documents d SET title=$4,content_hash=$5,updated_at=$6,version=d.version+1,
        source_json=CASE WHEN d.source_json::jsonb->>'origin'='nexagent-decisions' OR d.source_json::jsonb->>'generatedBy'='nexagent-decisions'
          THEN ($7::text::jsonb||jsonb_build_object('origin','nexagent-decisions'))::text ELSE $7 END
        WHERE d.id=$3 AND d.version=$8 AND {DOCUMENT_VISIBLE}
          AND (d.scope='workspace' OR d.bot_id=$9)
          AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id)");
            exec!(
                self,
                &sql,
                owner,
                false,
                &key,
                title,
                &digest,
                now(),
                &source,
                v,
                bot
            )
        };
        if changed != 1 {
            return Err(error("记忆已被更新，请重新读取后提交"));
        }
        exec!(
            self,
            "INSERT INTO app.memory_content VALUES(app.current_wid(),$1,$2) ON CONFLICT(wid,document_id) DO UPDATE SET content=excluded.content",
            &key,
            body
        );
        exec!(
            self,
            "INSERT INTO app.memory_document_versions VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
            &key,
            v + 1,
            body,
            title,
            &digest
        );
        let mut result = json!({"documentId":key,"version":v+1,"saved":true});
        if tool_public.is_some() {
            result["ref"] = json!(format!("memory:{key}"));
        }
        if let Some(call) = call {
            let saved = result.to_string();
            exec!(self,"INSERT INTO app.memory_write_receipts(wid,tool_call_id,workspace_id,owner_user_id,bot_id,memory_document_id,expected_version,committed_version,content_hash,storage_key,result_hash,committed_at)
         VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,$9,$10)",call,owner,bot,&key,v,v+1,digest,storage,hash(&saved),now());
            if tool_public.is_none()
                && exec!(
                    self,
                    "UPDATE app.tool_calls SET status='succeeded',result_json=$2,result_hash=$3,version=version+1 WHERE id=$1 AND bot_id=$4 AND owner_user_id=$5 AND target_kind='memory' AND target_id=$6",
                    call,
                    &saved,
                    hash(&saved),
                    bot,
                    owner,
                    &key
                ) != 1
            {
                return Err(CoreError::Conflict);
            }
        }
        if tool_public.is_some() {
            self.memory_audit(
                if v == 0 {
                    "kb.page.create"
                } else {
                    "kb.page.update"
                },
                "agent",
                &key,
                v + 1,
                now(),
            )
            .await?;
        }
        if tool_public.is_some() && v > 0 {
            self.invalidate_authorized_document(owner, &key, false)
                .await?;
            if let Some(id) = book {
                self.sync_memory_book(owner, &id, None, now()).await?;
            }
        }
        self.notify_on_commit("memory.due");
        Ok(result)
    }
    pub async fn memory_tool_delete(
        &mut self,
        owner: &str,
        key: &str,
        version: i64,
    ) -> Result<Value> {
        self.check_manager(owner)?;
        let book = self.lock_page_books(owner, key, None).await?;
        let result = self.delete_authorized_document(owner, key, version).await?;
        self.memory_audit("kb.page.delete", "agent", key, version, now())
            .await?;
        if let Some(id) = book {
            self.sync_memory_book(owner, &id, Some(key), now()).await?;
        }
        Ok(result)
    }
    pub async fn memory_document_delete(
        &mut self,
        owner: &str,
        key: &str,
        version: i64,
    ) -> Result<Value> {
        self.check_manager(owner)?;
        self.delete_authorized_document(owner, key, version).await
    }
    pub(super) async fn delete_authorized_document(
        &mut self,
        owner: &str,
        key: &str,
        version: i64,
    ) -> Result<Value> {
        let parent = self.lock_page_books(owner, key, None).await?;
        if exec!(
            self,
            "UPDATE app.memory_documents SET status='deleted',version=version+1,updated_at=$3 WHERE id=$1 AND version=$2 AND status='active' AND owner_user_id=$4 AND book_id IS NOT DISTINCT FROM $5",
            key,
            version,
            now(),
            owner,
            &parent
        ) != 1
        {
            return Err(error("记忆版本已变化"));
        }
        self.invalidate_authorized_document(owner, key, true)
            .await?;
        Ok(json!({"ok":true}))
    }
    pub async fn memory_note(
        &mut self,
        owner: &str,
        action: &str,
        data: &Value,
        cli: bool,
    ) -> Result<Value> {
        self.memory_note_checked(owner, action, data, cli, None)
            .await
    }
    pub async fn memory_note_checked(
        &mut self,
        owner: &str,
        action: &str,
        data: &Value,
        cli: bool,
        erasers: Option<&Erasers>,
    ) -> Result<Value> {
        self.check_manager(owner)?;
        self.write_scoped_note(owner, action, data, cli, erasers, None)
            .await
    }
    pub(in crate::domains) async fn external_note_write(
        &mut self,
        bot: &str,
        create: bool,
        data: &Value,
    ) -> Result<Value> {
        if !matches!(self.context().principal(), Principal::ExternalBot(id) if id == bot)
            || data["sourceKind"] != "external_bot"
            || data["sourceRef"] != format!("ext-bot:{bot}")
        {
            return Err(CoreError::Forbidden);
        }
        self.write_scoped_note(
            "local-owner",
            if create { "create" } else { "update" },
            data,
            true,
            None,
            Some(&format!("bot:{bot}")),
        )
        .await
    }
    pub async fn device_note_write(
        &mut self,
        action: &str,
        data: &Value,
        approved: Option<(&str, i64)>,
        erasers: Option<&Erasers>,
    ) -> Result<Value> {
        if !matches!(self.context().principal(), Principal::Device(_)) {
            return Err(CoreError::Forbidden);
        }
        if matches!(action, "delete" | "forget") {
            let key = required(data, "id", 100)?;
            let version: Option<i64> = opt!(
                self,
                "SELECT version FROM app.workspace_memories WHERE id=$1 AND status IN ('active','superseded') AND owner_user_id='local-owner' AND scope<>'bot' FOR UPDATE",
                key
            );
            if approved != Some((key, version.ok_or(CoreError::NotFound)?)) {
                return Err(CoreError::Conflict);
            }
        }
        match action {
            "create" | "update" => {}
            "delete" | "forget"
                if approved.is_some_and(|(key, version)| {
                    !key.is_empty() && data["id"] == key && data["expectedVersion"] == version
                }) => {}
            _ => return Err(CoreError::Forbidden),
        }
        self.write_scoped_note("local-owner", action, data, true, erasers, None)
            .await
    }
    pub async fn memory_tool_note(
        &mut self,
        reader: &Reader<'_>,
        task: &str,
        action: &str,
        data: &Value,
    ) -> Result<Value> {
        self.check_manager(reader.owner)?;
        if reader.public
            || !reader.search_allowed
            || !matches!(action, "update" | "delete")
            || !self.memory_local_request(task).await?
        {
            return Err(CoreError::Forbidden);
        }
        let actor = format!("bot:{}", reader.bot);
        self.write_scoped_note(reader.owner, action, data, false, None, Some(&actor))
            .await
    }
    async fn write_scoped_note(
        &mut self,
        owner: &str,
        action: &str,
        data: &Value,
        cli: bool,
        erasers: Option<&Erasers>,
        agent: Option<&str>,
    ) -> Result<Value> {
        let create = action == "create";
        let mut key = if create {
            id()
        } else {
            required(data, "id", 100)?.to_owned()
        };
        let previous: Value = if create {
            Value::Null
        } else {
            // Deletion and erasure also rewrite the supersession chain.
            // Ordinary edits validate the observed version at UPDATE instead.
            let destructive = matches!(action, "delete" | "forget" | "purge");
            let mut sql=String::from("SELECT to_jsonb(n)-'wid' FROM app.workspace_memories n
                WHERE id=$1 AND owner_user_id=$2 AND workspace_id='personal' AND (status='active' OR ($4 AND status='superseded'))
                AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories') AND (NOT $3 OR scope<>'bot')");
            if destructive {
                sql.push_str(" FOR UPDATE");
            }
            opt!(
                self,
                &sql,
                &key,
                owner,
                cli,
                cli && matches!(action, "delete" | "forget")
            )
            .ok_or(error("记忆不存在或已删除"))?
        };
        if !create
            && matches!(self.context().principal(), Principal::ExternalBot(_))
            && previous["sensitivity"] != "normal"
        {
            return Err(CoreError::Forbidden);
        }
        let version = previous["version"].as_i64().unwrap_or(0);
        if !create
            && data
                .get("expectedVersion")
                .is_some_and(|v| v.as_i64() != Some(version))
        {
            return Err(error(format!("记忆版本已变化（当前 v{version}）")));
        }
        if matches!(action, "forget" | "delete" | "purge") {
            let ids = if action == "delete" {
                vec![key.clone()]
            } else {
                self.chains(owner, &[], std::slice::from_ref(&key)).await?
            };
            if action != "delete" {
                let plan = ForgetPlan {
                    workspace_memories: ids.clone(),
                    ..Default::default()
                };
                let hooks = erasers.ok_or(CoreError::MissingService)?;
                let rule_id = format!("note:{}", hash(&canonical(&json!(ids))));
                let mut cursor = String::new();
                loop {
                    if self.batch_full() {
                        return Err(CoreError::Busy);
                    }
                    let page = hooks
                        .redact_page(
                            self,
                            ForgetPage {
                                rule_id: &rule_id,
                                stage: ForgetStage::Related,
                                plan: &plan,
                                after: &cursor,
                                limit: 16,
                            },
                        )
                        .await?;
                    page.validate(&cursor, 16)?;
                    let Some(next) = page.next else { break };
                    cursor = next;
                }
                if !hooks.verify_forget(self, &rule_id, &plan).await? {
                    return Err(CoreError::Conflict);
                }
            }
            self.retract(&ids, action != "delete").await?;
            if action == "purge" {
                exec!(
                    self,
                    "DELETE FROM app.workspace_memory_versions WHERE memory_id=ANY($1)",
                    &ids
                );
                exec!(
                    self,
                    "DELETE FROM app.workspace_memories WHERE id=ANY($1)",
                    &ids
                );
            }
            return Ok(if action == "delete" {
                json!({"id":key,"title":previous["title"],"deleted":true,"version":version+1})
            } else {
                json!({"id":key,"title":previous["title"],"forgotten":true,"count":ids.len()})
            });
        }
        if !create && action != "update" {
            return Err(CoreError::Invalid);
        }
        let fallback = |field| {
            if data.get(field).is_some() {
                string(data, field)
            } else {
                string(&previous, field)
            }
        };
        let content = fallback("content");
        if content.is_empty() || content.encode_utf16().count() > 10_000 {
            return Err(CoreError::Invalid);
        }
        let mut title = clip(fallback("title"), 200);
        if title.is_empty()
            || (!data["title"].is_string() && title == default_title(string(&previous, "content")))
        {
            title = default_title(content);
        }
        validate_content(&title, content)?;
        let source = if create || (cli && data["supersede"] == true) {
            string(data, "sourceKind")
        } else {
            string(&previous, "source_kind")
        };
        let source = if source.is_empty() {
            if cli { "cli" } else { "ui" }
        } else {
            source
        };
        let source_ref = if (create || data["supersede"] == true) && cli {
            string(data, "sourceRef")
        } else {
            string(&previous, "source_ref")
        };
        let project = if create {
            string(data, "project")
        } else {
            string(&previous, "project_key")
        };
        if project.eq_ignore_ascii_case("all") {
            return Err(error("不能使用 project=all 创建记忆"));
        }
        let project = (!matches!(project, "" | "workspace" | "global" | "auto")).then_some(project);
        let scope = if create {
            match string(data, "scope") {
                "bot" if cli => return Err(CoreError::Forbidden),
                s @ ("workspace" | "project" | "bot") => s,
                _ if project.is_some() => "project",
                _ => "workspace",
            }
        } else {
            string(&previous, "scope")
        };
        if source == "session_auto" {
            let enabled: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.workspace_memory_settings WHERE id=1 AND enabled=1)"
            );
            if !enabled {
                return Ok(json!({"created":false,"skipped":"memory_disabled"}));
            }
            if data["scope"] != "workspace" && project.is_none() {
                return Ok(json!({"created":false,"skipped":"no_project"}));
            }
        }
        if scope == "project" && project.is_none() {
            return Err(error("项目记忆必须指定有效的 projectKey"));
        }
        let project = project.filter(|_| scope == "project");
        let bot = (scope == "bot").then(|| {
            if create {
                string(data, "botId")
            } else {
                string(&previous, "bot_id")
            }
        });
        if let Some(b) = bot {
            self.memory_bot(owner, b).await?;
        }
        let kind = match fallback("kind") {
            s @ ("fact" | "decision" | "rule" | "lesson" | "observation") => s,
            _ => "fact",
        };
        let mut tags = Vec::new();
        let old: Value = serde_json::from_str(string(&previous, "tags_json")).unwrap_or_default();
        for tag in data
            .get("tags")
            .unwrap_or(&old)
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let s = clip(tag, 48);
            if !tags.contains(&s) {
                tags.push(s);
            }
            if tags.len() == 16 {
                break;
            }
        }
        let sensitivity = if restricted(&format!("{title}\n{content}\n{}", tags.join(" "))) {
            "restricted"
        } else {
            "normal"
        };
        let digest = hash(content);
        const NOTE_MATCH: &str = "SELECT id FROM app.workspace_memories WHERE workspace_id='personal' AND owner_user_id=$1 AND status='active' AND scope=$2 AND project_key IS NOT DISTINCT FROM $3 AND bot_id IS NOT DISTINCT FROM $4 AND content_hash=$5 ORDER BY created_at,id LIMIT 1";
        let mut duplicate: Option<String> = if create {
            opt!(self, NOTE_MATCH, owner, scope, project, bot, &digest)
        } else {
            None
        };
        let supersede = !create && data["supersede"] == true;
        let old_key = key.clone();
        if let Some(existing) = duplicate.as_ref() {
            key.clone_from(existing);
        } else {
            if supersede {
                key = id();
            }
            let tags = json!(tags).to_string();
            if create || supersede {
                let inserted=exec!(self,"INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,project_key,bot_id,kind,title,content,tags_json,source_kind,source_ref,sensitivity,content_hash,created_at,updated_at,dedup_create)
         VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$14,$15)
         ON CONFLICT (wid,workspace_id,owner_user_id,scope,project_key,bot_id,content_hash)
            WHERE dedup_create AND version=1 AND status='active' DO NOTHING",
         &key,owner,scope,project,bot,kind,&title,content,&tags,clip(source,48),clip(source_ref,240),sensitivity,&digest,now(),create);
                if inserted == 0 {
                    // The competing insert has committed. Resolve the winner
                    // under a fresh statement snapshot without a second edit.
                    duplicate = opt!(self, NOTE_MATCH, owner, scope, project, bot, &digest);
                    key = duplicate.clone().ok_or(CoreError::Conflict)?;
                }
                if supersede {
                    if exec!(self,"UPDATE app.workspace_memories SET status='superseded',superseded_by=$2,
                        version=version+1,updated_at=$3 WHERE id=$1 AND status='active' AND version=$4",
                        &old_key,&key,now(),version) != 1 { return Err(CoreError::Conflict); }
                }
            } else if exec!(
                self,
                "UPDATE app.workspace_memories SET title=$2,content=$3,content_hash=$4,
                tags_json=$5,kind=$6,sensitivity=$7,updated_at=$8,version=version+1
                WHERE id=$1 AND status='active' AND version=$9",
                &key,
                &title,
                content,
                &digest,
                &tags,
                kind,
                sensitivity,
                now(),
                version
            ) != 1
            {
                return Err(CoreError::Conflict);
            }
            if duplicate.is_none() {
                exec!(
                    self,
                    "INSERT INTO app.workspace_memory_versions SELECT wid,id,version,title,content,tags_json,content_hash,$2,updated_at FROM app.workspace_memories WHERE id=$1",
                    &key,
                    if let Some(agent) = agent {
                        agent.to_owned()
                    } else if cli {
                        format!("cli-session:{}", string(data, "sourceRef"))
                    } else {
                        "owner".to_owned()
                    }
                );
                self.notify_on_commit("memory.due");
            }
        }
        let reader = Reader {
            owner,
            bot: bot.unwrap_or(""),
            search_allowed: true,
            public: false,
        };
        let row = self
            .memory_rows(
                &reader,
                Pool::Note,
                &Filter {
                    all: true,
                    ids: &[key],
                    ..Default::default()
                },
                1,
            )
            .await?
            .pop()
            .ok_or(CoreError::Conflict)?;
        let mut response = json!({"item":row.item()});
        if create {
            response["created"] = json!(duplicate.is_none());
            response["deduplicated"] = json!(duplicate.is_some());
        }
        if supersede {
            response["supersededId"] = json!(old_key);
        }
        Ok(response)
    }
}

impl PgWrite {
    pub async fn store_embedding(
        &mut self,
        reader: &Reader<'_>,
        row: &Row,
        vector: &Vector,
        config_version: i64,
    ) -> Result<bool> {
        Ok(self
            .store_embedding_batch(reader, [(row, vector)], config_version)
            .await?
            == 1)
    }

    pub async fn store_embeddings(
        &mut self,
        reader: &Reader<'_>,
        rows: &[(Row, Vector)],
        version: i64,
    ) -> Result<usize> {
        self.store_embedding_batch(reader, rows.iter().map(|(r, v)| (r, v)), version)
            .await
    }

    async fn store_embedding_batch<'a>(
        &mut self,
        reader: &Reader<'_>,
        rows: impl IntoIterator<Item = (&'a Row, &'a Vector)>,
        version: i64,
    ) -> Result<usize> {
        use std::collections::{BTreeMap, HashMap};
        let config:Option<(i64,i64,String,Option<i64>)>=sqlx::query_as(
            "SELECT enabled,version,model,dimensions FROM app.memory_retrieval_settings WHERE kind='embedding'")
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let mut groups = BTreeMap::new();
        for (row, vector) in rows {
            let dims = vector.values.len();
            let current = match &config {
                None => version == 0,
                Some((enabled, v, model, d)) => {
                    *enabled == 1
                        && *v == version
                        && *model == vector.model
                        && d.is_none_or(|n| n == dims as i64)
                }
            };
            if current {
                groups
                    .entry((row.pool.key(), vector.model.as_str(), dims))
                    .or_insert_with(Vec::new)
                    .push((row, vector));
            }
        }
        let mut count = 0;
        for ((kind, model, dims), mut group) in groups {
            group.sort_by_key(|(row, _)| &row.id);
            for batch in group.chunks(100) {
                let ids: Vec<_> = batch.iter().map(|(r, _)| r.id.clone()).collect();
                // Use the same permission and erasure checks as a single source read.
                let live = self
                    .memory_rows(
                        reader,
                        batch[0].0.pool,
                        &Filter {
                            all: true,
                            ids: &ids,
                            model: Some((model, dims)),
                            exact: true,
                            ..Default::default()
                        },
                        ids.len() as i64,
                    )
                    .await?;
                let live: HashMap<_, _> = live.iter().map(|r| (&r.id, r)).collect();
                let mut keys = Vec::new();
                let mut vectors: Vec<Vec<u8>> = Vec::new();
                let mut hashes = Vec::new();
                let mut repeats = Vec::new();
                for &(row, vector) in batch {
                    let Some(current) = live.get(&row.id) else {
                        continue;
                    };
                    if current.version != row.version || current.updated != row.updated {
                        continue;
                    }
                    let content = row.embedding();
                    if current.embedding() != content {
                        continue;
                    }
                    let packed: Vec<_> =
                        vector.values.iter().flat_map(|v| v.to_le_bytes()).collect();
                    if similarity(&vector.values, &packed).is_none() {
                        return Err(CoreError::Invalid);
                    }
                    if current.fresh() {
                        count += usize::from(current.vector.as_deref() == Some(packed.as_slice()));
                    } else if keys.last() == Some(&row.id.as_str()) {
                        // A duplicate key must not appear twice in a single INSERT.
                        if vectors.last() == Some(&packed) {
                            repeats.push(row.id.as_str());
                        }
                    } else {
                        keys.push(row.id.as_str());
                        vectors.push(packed);
                        hashes.push(hash(&content));
                    }
                }
                if keys.is_empty() {
                    continue;
                }
                let saved:Vec<String>=sqlx::query_scalar(
                    "INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at)
                     SELECT app.current_wid(),$1,k,$2,$3,bytes,digest,$4
                     FROM unnest($5::text[],$6::bytea[],$7::text[]) AS batch(k,bytes,digest)
                     ON CONFLICT(wid,kind,ref_id) DO UPDATE SET model=excluded.model,dims=excluded.dims,
                       vector=excluded.vector,content_hash=excluded.content_hash,updated_at=excluded.updated_at
                     WHERE (memory_vectors.model,memory_vectors.dims,memory_vectors.content_hash)
                         IS DISTINCT FROM (excluded.model,excluded.dims,excluded.content_hash)
                     RETURNING ref_id")
                     .bind(kind).bind(model).bind(dims as i64).bind(now()).bind(&keys).bind(&vectors).bind(hashes)
                     .fetch_all(self.connection()).await.map_err(db_error)?;
                count += saved.len()
                    + repeats
                        .iter()
                        .filter(|id| saved.iter().any(|key| key == **id))
                        .count();
            }
        }
        Ok(count)
    }
}
