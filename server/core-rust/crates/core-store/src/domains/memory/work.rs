use super::*;
pub type Ports = dyn MemoryPorts<PgRead, PgWrite>;
impl PgWrite {
    pub async fn memory_due(&mut self, owner: &str) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        self.check_owner(owner)?;
        Ok(vals!(
            self,
            "SELECT s.bot_id FROM app.assistant_memory_settings s JOIN app.bots b ON b.id=s.bot_id
    WHERE b.owner_user_id=$1 AND b.status='active' AND s.enabled=1 AND s.next_attempt<=$2
    AND EXISTS(SELECT FROM app.workspace_memory_settings WHERE enabled=1)
    AND NOT EXISTS(SELECT FROM app.memory_work w WHERE w.bot_id=s.bot_id)
    AND s.bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots')
    ORDER BY s.next_attempt,s.bot_id LIMIT 16 FOR UPDATE OF s",
            owner,
            now()
        ))
    }
    pub async fn memory_schedule(&mut self, owner: &str, bot: &str, ports: &Ports) -> Result<bool> {
        self.lock_workflow().await?;
        let settings = self.memory_settings(owner).await?;
        if settings["enabled"] != 1 {
            return Ok(false);
        }
        let cursor:Option<i64>=opt!(self,"SELECT cursor_seq FROM app.assistant_memory_settings s WHERE bot_id=$1 AND bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots') AND enabled=1 AND next_attempt<=$2
      AND NOT EXISTS(SELECT FROM app.memory_work w WHERE w.bot_id=$1) FOR UPDATE",bot,now());
        let Some(cursor) = cursor else {
            return Ok(false);
        };
        let import:Option<(String,i64,i64)>=sqlx::query_as("SELECT id,from_seq,to_seq FROM app.assistant_memory_imports WHERE bot_id=$1 ORDER BY legacy_seq LIMIT 1 FOR UPDATE")
       .bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let (start, end) = import.as_ref().map_or((cursor, i64::MAX), |(_, from, to)| {
            (from.saturating_sub(1), *to)
        });
        self.migration_start(bot).await?;
        let mut kind = "message-deletion";
        let mut rows = self.review_batch(owner, bot).await?;
        if rows.is_empty() {
            kind = "retain";
            rows=vals!(self,"SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,'content',m.content,'conversation',m.conversation_id,'time',m.created_at)
     FROM app.chat_visible m WHERE m.bot_id=$1 AND m.seq>$2 AND m.seq<=$3 AND m.role IN ('user','assistant','peer')
      AND m.content<>'[已遗忘]' AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND ($4 OR m.source_key NOT LIKE 'stock-history:%')
      AND NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL AND message_ids::jsonb ? m.id)
     ORDER BY m.seq LIMIT 32",bot,start,end,import.is_some());
        }
        if rows.is_empty() {
            if let Some((key, _, _)) = import.as_ref() {
                exec!(
                    self,
                    "DELETE FROM app.assistant_memory_imports WHERE id=$1",
                    key
                );
                return Ok(true);
            }
            if let Some(batch) = self.cleanup_next(owner, bot).await? {
                (kind, rows) = batch;
            } else {
                (kind, rows) = self.next_topics(owner, bot).await?;
            }
            if rows.is_empty() {
                kind = "episode";
                rows=vals!(self,"SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,'content',m.content,'conversation',m.conversation_id,'time',m.created_at)
         FROM app.chat_visible m JOIN app.conversation_topic_marks a ON a.conversation_id=m.conversation_id
         WHERE m.bot_id=$1 AND m.content<>'[已遗忘]' AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND m.seq<=a.input_seq AND m.conversation_id=(
          SELECT x.conversation_id FROM app.conversation_topic_marks x JOIN app.conversations c ON c.id=x.conversation_id
          WHERE c.bot_id=$1 AND c.status<>'deleted' ORDER BY x.created_at,x.conversation_id LIMIT 1) ORDER BY m.seq LIMIT 128",bot);
            }
        }
        if rows.is_empty() {
            exec!(
                self,
                "UPDATE app.assistant_memory_settings SET next_attempt=$2 WHERE bot_id=$1",
                bot,
                now() + 5000
            );
            return Ok(false);
        }
        let ids: Vec<_> = rows.iter().map(|v| string(v, "id").to_owned()).collect();
        let last = rows
            .last()
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or(cursor);
        let input = json!(rows);
        let job = Work {
            id: id(),
            bot: bot.into(),
            kind: kind.into(),
            organizer: settings["organizerBotId"].as_str().map(str::to_owned),
            settings,
            input,
        };
        exec!(
            self,
            "INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,import_id,last_seq,created_at,organizer)
             VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &job.id,
            bot,
            kind,
            &ids,
            hash(&canonical(&job.input)),
            job.settings["version"].as_i64().unwrap_or_default(),
            import.as_ref().map(|v| &v.0),
            last,
            now(),job.organizer.as_deref()
        );
        self.dispatch_work(ports, job).await?;
        Ok(true)
    }
    async fn dispatch_work(&mut self, ports: &Ports, job: Work) -> Result<()> {
        // One outstanding receipt per bot. Only a definitive unavailability
        // before inbox acceptance may fall back to the configured model.
        validate_outbound(&job.input)?;
        exec!(self, "SAVEPOINT memory_inbox");
        match ports.submit(self, &job).await {
            Err(CoreError::NotFound) if job.organizer.is_some() => {
                exec!(self, "ROLLBACK TO SAVEPOINT memory_inbox");
                exec!(
                    self,
                    "UPDATE app.memory_work SET organizer=NULL WHERE id=$1",
                    &job.id
                );
                self.submit_model(
                    ports,
                    Work {
                        organizer: None,
                        ..job
                    },
                )
                .await?;
            }
            Err(CoreError::UnknownEffect | CoreError::Timeout) => {
                exec!(
                    self,
                    "UPDATE app.memory_work SET uncertain=true WHERE id=$1",
                    &job.id
                );
            }
            value => value?,
        }
        exec!(self, "RELEASE SAVEPOINT memory_inbox");
        Ok(())
    }
    async fn submit_model(&mut self, ports: &Ports, job: Work) -> Result<()> {
        validate_outbound(&job.input)?;
        match ports.submit(self, &job).await {
            Err(CoreError::UnknownEffect | CoreError::Timeout) => {
                exec!(
                    self,
                    "UPDATE app.memory_work SET uncertain=true WHERE id=$1",
                    &job.id
                );
                Ok(())
            }
            result => result,
        }
    }
    pub async fn memory_job_failed(&mut self, bot: &str, step: &str) -> Result<()> {
        exec!(self,"INSERT INTO app.assistant_memory_steps(wid,bot_id,step,failures,next_at,error,updated_at)
    VALUES(app.current_wid(),$1,$2,1,$3+5000,'记忆整理失败',$3)
    ON CONFLICT(wid,bot_id,step) DO UPDATE SET failures=assistant_memory_steps.failures+1,
     next_at=excluded.updated_at+least(3600000,5000*(1::bigint<<least(9,assistant_memory_steps.failures)::int)),updated_at=excluded.updated_at",bot,step,now());
        exec!(
            self,
            "UPDATE app.assistant_memory_settings SET next_attempt=(SELECT next_at FROM app.assistant_memory_steps WHERE bot_id=$1 AND step=$2),last_error='记忆整理失败' WHERE bot_id=$1",
            bot,
            step
        );
        Ok(())
    }
    pub async fn memory_batch(
        &mut self,
        owner: &str,
        ports: &Ports,
        bots: &[String],
    ) -> Result<usize> {
        self.lock_workflow().await?;
        let mut total = 0;
        for bot in bots {
            exec!(self, "SAVEPOINT memory_item");
            match self.memory_schedule(owner, bot, ports).await {
                Ok(queued) => total += usize::from(queued),
                Err(_) => {
                    exec!(self, "ROLLBACK TO SAVEPOINT memory_item");
                    self.memory_job_failed(bot, "schedule").await?;
                }
            }
            exec!(self, "RELEASE SAVEPOINT memory_item");
        }
        Ok(total)
    }
    /// Called by the authenticated inbox/model receipt consumer. Stale or
    /// repeated receipts never advance the cursor or re-create a deleted row.
    pub async fn memory_complete(
        &mut self,
        owner: &str,
        key: &str,
        output: &Value,
        ports: &Ports,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        if output["pending"] == true || output["unknown"] == true {
            exec!(
                self,
                "UPDATE app.memory_work SET uncertain=true WHERE id=$1",
                key
            );
            return Ok(false);
        }
        exec!(
            self,
            "UPDATE app.memory_work SET uncertain=false WHERE id=$1 AND uncertain",
            key
        );
        let work: Option<Value> = opt!(
            self,
            "DELETE FROM app.memory_work w WHERE id=$1 RETURNING to_jsonb(w)-'wid'",
            key
        );
        let Some(w) = work else { return Ok(false) };
        let bot = required(&w, "bot_id", 100)?;
        if !self.memory_enabled(owner, bot).await?
            || self.memory_settings(owner).await?["version"] != w["config_version"]
        {
            return Ok(false);
        }
        let ids: Vec<String> =
            serde_json::from_value(w["source_ids"].clone()).map_err(|_| CoreError::Internal)?;
        let kind = string(&w, "kind");
        let sources: Vec<Value> = if matches!(kind, "topic" | "topic-correction" | "migrate") {
            self.topic_batch(owner, bot, kind).await?
        } else if matches!(kind, "classes-v1" | "dedupe-v1") {
            self.cleanup_batch(owner, bot, kind).await?
        } else if kind == "message-deletion" {
            self.review_batch(owner, bot).await?
        } else {
            vals!(self,"SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,'content',m.content,'conversation',m.conversation_id,'time',m.created_at)
       FROM app.chat_visible m WHERE m.bot_id=$1 AND m.id=ANY($2) AND m.content<>'[已遗忘]' AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND NOT EXISTS(SELECT FROM app.message_deletion_jobs j WHERE j.completed_at IS NULL AND j.message_ids::jsonb ? m.id) ORDER BY m.seq",bot,&ids)
        };
        if sources.is_empty() || hash(&canonical(&json!(sources))) != w["source_hash"] {
            return Ok(false);
        }
        let ts = now();
        let correction = output["failed"] != true
            && kind == "topic"
            && output["topics"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|t| tokens(string(t, "body")) > 400);
        if correction {
            let mut settings = self.memory_settings(owner).await?;
            settings["correction"] =
                json!("上次主题正文超过 400 Token，请精简正文，或把无关内容拆成子主题。");
            let job = Work {
                id: id(),
                bot: bot.into(),
                kind: "topic-correction".into(),
                settings,
                organizer: w["organizer"].as_str().map(str::to_owned),
                input: json!(sources),
            };
            exec!(self,"INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,last_seq,created_at,organizer)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9)",&job.id,bot,&job.kind,ids,string(&w,"source_hash"),w["config_version"].as_i64(),w["last_seq"].as_i64(),ts,&job.organizer);
            self.dispatch_work(ports, job).await?;
            return Ok(false);
        }
        if output["failed"] == true {
            if w["organizer"].as_str().is_some() {
                let job = Work {
                    id: id(),
                    bot: bot.into(),
                    kind: kind.into(),
                    input: json!(sources),
                    organizer: None,
                    settings: self.memory_settings(owner).await?,
                };
                exec!(self,"INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,import_id,last_seq,created_at)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9)",&job.id,bot,kind,ids,string(&w,"source_hash"),w["config_version"].as_i64(),w["import_id"].as_str(),w["last_seq"].as_i64(),ts);
                self.submit_model(ports, job).await?;
            } else {
                self.memory_job_failed(bot, kind).await?;
            }
            return Ok(false);
        }
        if kind == "message-deletion" {
            self.review_result(owner, &sources[0], output).await?;
        } else if kind == "classes-v1" {
            self.reclassify(bot, &sources, output).await?;
        } else if kind == "dedupe-v1" {
            self.fold_pair(bot, &sources, output).await?;
        } else if kind == "migrate" {
            self.triage(bot, &sources, output).await?;
        } else if matches!(kind, "topic" | "topic-correction") {
            self.merge_topics(bot, &sources, output).await?;
        } else if kind == "episode" {
            let first = &sources[0];
            let last = &sources[sources.len() - 1];
            let conv = string(first, "conversation");
            let title = required(output, "title", 200)?;
            let summary = required(output, "summary", 12000)?;
            validate_content(title, summary)?;
            exec!(self,"INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
      VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT DO NOTHING",
       id(),bot,conv,string(first,"id"),string(last,"id"),first["time"].as_i64(),last["time"].as_i64(),title,summary,string(output,"openItems"),json!(ids).to_string(),tokens(summary) as i64,ts,clip(summary,200),output["detail"].to_string());
            exec!(
                self,
                "DELETE FROM app.conversation_topic_marks WHERE conversation_id=$1 AND input_seq<=$2",
                conv,
                last["seq"].as_i64()
            );
        } else {
            for item in output["items"].as_array().ok_or(CoreError::Invalid)? {
                if item["isPermissionGrant"] == true
                    || permission_memory(&format!(
                        "{}\n{}",
                        string(item, "title"),
                        string(item, "content")
                    ))
                {
                    continue;
                }
                let title = required(item, "title", 200)?;
                let content = required(item, "content", 10000)?;
                validate_content(title, content)?;
                let mut refs = Vec::new();
                let mut user_source = false;

                for source in item["sources"].as_array().ok_or(CoreError::Invalid)? {
                    let src = sources
                        .iter()
                        .find(|v| v["id"] == *source)
                        .ok_or(CoreError::Forbidden)?;
                    user_source |= src["role"] == "user";
                    refs.push(json!({"id":source,"hash":hash(src["content"].as_str().ok_or(CoreError::Invalid)?)}));
                }
                if refs.is_empty() {
                    return Err(CoreError::Invalid);
                }
                let (k, by, about) =
                    super::cleanup::classify(item, string(item, "kind"), user_source);
                let ident = id();
                let sensitivity = if restricted(title)
                    || restricted(content)
                    || matches!(
                        string(item, "category"),
                        "health" | "finance" | "credential" | "family"
                    )
                    || sources.iter().any(|v| v["sensitivity"] == "restricted")
                {
                    "restricted"
                } else {
                    "normal"
                };
                let added=exec!(self,"INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,sensitivity,asserted_by,about)
        SELECT app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$7,$8,$9,$10 WHERE NOT EXISTS(
          SELECT FROM app.assistant_memories WHERE bot_id=$2 AND (status='deleted' AND title=$4 OR status='active' AND kind=$3 AND content=$5))",&ident,bot,k,title,content,json!(refs).to_string(),ts,sensitivity,by,about);
                if added == 0 {
                    continue;
                }
                self.version_memory(&ident).await?;
            }
            if kind == "retain" {
                if let Some(import) = w["import_id"].as_str() {
                    exec!(
                        self,
                        "DELETE FROM app.assistant_memory_imports WHERE id=$1 AND to_seq<=$2",
                        import,
                        w["last_seq"].as_i64()
                    );
                    exec!(
                        self,
                        "UPDATE app.assistant_memory_imports SET from_seq=$2+1 WHERE id=$1",
                        import,
                        w["last_seq"].as_i64()
                    );
                } else {
                    exec!(
                        self,
                        "UPDATE app.assistant_memory_settings SET cursor_seq=greatest(cursor_seq,$2),cursor_offset=0 WHERE bot_id=$1",
                        bot,
                        w["last_seq"].as_i64()
                    );
                }
            }
        }
        if matches!(
            kind,
            "topic" | "topic-correction" | "dedupe-v1" | "message-deletion"
        ) {
            self.index_fresh_topics(owner, bot).await?;
        }
        exec!(
            self,
            "DELETE FROM app.assistant_memory_steps WHERE bot_id=$1 AND step IN ($2,'schedule')",
            bot,
            kind
        );
        exec!(
            self,
            "UPDATE app.assistant_memory_settings SET last_success=$2,last_error=NULL,next_attempt=$3 WHERE bot_id=$1",
            bot,
            ts,
            if kind == "topic" { ts + 60000 } else { 0 }
        );
        self.notify_on_commit("memory.due");
        Ok(true)
    }
}
