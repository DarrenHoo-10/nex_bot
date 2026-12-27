use super::*;
use read::SOURCES;

impl PgWrite {
    /// D07 Change::RevokeMessages, inside the revocation transaction.
    pub async fn memory_revoke_messages(&mut self, bot: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        self.check_internal()?;
        let key = format!("memory:{}", hash(&canonical(&json!([bot, ids]))));
        let messages = json!(ids).to_string();
        if self.batch_memory_review(&key, bot, &messages) {
            return Ok(());
        }
        exec!(
            self,
            "INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT DO NOTHING",
            key,
            bot,
            messages,
            now()
        );
        self.notify_on_commit("memory.due");
        Ok(())
    }
    pub(super) async fn review_batch(&mut self, owner: &str, bot: &str) -> Result<Vec<Value>> {
        self.review_sources(owner, bot, true).await
    }
    // Revalidation must not finish an unrelated deletion job while the
    // organizer is merely reading (or resubmitting) a previous assignment.
    pub(super) async fn review_sources(
        &mut self,
        owner: &str,
        bot: &str,
        advance: bool,
    ) -> Result<Vec<Value>> {
        let sql = format!(
            r#"WITH RECURSIVE {TOPIC_CTES},{SOURCES}, job AS (
           SELECT j.* FROM app.message_deletion_jobs j WHERE j.bot_id=$3 AND j.completed_at IS NULL AND j.next_attempt<=$4
             AND NOT EXISTS(SELECT FROM app.message x WHERE j.message_ids::jsonb ? x.id AND
              (EXISTS(SELECT FROM app.tasks k WHERE k.id=x.task_id AND k.ended_at IS NULL)
               OR EXISTS(SELECT FROM app.agent_topic_inputs i WHERE i.message_id=x.id AND i.status='pending')))
           ORDER BY j.next_attempt,j.created_at,j.id LIMIT 1 FOR UPDATE
        ), pending AS (
           SELECT j.id AS job,j.cursor,m.id,m.version,m.legacy_seq AS seq,m.title,m.content,m.refs_json::jsonb AS refs
           FROM job j JOIN app.assistant_memories m ON m.status='active' AND m.legacy_seq>j.cursor
           WHERE EXISTS(SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref WHERE j.message_ids::jsonb ? (ref->>'id'))
           AND m.bot_id=$3 AND {TOPIC_VISIBLE} ORDER BY m.legacy_seq LIMIT 1
        ), document AS (
           SELECT j.id AS job,j.document_cursor AS cursor,d.id,d.version,d.legacy_seq AS seq,d.title,c.content
           FROM job j JOIN app.memory_documents d ON d.status='active' AND d.legacy_seq>j.document_cursor
           JOIN app.memory_content c ON c.document_id=d.id JOIN app.tool_calls t ON t.id=d.source_json::jsonb->>'callId'
           WHERE d.owner_user_id=$1 AND d.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='documents')
             AND EXISTS(SELECT FROM app.message m WHERE m.bot_id=$3 AND m.task_id=t.task_id AND j.message_ids::jsonb ? m.id)
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.task_id)
             ORDER BY d.legacy_seq LIMIT 1
        ) SELECT coalesce(
         (SELECT to_jsonb(p)-'refs'||jsonb_build_object('type','memory','evidence',coalesce((
           SELECT jsonb_agg(jsonb_build_object('id',o.id,'hash',r->>'hash','content',left(o.content,1000)) ORDER BY o.id)
           FROM jsonb_array_elements(p.refs) r JOIN originals o ON o.id=r->>'id' AND o.bot_id=$3
           WHERE encode(sha256(convert_to(o.content,'UTF8')),'hex')=r->>'hash'),'[]')) FROM pending p),
         (SELECT to_jsonb(d)||jsonb_build_object('type','document') FROM document d),
         (SELECT jsonb_build_object('job',id,'type','done') FROM job))"#
        );
        let data: Option<Value> = val!(self, &sql, owner, false, bot, now());
        let Some(mut v) = data else { return Ok(vec![]) };
        if v["type"] == "done" {
            if !advance {
                return Ok(vec![]);
            }
            exec!(
                self,
                "UPDATE app.message_deletion_jobs SET completed_at=$2 WHERE id=$1",
                string(&v, "job"),
                now()
            );
            return Ok(vec![]);
        }
        for key in ["title", "content"] {
            let s = string(&v, key);
            v[key] = if validate_content("", s).is_ok() {
                json!(clip(s, 1500))
            } else {
                json!("[敏感信息]")
            };
        }
        if let Some(refs) = v["evidence"].as_array_mut() {
            refs.retain(|r| validate_content("", string(r, "content")).is_ok());
            refs.truncate(24);
        }
        Ok(vec![v])
    }
    pub(super) async fn review_result(
        &mut self,
        owner: &str,
        v: &Value,
        out: &Value,
    ) -> Result<()> {
        let key = string(v, "id");
        let doc = v["type"] == "document";
        let version = v["version"].as_i64().ok_or(CoreError::Conflict)?;
        match string(out, "action") {
            "retire" if doc => {
                // Both the id and the version come from the live review query.
                // Never accept a document locator from the answer.
                self.delete_authorized_document(owner, key, version).await?;
            }
            "retire" => self.retire_memories(&[key.to_owned()]).await?,
            "keep" if doc => {}
            "keep" => {
                // Keep the entire text, but never its deleted citations.
                // Re-evaluate all references here, not just the 24 excerpts
                // sent for review. Episode hashes use the archived body.
                let query=format!("WITH {SOURCES}
                 SELECT coalesce(jsonb_agg(r.ref ORDER BY r.ord),'[]')
                 FROM app.assistant_memories m CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) WITH ORDINALITY r(ref,ord)
                 LEFT JOIN app.assistant_topics t ON t.topic_id=m.id
                 WHERE m.id=$3 AND m.status='active' AND m.version=$4 AND
                  (EXISTS(SELECT FROM originals o WHERE o.id=r.ref->>'id' AND (m.bot_id=o.bot_id OR t.owner='user') AND encode(sha256(convert_to(o.content,'UTF8')),'hex')=r.ref->>'hash')
                   OR EXISTS(SELECT FROM episodes e WHERE 'episode:'||e.id=r.ref->>'id' AND (m.bot_id=e.bot_id OR t.owner='user') AND encode(sha256(convert_to(e.body,'UTF8')),'hex')=r.ref->>'hash'))");
                let refs: Value = val!(self, &query, owner, false, key, version);
                if refs.as_array().is_none_or(Vec::is_empty) {
                    self.retire_memories(&[key.to_owned()]).await?;
                } else {
                    if exec!(
                        self,
                        "UPDATE app.assistant_memories SET refs_json=$3,version=version+1,updated_at=$4 WHERE id=$1 AND version=$2 AND status='active'",
                        key,
                        version,
                        refs.to_string(),
                        now()
                    ) != 1
                    {
                        return Err(CoreError::Conflict);
                    }
                    self.version_memory(key).await?;
                    self.drop_refs(&[key.to_owned()], &[]).await?;
                }
            }
            "revise" if !doc => {
                let title = required(out, "title", 160)?;
                let body = required(out, "content", 12000)?;
                validate_content(title, body)?;
                let mut refs = Vec::new();
                for src in out["sources"].as_array().into_iter().flatten() {
                    let r = v["evidence"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|r| r["id"] == *src)
                        .ok_or_else(|| error("修订来源已变化"))?;
                    refs.push(json!({"id":src,"hash":r["hash"]}));
                }
                if refs.is_empty() {
                    return Err(error("修订缺少来源"));
                }
                if exec!(
                    self,
                    "UPDATE app.assistant_memories SET version=version+1,title=$3,content=$4,refs_json=$5,updated_at=$6,sensitivity=CASE WHEN $7 THEN 'restricted' ELSE sensitivity END WHERE id=$1 AND status='active' AND version=$2",
                    key,
                    version,
                    title,
                    body,
                    json!(refs).to_string(),
                    now(),
                    restricted(title) || restricted(body)
                ) != 1
                {
                    return Err(CoreError::Conflict);
                }
                self.version_memory(key).await?;
                self.drop_refs(&[key.to_owned()], &[]).await?;
                let parents: Vec<String> = vals!(
                    self,
                    "SELECT topic_id FROM app.assistant_topic_evidence WHERE memory_id=$1",
                    key
                );
                self.retire_memories(&parents).await?;
            }
            _ => return Err(error("删除复核结果无效")),
        }
        let field = if doc { "document_cursor" } else { "cursor" };
        if exec!(
            self,
            &format!(
                "UPDATE app.message_deletion_jobs SET {field}=$3,attempts=0,next_attempt=0 WHERE id=$1 AND {field}=$2 AND completed_at IS NULL"
            ),
            string(v, "job"),
            v["cursor"].as_i64(),
            v["seq"].as_i64()
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}
