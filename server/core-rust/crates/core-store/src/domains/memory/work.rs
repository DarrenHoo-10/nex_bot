use super::*;
pub type Ports = dyn MemoryPorts<PgRead, PgWrite>;

struct EpisodePage {
    conversation: String,
    request: String,
    scanned: i64,
    rows: Vec<Value>,
}

impl EpisodePage {
    // Neither the internal request id nor the cursor of rejected messages
    // belongs in the model's input.
    fn digest(&self) -> String {
        hash(&canonical(&json!([self.request, self.scanned, self.rows])))
    }
}
fn episode_fields(output: &Value) -> Result<(String, String)> {
    fn checked(v: &Value) -> Result<String> {
        let encoded = v.to_string();
        if encoded.len() > 16 * 1024 {
            return Err(CoreError::TooLarge);
        }
        validate_outbound(v)?;
        validate_content("", &encoded)?;
        // Object keys and values can themselves form a credential pair.
        fn pairs(v: &Value) -> Result<()> {
            match v {
                Value::Array(a) => a.iter().try_for_each(pairs),
                Value::Object(o) => o.iter().try_for_each(|(k, v)| {
                    if let Some(s) = v.as_str() {
                        validate_content("", &format!("{k}={s}"))?;
                    }
                    pairs(v)
                }),
                _ => Ok(()),
            }
        }
        pairs(v)?;
        Ok(encoded)
    }
    let items = match output.get("openItems") {
        None => "[]".to_owned(),
        Some(v)
            if v.as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)) =>
        {
            checked(v)?
        }
        _ => return Err(CoreError::Invalid),
    };
    let detail = match output.get("detail") {
        None => "{}".to_owned(),
        Some(v) if v.is_object() => checked(v)?,
        _ => return Err(CoreError::Invalid),
    };
    Ok((items, detail))
}

enum Scheduled {
    Done(bool),
    Dispatch(Box<Work>),
}

impl PgWrite {
    pub async fn memory_due(&mut self, owner: &str) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        // Maintenance only inspects identifiers. It must run even when
        // settings or model consent leave the dispatch list empty.
        self.route_reviews(owner, None).await?;
        if !self.batch_full() {
            self.sweep_reviews(owner, None).await?;
        }
        Ok(vals!(
            self,
            "SELECT s.bot_id FROM app.assistant_memory_settings s JOIN app.bots b ON b.wid=s.wid AND b.id=s.bot_id
    LEFT JOIN app.memory_schedule_cursor c ON c.wid=s.wid
    WHERE b.owner_user_id=$1 AND b.status='active' AND s.enabled=1 AND s.next_attempt<=$2
    AND EXISTS(SELECT FROM app.workspace_memory_settings WHERE enabled=1)
    AND NOT EXISTS(SELECT FROM app.memory_work w WHERE w.wid=s.wid AND w.bot_id=s.bot_id AND w.organizer IS NULL)
    AND s.bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots')
    ORDER BY (s.bot_id COLLATE \"C\" <= coalesce(c.after_bot,'')),s.bot_id COLLATE \"C\"
    LIMIT 16 FOR UPDATE OF s SKIP LOCKED",
            owner,
            now()
        ))
    }
    #[cfg(test)]
    pub async fn memory_schedule(&mut self, owner: &str, bot: &str, ports: &Ports) -> Result<bool> {
        self.schedule_window(owner, bot, ports, None).await
    }
    #[cfg(test)]
    pub(super) async fn schedule_window(
        &mut self,
        owner: &str,
        bot: &str,
        ports: &Ports,
        proposal: Option<&DedupeWindow>,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        self.schedule_item(owner, bot, ports, proposal).await?
    }

