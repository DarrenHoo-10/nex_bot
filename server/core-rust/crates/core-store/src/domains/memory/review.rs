use super::*;
use read::SOURCES;

// The same authorization and hash check is used for the model excerpts
// and for the full set retained by a keep decision. Never fall back from
// an episode identifier to a message with the same textual identifier.
const LIVE_REFS: &str = r#"
 FROM (
   SELECT ref, ord,
          ref->>'id' AS ref_id,
          ref->>'hash' AS ref_hash,
          ref->>'botId' AS ref_bot_id,
          starts_with(ref->>'id','episode:') AS is_ep,
          substr(ref->>'id',9) AS ep_id
   FROM jsonb_array_elements(m.refs_json::jsonb) WITH ORDINALITY r(ref,ord)
   OFFSET 0
 ) r
 CROSS JOIN LATERAL (
   SELECT x.id,x.bot_id,x.content FROM originals x
     WHERE NOT r.is_ep AND x.id=r.ref_id
   UNION ALL SELECT 'episode:'||e.id,e.bot_id,e.body FROM episodes e
     WHERE r.is_ep AND e.id=r.ep_id
 ) o
 WHERE (o.bot_id=m.bot_id OR t.owner='user')
   AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='bots' AND h.ids ? o.bot_id)
   AND (r.ref_bot_id IS NULL OR r.ref_bot_id=o.bot_id)
   AND encode(sha256(convert_to(o.content,'UTF8')),'hex')=r.ref_hash
"#;

// Keep the raw existence test separate from authorization. Missing consent,
// a denied topic or a disabled model can defer work but cannot finish it.
const UNSETTLED: &str = r#"EXISTS(
  SELECT FROM jsonb_array_elements_text(r.message_ids) a(id)
  JOIN app.message x ON x.wid=r.wid AND x.id=a.id WHERE
    EXISTS(SELECT FROM app.tasks k WHERE k.wid=x.wid AND k.id=x.task_id AND k.ended_at IS NULL)
    OR EXISTS(SELECT FROM app.agent_topic_inputs i WHERE i.wid=x.wid AND i.message_id=x.id AND i.status='pending'))"#;
const MEMORIES: &str = r#"
  FROM app.assistant_memories m
  LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id
  WHERE m.wid=r.wid AND m.bot_id=r.bot_id AND m.status='active' AND m.legacy_seq>r.cursor
    AND (NOT r.shared_only OR (m.kind='topic' AND t.owner='user'))
    AND EXISTS(SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref WHERE r.message_ids ? (ref->>'id'))"#;
const DOCUMENTS: &str = r#"
  FROM app.memory_documents d
  JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
  JOIN app.tool_calls t ON t.wid=d.wid AND t.id=d.source_json::jsonb->>'callId'
  LEFT JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.task_id
  WHERE d.wid=r.wid AND d.status='active'
    AND (d.legacy_seq>r.document_cursor OR d.legacy_seq=ANY(r.deferred_documents))
    AND NOT r.shared_only AND d.owner_user_id=$1 AND t.owner_user_id=$1 AND t.bot_id=r.bot_id
    AND d.workspace_id='personal' AND t.workspace_id=d.workspace_id AND (d.scope='workspace' OR d.bot_id=r.bot_id)
    AND EXISTS(SELECT FROM app.message m WHERE m.wid=t.wid AND m.bot_id=r.bot_id AND m.task_id=t.task_id AND r.message_ids ? m.id)
    AND (f.task_id IS NULL OR (f.ordinary_deletion AND EXISTS(
      SELECT FROM app.memory_document_reviews a WHERE a.wid=d.wid AND a.document_id=d.id
      AND a.task_id=t.task_id AND a.call_id=t.id AND NOT a.kept AND a.version=d.version AND a.content_hash=d.content_hash)))"#;