    async fn schedule_item(
        &mut self,
        owner: &str,
        bot: &str,
        ports: &Ports,
        proposal: Option<&DedupeWindow>,
    ) -> Result<Result<bool>> {
        self.begin_item().await?;
        if let Some(queue) = ports.organizer() {
            match self.check_organizer(owner, bot, queue).await {
                Ok(organizer::Progress::Waiting) => return self.end_item(Ok(false)).await,
                Ok(organizer::Progress::Model(job)) => {
                    return self.finish_dispatch(ports, *job).await;
                }
                Ok(organizer::Progress::Vacant) => {}
                Err(error) => return self.end_item(Err(error)).await,
            }
        }
        match self.prepare_window(owner, bot, proposal).await {
            Ok(Scheduled::Done(moved)) => self.end_item(Ok(moved)).await,
            Ok(Scheduled::Dispatch(job)) => self.finish_dispatch(ports, *job).await,
            Err(e) => self.end_item(Err(e)).await,
        }
    }
    async fn prepare_window(
        &mut self,
        owner: &str,
        bot: &str,
        proposal: Option<&DedupeWindow>,
    ) -> Result<Scheduled> {
        let settings = self.memory_settings(owner).await?;
        if settings["enabled"] != 1 {
            return Ok(Scheduled::Done(false));
        }
        let state:Option<(i64,i64)>=sqlx::query_as("SELECT cursor_seq,cursor_offset FROM app.assistant_memory_settings s WHERE bot_id=$1 AND bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots') AND enabled=1 AND next_attempt<=$2
          AND NOT EXISTS(SELECT FROM app.memory_work w WHERE w.bot_id=$1) FOR UPDATE SKIP LOCKED").bind(bot).bind(now()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((cursor, cursor_offset)) = state else {
            return Ok(Scheduled::Done(false));
        };
        let import:Option<(String,i64,i64,i64)>=sqlx::query_as(r#"SELECT id,from_seq,to_seq,"offset" FROM app.assistant_memory_imports WHERE bot_id=$1 ORDER BY legacy_seq LIMIT 1 FOR UPDATE"#)
            .bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let (start, end, offset) = import
            .as_ref()
            .map_or((cursor, i64::MAX, cursor_offset), |(_, from, to, pos)| {
                (from.saturating_sub(1), *to, *pos)
            });
        self.migration_start(bot).await?;
        let mut kind = "message-deletion";
        let mut episode = None;
        let mut rows = self.review_batch(owner, bot).await?;
        if rows.is_empty() {
            kind = "retain";
            let (input, skipped) = self
                .retain_sources(bot, start, end, offset, import.is_some(), &[])
                .await?;
            if let Some(seq) = skipped {
                self.advance_retention(bot, import.as_ref().map(|i| i.0.as_str()), seq, 0)
                    .await?;
                return Ok(Scheduled::Done(true));
            }
            rows = input;
        }
        if rows.is_empty() {
            if let Some((key, _, _, _)) = import.as_ref() {
                exec!(
                    self,
                    "DELETE FROM app.assistant_memory_imports WHERE id=$1",
                    key
                );
                return Ok(Scheduled::Done(true));
            }
            if let Some(batch) = self.cleanup_next(owner, bot, proposal).await? {
                (kind, rows) = batch;
            } else if proposal.is_some_and(DedupeWindow::advanced) {
                return Ok(Scheduled::Done(true));
            } else {
                (kind, rows) = self.next_topics(owner, bot).await?;
            }
            if rows.is_empty() {
                kind = "episode";
                if let Some(page) = self.episode_page(owner, bot).await? {
                    if page.rows.is_empty() {
                        self.advance_episode(&page.conversation, page.scanned)
                            .await?;
                        return Ok(Scheduled::Done(true));
                    }
                    episode = Some((page.scanned, page.digest()));
                    rows = page.rows;
                }
            }
        }
        if rows.is_empty() {
            exec!(
                self,
                "UPDATE app.assistant_memory_settings SET next_attempt=$2 WHERE bot_id=$1",
                bot,
                now() + 5000
            );
            return Ok(Scheduled::Done(false));
        }
        let ids: Vec<_> = rows.iter().map(|v| string(v, "id").to_owned()).collect();
        let last = rows
            .last()
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or(cursor);
        let input = json!(rows);
        let (last, digest) = episode.unwrap_or_else(|| (last, hash(&canonical(&input))));
        let organizer = match settings["organizerBotId"].as_str() {
            Some(target)
                if organizer::external_kind(kind)
                    && self.memory_organizer_available(owner, target).await? =>
            {
                Some(target.to_owned())
            }
            _ => None,
        };
        let job = Work {
            id: id(),
            bot: bot.into(),
            kind: kind.into(),
            organizer,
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
            digest,
            job.settings["version"].as_i64().unwrap_or_default(),
            import.as_ref().map(|v| &v.0),
            last,
            now(),job.organizer.as_deref()
        );
        Ok(Scheduled::Dispatch(Box::new(job)))
    }

    // The outer item owns the work row. Each submission has its own item
    // so a rejected inbox cannot leave input reservations, effects or notices
    // in the model fallback. A failed savepoint operation aborts the caller.
    async fn finish_dispatch(&mut self, ports: &Ports, mut job: Work) -> Result<Result<bool>> {
        if let Err(error) = validate_outbound(&job.input) {
            return self.end_item(Err(error)).await;
        }
        loop {
            self.begin_item().await?;
            let submitted = ports.submit(self, &job).await;
            let result = match self.end_item(submitted).await? {
                // Legacy inbox implementations use NotFound for definite rejection.
                // A D22 transport error never means TaskUndelivered.
                Err(CoreError::NotFound)
                    if job.organizer.is_some() && ports.organizer().is_none() =>
                {
                    job.organizer = None;
                    match sqlx::query("UPDATE app.memory_work SET organizer=NULL WHERE id=$1")
                        .bind(&job.id)
                        .execute(self.connection())
                        .await
                    {
                        Ok(_) => continue,
                        Err(error) => Err(db_error(error)),
                    }
                }
                Err(CoreError::UnknownEffect | CoreError::Timeout)
                    if job.organizer.is_none() || ports.organizer().is_none() =>
                {
                    sqlx::query("UPDATE app.memory_work SET uncertain=true WHERE id=$1")
                        .bind(&job.id)
                        .execute(self.connection())
                        .await
                        .map(|_| true)
                        .map_err(db_error)
                }
                Err(error) => {
                    // The inner item already counted a busy submission.
                    // Cancel its parent without charging the same wait twice.
                    let _ = self.end_item::<()>(Err(CoreError::Conflict)).await?;
                    return Ok(Err(error));
                }
                Ok(()) if job.organizer.is_some() && ports.organizer().is_some() => {
                    sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.memory_work WHERE bot_id=$1)")
                        .bind(&job.bot)
                        .fetch_one(self.connection())
                        .await
                        .map_err(db_error)
                }
                Ok(()) => Ok(true),
            };
            return self.end_item(result).await;
        }
    }
    async fn memory_job_failed(&mut self, bot: &str, step: &str) -> Result<()> {
        exec!(self,"INSERT INTO app.assistant_memory_steps(wid,bot_id,step,failures,next_at,error,updated_at)
    VALUES(app.current_wid(),$1,$2,1,$3::bigint+5000,'记忆整理失败',$3)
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
    /// Advance only through the candidates actually visited. A denied,
    /// unavailable or locked candidate remains eligible on the next lap.
    pub async fn memory_batch(
        &mut self,
        owner: &str,
        ports: &Ports,
        candidates: &[String],
        allowed: &[String],
        windows: &std::collections::HashMap<String, DedupeWindow>,
    ) -> Result<usize> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        let mut total = 0;
        let mut last = None;
        for bot in candidates {
            if self.batch_full() {
                break;
            }
            if allowed.contains(bot) {
                match self
                    .schedule_item(owner, bot, ports, windows.get(bot))
                    .await?
                {
                    Ok(queued) => total += usize::from(queued),
                    Err(_) => {
                        // Contention on the retry record must not roll back
                        // jobs already submitted for other bots.
                        self.begin_item().await?;
                        let deferred = self.memory_job_failed(bot, "schedule").await;
                        if self.end_item(deferred).await?.is_err() {
                            eprintln!("memory.due: retry record deferred");
                        }
                    }
                }
            }
            last = Some(bot);
        }
        if let Some(bot) = last {
            exec!(
                self,
                "INSERT INTO app.memory_schedule_cursor(wid,after_bot) VALUES(app.current_wid(),$1)
                ON CONFLICT(wid) DO UPDATE SET after_bot=excluded.after_bot
                WHERE memory_schedule_cursor.after_bot<>excluded.after_bot",
                bot
            );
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
        self.check_manager(owner)?;
        if exec!(
            self,
            "INSERT INTO app.memory_changes SELECT wid,gen_random_uuid(),'memory.late-receipt','memory',entity,version,$2 FROM app.memory_changes WHERE entity=$1 AND action='memory.closed-unknown' AND NOT EXISTS(SELECT FROM app.memory_changes WHERE entity=$1 AND action='memory.late-receipt') LIMIT 1",
            key,
            now()
        ) > 0
        {
            return Ok(false);
        }
        // A D22 request is settled only by its bound source callback or
        // terminal receipt, never by a generic model completion.
        if ports.organizer().is_some()
            && val!(
                self,
                "SELECT EXISTS(SELECT FROM app.memory_work WHERE id=$1 AND organizer IS NOT NULL)",
                key
            )
        {
            return Ok(false);
        }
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
        let Some(current) = self.current_work(owner, &w).await? else {
            return Ok(false);
        };
        let kind = current.kind.as_str();
        let ts = now();
        let correction =
            output["failed"] != true && kind == "topic" && super::topics::oversized_topic(output);
        if correction || output["failed"] == true {
            if !correction && !w["organizer"].is_string() {
                self.memory_job_failed(bot, kind).await?;
                return Ok(false);
            }
            let mut settings = current.settings;
            if correction {
                settings["correction"] =
                    json!("上次主题正文超过 400 Token，请精简正文，或把无关内容拆成子主题。");
            }
            let job = Work {
                id: id(),
                bot: bot.into(),
                kind: if correction {
                    "topic-correction".into()
                } else {
                    kind.into()
                },
                organizer: if correction {
                    w["organizer"].as_str().map(str::to_owned)
                } else {
                    None
                },
                input: current.input,
                settings,
            };
            let ids: Vec<String> =
                serde_json::from_value(w["source_ids"].clone()).map_err(|_| CoreError::Internal)?;
            // The original receipt is settled before this savepoint. Only
            // the attempted replacement can roll back on definite failure.
            self.begin_item().await?;
            let inserted:Result<()>=async{
                exec!(self,"INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,import_id,last_seq,created_at,organizer)
                  VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",&job.id,bot,&job.kind,&ids,string(&w,"source_hash"),w["config_version"].as_i64(),w["import_id"].as_str(),w["last_seq"].as_i64(),ts,&job.organizer);
                Ok(())
            }.await;
            let dispatched = match inserted {
                Ok(()) => self.finish_dispatch(ports, job).await?,
                Err(error) => self.end_item(Err(error)).await?,
            };
            if dispatched.is_err() {
                self.memory_job_failed(bot, kind).await?;
            }
            return Ok(false);
        }
        self.apply_memory_answer(owner, &w, &current, output)
            .await?;
        Ok(true)
    }

    /// Rebuild exactly the authorized input. Neither the queue nor a receipt
    /// supplies content, settings, or authority to read an additional row.
    pub(super) async fn current_work(&mut self, owner: &str, w: &Value) -> Result<Option<Work>> {
        let bot = required(w, "bot_id", 100)?;
        let settings = self.memory_settings(owner).await?;
        if settings["enabled"] != 1 || settings["version"] != w["config_version"]
            || w["organizer"].is_string() && settings["organizerBotId"] != w["organizer"]
            || !val!(self, "SELECT EXISTS(SELECT FROM app.assistant_memory_settings a
                JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id
                WHERE a.wid=app.current_wid() AND a.enabled=1 AND b.id=$1 AND b.status='active' AND b.owner_user_id=$2
                AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id IN ($1,$3)))",
                bot,owner,w["organizer"].as_str())
        {
            return Ok(None);
        }
        let ids: Vec<String> =
            serde_json::from_value(w["source_ids"].clone()).map_err(|_| CoreError::Internal)?;
        let kind = string(w, "kind");
        let mut episode_digest = None;
        let sources: Vec<Value> = if matches!(kind, "topic" | "topic-correction" | "migrate") {
            self.topic_batch(owner, bot, kind).await?
        } else if matches!(kind, "classes-v1" | "dedupe-v1") {
            self.cleanup_batch(owner, bot, kind, &ids).await?
        } else if kind == "message-deletion" {
            self.review_sources(owner, bot, false).await?
        } else if kind == "retain" {
            let state: Option<(i64, i64, i64)> = if let Some(key) = w["import_id"].as_str() {
                sqlx::query_as(r#"SELECT from_seq-1,to_seq,"offset" FROM app.assistant_memory_imports WHERE id=$1 AND bot_id=$2"#).bind(key).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?
            } else {
                sqlx::query_as("SELECT cursor_seq,9223372036854775807::bigint,cursor_offset FROM app.assistant_memory_settings WHERE bot_id=$1").bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?
            };
            let Some((start, end, offset)) = state else {
                return Ok(None);
            };
            self.retain_sources(bot, start, end, offset, w["import_id"].is_string(), &ids)
                .await?
                .0
        } else if kind == "episode" {
            let Some(page) = self.episode_page(owner, bot).await? else {
                return Ok(None);
            };
            if w["last_seq"].as_i64() != Some(page.scanned) {
                return Ok(None);
            }
            episode_digest = Some(page.digest());
            page.rows
        } else {
            return Err(CoreError::Internal);
        };
        if sources.is_empty()
            || !sources
                .iter()
                .map(|s| string(s, "id"))
                .eq(ids.iter().map(String::as_str))
        {
            return Ok(None);
        }
        let input = Value::Array(sources);
        let digest = episode_digest.unwrap_or_else(|| hash(&canonical(&input)));
        if digest != w["source_hash"] || validate_outbound(&input).is_err() {
            return Ok(None);
        }
        Ok(Some(Work {
            id: required(w, "id", 128)?.to_owned(),
            bot: bot.into(),
            kind: kind.into(),
            organizer: w["organizer"].as_str().map(str::to_owned),
            settings,
            input,
        }))
    }

    /// Business validation and writes only. No scheduling, replacement
    /// requests, or receipt control fields are accepted on this path.
    pub(super) async fn apply_memory_answer(
        &mut self,
        owner: &str,
        w: &Value,
        job: &Work,
        output: &Value,
    ) -> Result<()> {
        let bot = job.bot.as_str();
        let kind = job.kind.as_str();
        let sources = job
            .input
            .as_array()
            .filter(|s| !s.is_empty())
            .ok_or(CoreError::Internal)?;
        let ts = now();
        if kind == "message-deletion" {
            self.review_result(owner, &sources[0], output).await?;
        } else if kind == "classes-v1" {
            self.reclassify(bot, sources, output).await?;
        } else if kind == "dedupe-v1" {
            self.fold_pair(bot, sources, output).await?;
        } else if kind == "migrate" {
            self.triage(bot, sources, output).await?;
        } else if matches!(kind, "topic" | "topic-correction") {
            self.merge_topics(bot, sources, output).await?;
        } else if kind == "episode" {
            let first = &sources[0];
            let last = &sources[sources.len() - 1];
            let conv = string(first, "conversation");
            let title = required(output, "title", 200)?;
            let summary = required(output, "summary", 12000)?;
            validate_content(title, summary)?;
            let (open_items, detail) = episode_fields(output)?;
            exec!(self,"INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
      VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT DO NOTHING",
       id(),bot,conv,string(first,"id"),string(last,"id"),first["time"].as_i64(),last["time"].as_i64(),title,summary,open_items,w["source_ids"].to_string(),tokens(summary) as i64,ts,clip(summary,200),detail);
            let scanned = w["last_seq"]
                .as_i64()
                .or_else(|| last["seq"].as_i64())
                .ok_or(CoreError::Internal)?;
            self.advance_episode(conv, scanned).await?;
        } else {
            let items = output["items"]
                .as_array()
                .filter(|items| items.len() <= 30)
                .ok_or(CoreError::Invalid)?;
            for item in items {
                if item["isPermissionGrant"] == true
                    || permission_memory(&format!(
                        "{}\n{}",
                        string(item, "title"),
                        string(item, "content")
                    ))
                {
                    continue;
                }
                let title = required(item, "title", 120)?;
                let content = required(item, "content", 4000)?;
                validate_content(title, content)?;
                let mut refs = Vec::new();
                let mut user_source = false;

                let references = item["sources"]
                    .as_array()
                    .filter(|v| v.len() <= sources.len())
                    .ok_or(CoreError::Invalid)?;
                let mut seen = std::collections::HashSet::new();
                for source in references {
                    if !seen.insert(source.as_str().ok_or(CoreError::Invalid)?) {
                        continue;
                    }

                    let src = sources
                        .iter()
                        .find(|v| v["id"] == *source)
                        .ok_or(CoreError::Forbidden)?;
                    user_source |= src["role"] == "user";
                    refs.push(json!({"id":source,"hash":src["sourceHash"]}));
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
                let last = sources.last().ok_or(CoreError::Invalid)?;
                let offset = last["nextOffset"].as_i64().unwrap_or_default();
                let seq = last["seq"].as_i64().ok_or(CoreError::Invalid)?;
                self.advance_retention(bot, w["import_id"].as_str(), seq, offset)
                    .await?;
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
        Ok(())
    }
}

impl PgWrite {
    /// Explicit archive request, independent of the next user input. A retry
    /// while a page is being processed must not move either bound.
    pub async fn request_memory_archive(
        &mut self,
        owner: &str,
        bot: &str,
        conversation: &str,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        if !self.memory_enabled(owner, bot).await? {
            return Ok(false);
        }
        let inserted = exec!(self,"INSERT INTO app.memory_episode_requests(wid,conversation_id,through_seq,created_at)
          SELECT c.wid,c.id,max(m.seq),$4 FROM app.conversations c JOIN app.chat_visible m
            ON m.conversation_id=c.id AND m.bot_id=c.bot_id AND m.owner_user_id=c.owner_user_id
          WHERE c.wid=app.current_wid() AND c.owner_user_id=$1 AND c.bot_id=$2 AND c.id=$3 AND c.status='open'
            AND NOT app.chat_group_execution(c.id)
            AND NOT EXISTS(SELECT FROM app.memory_blocked b WHERE b.kind='bots' AND b.id=c.bot_id)
          GROUP BY c.wid,c.id HAVING max(m.seq)>0 ON CONFLICT DO NOTHING",owner,bot,conversation,now())>0;
        if inserted {
            self.notify_on_commit("memory.due");
        }
        Ok(inserted)
    }

    // Rebuild the same authorized page at completion. The digest includes
    // the request identity, so a replacement with identical text is distinct.
    async fn episode_page(&mut self, owner: &str, bot: &str) -> Result<Option<EpisodePage>> {
        let Some((conv,after,through,request)):Option<(String,i64,i64,String)>=sqlx::query_as(
            "SELECT a.conversation_id,a.scan_seq,a.through_seq,a.request_id::text
             FROM app.memory_episode_requests a JOIN app.conversations c ON c.wid=a.wid AND c.id=a.conversation_id
             WHERE a.wid=app.current_wid() AND c.owner_user_id=$1 AND c.bot_id=$2 AND c.status='open'
               AND NOT app.chat_group_execution(c.id)
             ORDER BY a.created_at,a.conversation_id LIMIT 1").bind(owner).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)? else {return Ok(None)};
        let mut rows:Vec<Value>=vals!(self,"SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,
              'content',m.content,'conversation',m.conversation_id,'time',m.created_at)
            FROM app.chat_visible m WHERE m.owner_user_id=$1 AND m.bot_id=$2 AND m.conversation_id=$3
              AND m.seq>$4 AND m.seq<=$5 AND m.content NOT IN ('[已遗忘]','[已替换]')
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets z WHERE z.kind='tasks' AND z.target_id=m.task_id)
              AND NOT EXISTS(SELECT FROM app.topic_delegations d WHERE d.wid=app.current_wid() AND d.task_id=m.task_id
                AND (m.role='peer' OR (m.role='assistant' AND m.created_at>=d.created_at)))
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='messages' AND h.id=m.id)
              AND NOT EXISTS(SELECT FROM app.memory_pending_reviews j WHERE j.message_ids::jsonb ? m.id)
            ORDER BY m.seq LIMIT 128",owner,bot,&conv,after,through);
        let scanned = if rows.len() == 128 {
            rows[127]["seq"].as_i64().ok_or(CoreError::Internal)?
        } else {
            through
        };
        rows.retain(|v| validate_outbound(v).is_ok());
        Ok(Some(EpisodePage {
            conversation: conv,
            request,
            scanned,
            rows,
        }))
    }

    async fn advance_episode(&mut self, conversation: &str, seq: i64) -> Result<()> {
        exec!(
            self,
            "DELETE FROM app.memory_episode_requests WHERE wid=app.current_wid() AND conversation_id=$1 AND through_seq<=$2",
            conversation,
            seq
        );
        exec!(
            self,
            "UPDATE app.memory_episode_requests SET scan_seq=$2 WHERE wid=app.current_wid() AND conversation_id=$1 AND scan_seq<$2",
            conversation,
            seq
        );
        Ok(())
    }

    async fn advance_retention(
        &mut self,
        bot: &str,
        import: Option<&str>,
        seq: i64,
        offset: i64,
    ) -> Result<()> {
        if let Some(import) = import {
            if offset == 0 {
                exec!(
                    self,
                    "DELETE FROM app.assistant_memory_imports WHERE id=$1 AND to_seq<=$2",
                    import,
                    seq
                );
            }
            exec!(
                self,
                r#"UPDATE app.assistant_memory_imports SET from_seq=$2,"offset"=$3 WHERE id=$1"#,
                import,
                seq.saturating_add(1),
                offset
            );
        } else {
            exec!(
                self,
                "UPDATE app.assistant_memory_settings SET cursor_seq=$2,cursor_offset=$3 WHERE bot_id=$1",
                bot,
                seq,
                offset
            );
        }
        Ok(())
    }

    /// Legacy offsets count UTF-16 code units. Always hash the complete
    /// source and reconstruct the same fragment when a receipt arrives.
    pub(super) async fn retain_sources(
        &mut self,
        bot: &str,
        cursor: i64,
        end: i64,
        offset: i64,
        import: bool,
        ids: &[String],
    ) -> Result<(Vec<Value>, Option<i64>)> {
        let first = if offset > 0 {
            cursor
        } else {
            cursor.saturating_add(1)
        };
        let mut rows:Vec<Value>=vals!(self,"SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,'content',m.content,'conversation',m.conversation_id,'time',m.created_at)
            FROM app.chat_visible m WHERE m.bot_id=$1 AND m.seq>=$2 AND m.seq<=$3 AND m.role IN ('user','assistant','peer')
             AND (cardinality($5::text[])=0 OR m.id=ANY($5))
             AND m.content<>'[已遗忘]' AND NOT EXISTS(SELECT FROM app.memory_pending_targets z WHERE z.kind='tasks' AND z.target_id=m.task_id) AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND ($4 OR m.source_key NOT LIKE 'stock-history:%')
             AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id)
             AND NOT EXISTS(SELECT FROM app.topic_delegations d WHERE d.task_id=m.task_id AND (m.role='peer' OR (m.role='assistant' AND m.created_at>=d.created_at)))
             ORDER BY m.seq LIMIT 20",bot,first,end,import,ids);
        let mut remaining = 12_000usize;
        let mut batch = Vec::new();
        let mut skipped = None;
        for mut src in rows.drain(..) {
            let start = if src["seq"] == cursor {
                offset.max(0) as usize
            } else {
                0
            };
            let text = string(&src, "content");
            if validate_outbound(&src).is_err() {
                skipped = src["seq"].as_i64();
                continue;
            }
            let units = text.encode_utf16().collect::<Vec<_>>();
            if start > units.len() {
                return Err(error("记忆分片位置已失效"));
            }
            let mut until = units.len().min(start + (remaining * 2 / 3).max(1));
            if until < units.len() && (0xdc00..=0xdfff).contains(&units[until]) {
                until -= 1;
            }
            let fragment = String::from_utf16_lossy(&units[start..until]);
            let next = if until < units.len() { until } else { 0 };
            remaining = remaining.saturating_sub(tokens(&fragment));
            src["sourceHash"] = json!(hash(text));
            src["nextOffset"] = json!(next);
            src["content"] = json!(fragment);
            batch.push(src);
            if next > 0 || remaining < 256 {
                break;
            }
        }
        // Only an entirely rejected page may advance without an external
        // receipt. Mixed pages advance through the last acknowledged source.
        if !batch.is_empty() || !ids.is_empty() {
            skipped = None;
        }
        Ok((batch, skipped))
    }
}