impl PgWrite {
    /// D07 Change::RevokeMessages, inside the revocation transaction.
    pub async fn memory_revoke_messages(&mut self, bot: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        self.check_internal()?;
        // D07 has expanded the task, topic and copies before this callback.
        // Persist exactly this bot's page, independently of the physical job
        // inserted later. A repeated delivery must not rewind either cursor.
        for page in ids.chunks(64) {
            let mut frozen = page.to_vec();
            frozen.sort_unstable();
            frozen.dedup();
            let key = hash(&canonical(&json!([bot, frozen])));
            exec!(
                self,
                "INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at)
                 VALUES(app.current_wid(),$1,$2,to_jsonb($3::text[]),$4)
                 ON CONFLICT (wid,id) DO NOTHING",
                key,
                bot,
                &frozen,
                now()
            );
        }
        self.notify_on_commit("memory.due");
        Ok(())
    }
    // Distribute at most eight source pages while the workflow lock is held.
    // A deleted source can no longer be updated. Deliver its shared work and
    // remove its original page in the same transaction.
    pub(super) async fn route_reviews(
        &mut self,
        owner: &str,
        bots: Option<&[String]>,
    ) -> Result<i64> {
        // An archived source can still own a local candidate. D06 rejects
        // UPDATEs of that bot, so record only the handoff until reactivation.
        const READY: &str = "FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
             LEFT JOIN app.memory_archived_routes a ON a.wid=r.wid AND a.review_id=r.id
             WHERE r.wid=app.current_wid() AND NOT r.routed AND b.owner_user_id=$1
               AND ($2::text[] IS NULL OR r.bot_id=ANY($2))
               AND (b.status<>'archived' OR a.review_id IS NULL)";
        if !val!(
            self,
            &format!("SELECT EXISTS(SELECT 1 {READY})"),
            owner,
            bots
        ) {
            return Ok(0);
        }
        let sql = format!(
            r#"WITH picked AS MATERIALIZED (
             SELECT r.id,b.status='archived' AS archived,a.review_id IS NOT NULL AS sent,
               b.status='deleted' OR (b.status='archived' AND NOT
                 ({UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES}) OR EXISTS(SELECT 1 {DOCUMENTS}))) AS retired
             {READY}
             ORDER BY r.created_at,r.id LIMIT 8 FOR UPDATE OF r
           ), opened AS (
             UPDATE app.memory_deletion_reviews r SET routed=true
             FROM picked p WHERE r.wid=app.current_wid() AND r.id=p.id AND NOT p.retired AND NOT p.archived RETURNING r.*
           ), archived AS (
             INSERT INTO app.memory_archived_routes(wid,review_id)
             SELECT app.current_wid(),id FROM picked WHERE archived AND NOT retired RETURNING wid,review_id
           ), closed AS (
             DELETE FROM app.memory_deletion_reviews r USING picked p
             WHERE r.wid=app.current_wid() AND r.id=p.id AND p.retired RETURNING r.*
           ), pages AS (
             SELECT * FROM opened UNION ALL SELECT * FROM closed
             UNION ALL SELECT r.* FROM archived a JOIN app.memory_deletion_reviews r ON r.wid=a.wid AND r.id=a.review_id
           ), refs AS MATERIALIZED (
             SELECT p.id,p.wid,p.bot_id,ref.id AS message_id
             FROM pages p JOIN picked k ON k.id=p.id AND NOT k.sent
             CROSS JOIN LATERAL jsonb_array_elements_text(p.message_ids) ref(id)
           ), recipients AS (
             SELECT DISTINCT r.id,m.bot_id
             FROM refs r JOIN app.assistant_topics t ON t.wid=r.wid AND t.owner='user'
             JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id AND m.bot_id=t.bot_id
             JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id AND b.owner_user_id=$1 AND b.status='active'
             CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) x
             WHERE m.wid=app.current_wid() AND m.bot_id<>r.bot_id AND m.kind='topic' AND m.status='active'
               AND x->>'id'=r.message_id
           ), distributed AS (
             INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at,cursor,routed,shared_only)
             SELECT p.wid,jsonb_build_array(p.id,d.bot_id)::text,d.bot_id,p.message_ids,p.created_at,p.cursor,true,true
             FROM pages p JOIN recipients d ON d.id=p.id ON CONFLICT (wid,id) DO NOTHING
           ) SELECT count(*) FROM picked"#
        );
        Ok(val!(self, &sql, owner, bots))
    }

    /// D06 calls before removing a deleted bot's review rows. False means
    /// another page is required. Never delete other owners' derived rows.
    pub async fn memory_route_bot_reviews(&mut self, owner: &str, bot: &str) -> Result<bool> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        if !val!(
            self,
            "SELECT EXISTS(SELECT FROM app.bots WHERE wid=app.current_wid()
            AND owner_user_id=$1 AND id=$2 AND status='deleted')",
            owner,
            bot
        ) {
            return Err(CoreError::Conflict);
        }
        self.route_reviews(owner, Some(&[bot.to_owned()])).await?;
        Ok(val!(
            self,
            "SELECT NOT EXISTS(SELECT FROM app.memory_deletion_reviews
            WHERE wid=app.current_wid() AND bot_id=$1 AND NOT routed)",
            bot
        ))
    }

    // No model, credentials or body payloads are needed for this bounded
    // maintenance pass. Scheduling a real decision still requires consent.
    pub(super) async fn sweep_reviews(&mut self, owner: &str, one: Option<&str>) -> Result<()> {
        if one.is_none()
            && !val!(
                self,
                "SELECT EXISTS(SELECT FROM app.memory_deletion_reviews
             WHERE wid=app.current_wid() AND routed AND check_at<=$1)",
                now()
            )
        {
            return Ok(());
        }
        let sql = format!(
            r#"WITH picked AS MATERIALIZED (
             SELECT r.*,b.status='deleted' AS retired FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.owner_user_id=$1
             WHERE r.wid=app.current_wid() AND r.routed
               AND (b.status<>'archived' OR NOT ({UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES}) OR EXISTS(SELECT 1 {DOCUMENTS})))
               AND (CASE WHEN $3::text IS NULL THEN r.check_at<=$2 ELSE r.id=$3 END)
             ORDER BY r.check_at,r.created_at,r.id LIMIT 8 FOR UPDATE OF r SKIP LOCKED
           ), inspected AS MATERIALIZED (
             SELECT r.id, r.retired OR NOT ({UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES})
                    OR EXISTS(SELECT 1 {DOCUMENTS})) AS finished FROM picked r
           ), cleared AS (
             DELETE FROM app.memory_deletion_reviews r USING inspected i
             WHERE r.wid=app.current_wid() AND r.id=i.id AND i.finished
           )
           UPDATE app.memory_deletion_reviews r SET check_at=$2+30000,
              next_attempt=CASE WHEN $3 IS NULL THEN r.next_attempt ELSE $2+30000 END
           FROM inspected i WHERE r.wid=app.current_wid() AND r.id=i.id AND NOT i.finished"#
        );
        exec!(self, &sql, owner, now(), one);
        Ok(())
    }
    pub(super) async fn review_batch(&mut self, owner: &str, bot: &str) -> Result<Vec<Value>> {
        self.route_reviews(owner, None).await?;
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
        let at = now();
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.memory_deletion_reviews
             WHERE wid=app.current_wid() AND bot_id=$1 AND routed AND next_attempt<=$2)",
            bot,
            at
        ) {
            return Ok(vec![]);
        }
        let sql = format!(
            r#"WITH RECURSIVE {TOPIC_CTES},{SOURCES}, job AS (
           SELECT r.* FROM app.memory_deletion_reviews r
           JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.owner_user_id=$1 AND b.status='active'
           WHERE r.wid=app.current_wid() AND r.bot_id=$3 AND r.routed AND r.next_attempt<=$4
             AND NOT {UNSETTLED}
           ORDER BY r.next_attempt,r.created_at,r.id LIMIT 1 FOR UPDATE OF r
        ), pending AS (
           SELECT r.id AS job,r.cursor,p.* FROM job r CROSS JOIN LATERAL (
             SELECT m.id,m.version,m.legacy_seq AS seq,m.title,m.content
             {MEMORIES} AND ({TOPIC_VISIBLE}) ORDER BY m.legacy_seq LIMIT 1
           ) p
        ), document AS (
           SELECT r.id AS job,r.document_cursor AS cursor,p.* FROM job r CROSS JOIN LATERAL (
             SELECT d.id,d.version,d.legacy_seq AS seq,d.title,c.content,
               t.id AS call,t.task_id AS task,d.content_hash AS digest,f.ordinary_deletion AS ordinary
             {DOCUMENTS}
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='documents' AND h.id=d.id)
                 OR (h.kind='tasks' AND h.id=t.task_id) OR (h.kind='bots' AND h.id=t.bot_id)
                 OR (h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id))
             ORDER BY d.legacy_seq LIMIT 1
           ) p
        ) SELECT coalesce(
         (SELECT to_jsonb(p)||jsonb_build_object('type','memory','evidence',coalesce((
           SELECT jsonb_agg(jsonb_build_object('id',o.id,'botId',o.bot_id,'hash',r.ref->>'hash','content',left(o.content,1000)) ORDER BY r.ord)
           {LIVE_REFS}),'[]')) FROM pending p
           JOIN app.assistant_memories m ON m.wid=app.current_wid() AND m.id=p.id
           LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id),
         (SELECT to_jsonb(d)||jsonb_build_object('type','document') FROM document d),
         (SELECT jsonb_build_object('job',id,'type','done') FROM job))"#
        );
        let data: Option<Value> = val!(self, &sql, owner, false, bot, at);
        let Some(mut v) = data else { return Ok(vec![]) };
        if v["type"] == "done" {
            if !advance {
                return Ok(vec![]);
            }
            self.sweep_reviews(owner, Some(string(&v, "job"))).await?;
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
                // Keep the identity referenced by the write receipt only.
                exec!(
                    self,
                    "DELETE FROM app.memory_document_reviews WHERE wid=app.current_wid() AND document_id=$1",
                    key
                );
                exec!(
                    self,
                    "DELETE FROM app.memory_document_versions WHERE wid=app.current_wid() AND document_id=$1",
                    key
                );
                exec!(
                    self,
                    "DELETE FROM app.memory_content WHERE wid=app.current_wid() AND document_id=$1",
                    key
                );
                exec!(self,"UPDATE app.memory_documents SET title='[已遗忘]',summary='',page_slug=NULL,book_id=NULL,
                    page_order=0,access_level='L3',storage_key='',source_json='{}',content_hash=encode(sha256(''::bytea),'hex')
                    WHERE wid=app.current_wid() AND id=$1 AND status='deleted'",key);
            }
            "retire" => self.retire_memories(&[key.to_owned()]).await?,
            "keep" if doc => {
                // Imported legacy jobs have no D07 task fence to override.
                // A normal receipt can confirm just the original document.
                if v["ordinary"] == true && exec!(self,"UPDATE app.memory_document_reviews a SET kept=true
                    FROM app.memory_documents d JOIN app.tool_calls t ON t.wid=d.wid AND t.id=d.source_json::jsonb->>'callId'
                    JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.task_id AND f.ordinary_deletion
                    WHERE a.wid=app.current_wid() AND a.wid=d.wid AND a.document_id=d.id AND d.owner_user_id=$1
                      AND d.id=$2 AND d.status='active' AND a.version=$3 AND d.version=$3
                      AND a.call_id=$4 AND t.id=$4 AND a.task_id=$5 AND t.task_id=$5
                      AND a.content_hash=$6 AND d.content_hash=$6 AND NOT a.kept",
                      owner,key,version,string(v,"call"),string(v,"task"),string(v,"digest")) != 1 {
                    return Err(CoreError::Conflict);
                }
            }
            "keep" => {
                // Keep the entire text, but never its deleted citations.
                // Re-evaluate all references here, not just the 24 excerpts
                // sent for review. Episode hashes use the archived body.
                let query=format!("WITH {SOURCES}
                 SELECT coalesce((SELECT jsonb_agg(r.ref ORDER BY r.ord) {LIVE_REFS}),'[]')
                 FROM app.assistant_memories m
                 LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id
                 WHERE m.wid=app.current_wid() AND m.id=$3 AND m.status='active' AND m.version=$4");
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
        let job = string(v, "job");
        let cursor = v["cursor"].as_i64().ok_or(CoreError::Conflict)?;
        let seq = v["seq"].as_i64().ok_or(CoreError::Conflict)?;
        // Never acknowledge skipped rows. Memory decisions remove the dead
        // references themselves, so we can leave the cursor before a denial.
        // Imported document keeps have no task fence and retain their source.
        // Track only skipped document positions, not their contents.
        let changed = if doc {
            let sql=format!("UPDATE app.memory_deletion_reviews r
               SET document_cursor=greatest(r.document_cursor,$4),
                   deferred_documents=CASE WHEN $4<=r.document_cursor THEN array_remove(r.deferred_documents,$4)
                     ELSE ARRAY(SELECT d.legacy_seq {DOCUMENTS} AND d.legacy_seq<$4) END,
                   attempts=0,next_attempt=0,check_at=0
               WHERE r.wid=app.current_wid() AND r.id=$2 AND r.document_cursor=$3");
            exec!(self, &sql, owner, job, cursor, seq)
        } else {
            let sql = format!(
                "UPDATE app.memory_deletion_reviews r
               SET cursor=CASE WHEN EXISTS(SELECT 1 {MEMORIES} AND m.legacy_seq<$3)
                         THEN r.cursor ELSE $3 END,attempts=0,next_attempt=0,check_at=0
               WHERE r.wid=app.current_wid() AND r.id=$1 AND r.cursor=$2"
            );
            exec!(self, &sql, job, cursor, seq)
        };
        if changed != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}
