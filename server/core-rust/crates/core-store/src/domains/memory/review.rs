use super::*;
use read::SOURCES;
mod sources;
pub(super) use sources::private_grant;

// The same authorization and hash check is used for the model excerpts
// and for the full set retained by a keep decision. Never fall back from
// an episode identifier to a message with the same textual identifier.
const LIVE_REFS: &str = r#"
 FROM app.assistant_memory_refs r
 CROSS JOIN LATERAL (
   SELECT x.id,x.bot_id,x.content FROM originals x
     WHERE NOT starts_with(r.ref_id,'episode:') AND x.id=r.ref_id AND x.content_hash=r.ref_hash
   UNION ALL SELECT 'episode:'||e.id,e.bot_id,e.body FROM episodes e
     WHERE starts_with(r.ref_id,'episode:') AND e.id=substr(r.ref_id,9) AND e.content_hash=r.ref_hash
 ) o
 WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL
   AND (o.bot_id=m.bot_id OR t.owner='user')
   AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='bots' AND h.ids ? o.bot_id)
   AND (r.ref_bot_id IS NULL OR r.ref_bot_id=o.bot_id)
"#;

// Keep the raw existence test separate from authorization. Missing consent,
// a denied topic or a disabled model can defer work but cannot finish it.
const UNSETTLED: &str = r#"EXISTS(
  SELECT FROM jsonb_array_elements_text(r.message_ids) a(id)
  JOIN app.message x ON x.wid=r.wid AND x.id=a.id WHERE
    EXISTS(SELECT FROM app.tasks k WHERE k.wid=x.wid AND k.id=x.task_id AND k.ended_at IS NULL)
    OR EXISTS(SELECT FROM app.agent_topic_inputs i WHERE i.wid=x.wid AND i.message_id=x.id AND i.status='pending'))"#;
const MEMORIES: &str = r#"
  FROM (
    SELECT DISTINCT x.memory_id FROM jsonb_array_elements_text(r.message_ids) a(id)
    JOIN app.assistant_memory_refs x ON x.wid=r.wid AND x.history_version IS NULL AND x.ref_id=a.id AND r.message_ids ? x.ref_id
  ) hits JOIN app.assistant_memories m ON m.wid=r.wid AND m.id=hits.memory_id
  LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id
  WHERE m.wid=r.wid AND m.bot_id=r.bot_id AND m.status='active' AND m.legacy_seq>r.cursor
    AND (NOT r.shared_only OR (m.kind='topic' AND t.owner='user'))"#;
const DOCUMENTS: &str = r#"
  FROM app.memory_documents d
  JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
  JOIN app.tool_calls t ON t.wid=d.wid AND t.id=d.source_json::jsonb->>'callId'
  LEFT JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.task_id
  WHERE d.wid=r.wid AND d.status='active'
    AND (d.legacy_seq>r.document_cursor OR d.legacy_seq=ANY(r.deferred_documents))
    AND NOT r.shared_only AND d.owner_user_id=$1 AND t.owner_user_id=$1 AND t.bot_id=r.bot_id
    AND d.workspace_id='personal' AND t.workspace_id=d.workspace_id AND (d.scope='workspace' OR d.bot_id=r.bot_id)
    AND EXISTS(SELECT FROM jsonb_array_elements_text(r.message_ids) a(id)
      JOIN app.message m ON m.wid=r.wid AND m.id=a.id WHERE m.bot_id=r.bot_id AND m.task_id=t.task_id AND r.message_ids ? m.id)
    AND (f.task_id IS NULL OR (f.ordinary_deletion AND EXISTS(
      SELECT FROM app.memory_document_reviews a WHERE a.wid=d.wid AND a.document_id=d.id
      AND a.task_id=t.task_id AND a.call_id=t.id AND NOT a.kept AND a.version=d.version AND a.content_hash=d.content_hash)))"#;

impl PgWrite {
    /// D07 Change::RevokeMessages, inside the revocation transaction.
    pub async fn memory_revoke_messages(&mut self, bot: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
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
    // Distribute at most eight source pages per transaction.
    // A deleted source can no longer be updated. Deliver its shared work and
    // remove its original page in the same transaction.
    pub(super) async fn route_reviews(
        &mut self,
        owner: &str,
        bots: Option<&[String]>,
    ) -> Result<i64> {
        let ids = self.route_candidates(owner, bots).await?;
        self.route_selected(owner, &ids).await
    }

    async fn route_selected(&mut self, owner: &str, ids: &[String]) -> Result<i64> {
        if ids.is_empty() {
            return Ok(0);
        }
        // An archived source can still own a local candidate. D06 rejects
        // UPDATEs of that bot, so record only the handoff until reactivation.
        let sql = format!(
            r#"WITH picked AS MATERIALIZED (
             SELECT r.id,b.status='archived' AS archived,a.review_id IS NOT NULL AS sent,
               b.status='deleted' OR (b.status='archived' AND NOT
                 ({UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES}) OR EXISTS(SELECT 1 {DOCUMENTS}))) AS retired
             FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
             LEFT JOIN app.memory_archived_routes a ON a.wid=r.wid AND a.review_id=r.id
             WHERE r.wid=app.current_wid() AND r.id=ANY($2) AND NOT r.routed AND b.owner_user_id=$1
               AND (b.status<>'archived' OR a.review_id IS NULL)
           ), opened AS (
             UPDATE app.memory_deletion_reviews r SET routed=true
             FROM picked p WHERE r.wid=app.current_wid() AND r.id=p.id AND NOT r.routed AND NOT p.retired AND NOT p.archived RETURNING r.*
           ), archived AS (
             INSERT INTO app.memory_archived_routes(wid,review_id)
             SELECT app.current_wid(),id FROM picked WHERE archived AND NOT retired ON CONFLICT DO NOTHING RETURNING wid,review_id
           ), closed AS (
             DELETE FROM app.memory_deletion_reviews r USING picked p
             WHERE r.wid=app.current_wid() AND r.id=p.id AND NOT r.routed AND p.retired RETURNING r.*
           ), pages AS (
             SELECT * FROM opened UNION ALL SELECT * FROM closed
             UNION ALL SELECT r.* FROM archived a JOIN app.memory_deletion_reviews r ON r.wid=a.wid AND r.id=a.review_id
           ), refs AS MATERIALIZED (
             SELECT p.id,p.wid,p.bot_id,ref.id AS message_id
             FROM pages p JOIN picked k ON k.id=p.id AND NOT k.sent
             CROSS JOIN LATERAL jsonb_array_elements_text(p.message_ids) ref(id)
           ), recipients AS (
             SELECT DISTINCT r.id,m.bot_id
             FROM refs r JOIN app.assistant_memory_refs x
               ON x.wid=r.wid AND x.ref_id=r.message_id AND x.history_version IS NULL
             JOIN app.assistant_topics t ON t.wid=x.wid AND t.topic_id=x.memory_id AND t.owner='user'
             JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id AND m.bot_id=t.bot_id
             JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id AND b.owner_user_id=$1 AND b.status='active'
             WHERE m.wid=app.current_wid() AND m.bot_id<>r.bot_id AND m.kind='topic' AND m.status='active'
           ), distributed AS (
             INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at,cursor,routed,shared_only)
             SELECT p.wid,jsonb_build_array(p.id,d.bot_id)::text,d.bot_id,p.message_ids,p.created_at,p.cursor,true,true
             FROM pages p JOIN recipients d ON d.id=p.id ON CONFLICT (wid,id) DO NOTHING
           ) SELECT count(*) FROM picked"#
        );
        Ok(val!(self, &sql, owner, ids))
    }

    /// D06 calls before removing a deleted bot's review rows. False means
    /// another page is required. Never delete other owners' derived rows.
    pub async fn memory_route_bot_reviews(&mut self, owner: &str, bot: &str) -> Result<bool> {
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

    pub async fn maintain_reviews(&mut self, owner: &str, plan: &ReviewMaintenance) -> Result<()> {
        self.check_manager(owner)?;
        if plan.wid != self.context().wid() {
            return Err(CoreError::Forbidden);
        }
        self.route_selected(owner, &plan.routes).await?;
        if !self.batch_full() && !plan.sweeps.is_empty() {
            self.sweep_selected(owner, &plan.sweeps, false).await?;
        }
        Ok(())
    }

    pub(super) async fn sweep_reviews(&mut self, owner: &str, one: Option<&str>) -> Result<()> {
        if let Some(id) = one {
            self.sweep_selected(owner, &[id.to_owned()], true).await
        } else {
            let ids = self.sweep_candidates(owner).await?;
            if !ids.is_empty() {
                self.sweep_selected(owner, &ids, false).await?;
            }
            Ok(())
        }
    }

    async fn sweep_selected(&mut self, owner: &str, ids: &[String], defer: bool) -> Result<()> {
        // A receipt can advance either cursor while maintenance is waiting.
        // Compare the actual row, including deferred documents, on both paths.
        let sql = format!(
            r#"WITH inspected AS MATERIALIZED (
             SELECT r.*, b.status='archived' AS archived,b.status='deleted' OR NOT (
               {UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES}) OR EXISTS(SELECT 1 {DOCUMENTS})) AS finished
             FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.owner_user_id=$1
             WHERE r.wid=app.current_wid() AND r.routed AND r.id=ANY($3) AND CASE WHEN $4 THEN r.next_attempt<=$2 ELSE r.check_at<=$2 END
           ), cleared AS (
             DELETE FROM app.memory_deletion_reviews r USING inspected i
             WHERE r.wid=i.wid AND r.id=i.id AND r.routed AND i.finished
               AND r.cursor=i.cursor AND r.document_cursor=i.document_cursor
               AND r.deferred_documents=i.deferred_documents AND r.message_ids=i.message_ids
               AND r.next_attempt=i.next_attempt AND r.check_at=i.check_at
           )
           UPDATE app.memory_deletion_reviews r SET check_at=$2+30000,
              next_attempt=CASE WHEN $4 THEN $2+30000 ELSE r.next_attempt END
           FROM inspected i WHERE r.wid=i.wid AND r.id=i.id AND r.routed AND NOT i.finished AND NOT i.archived
               AND r.cursor=i.cursor AND r.document_cursor=i.document_cursor
               AND r.deferred_documents=i.deferred_documents AND r.message_ids=i.message_ids
               AND r.next_attempt=i.next_attempt AND r.check_at=i.check_at"#
        );
        exec!(self, &sql, owner, now(), ids, defer);
        Ok(())
    }
    #[cfg(test)]
    pub(super) async fn review_batch(&mut self, owner: &str, bot: &str) -> Result<Vec<Value>> {
        self.route_reviews(owner, None).await?;
        let (items, empty) = self.review_sources(owner, bot, None).await?;
        if let Some(job) = empty {
            self.sweep_reviews(owner, Some(&job)).await?;
        }
        Ok(items)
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
            "retire" => self.retire_reviewed_memory(key, version).await?,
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
                let query=format!("WITH {SOURCES}, chosen AS MATERIALIZED (
                    SELECT wid,id,bot_id,refs_json::jsonb AS refs FROM app.assistant_memories
                    WHERE wid=app.current_wid() AND id=$3 AND status='active' AND version=$4)
                 SELECT coalesce((SELECT jsonb_agg(m.refs->((r.ord-1)::int) ORDER BY r.ord) {LIVE_REFS}),'[]')
                 FROM chosen m
                 LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id");
                let refs: Value = val!(self, &query, owner, false, key, version);
                if refs.as_array().is_none_or(Vec::is_empty) {
                    self.retire_reviewed_memory(key, version).await?;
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

pub struct ReviewMaintenance {
    wid: Uuid,
    routes: Vec<String>,
    sweeps: Vec<String>,
}
impl<M: Send> PgTx<M> {
    async fn route_candidates(
        &mut self,
        owner: &str,
        bots: Option<&[String]>,
    ) -> Result<Vec<String>> {
        const READY: &str = "FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
             LEFT JOIN app.memory_archived_routes a ON a.wid=r.wid AND a.review_id=r.id
             WHERE r.wid=app.current_wid() AND NOT r.routed AND b.owner_user_id=$1
               AND ($2::text[] IS NULL OR r.bot_id=ANY($2))
               AND (b.status<>'archived' OR a.review_id IS NULL)";
        Ok(vals!(
            self,
            &format!("SELECT r.id {READY} ORDER BY r.created_at,r.id LIMIT 8"),
            owner,
            bots
        ))
    }

    async fn sweep_candidates(&mut self, owner: &str) -> Result<Vec<String>> {
        let sql=format!("SELECT r.id FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.owner_user_id=$1
             WHERE r.wid=app.current_wid() AND r.routed AND r.check_at<=$2
               AND (b.status<>'archived' OR NOT ({UNSETTLED} OR EXISTS(SELECT 1 {MEMORIES}) OR EXISTS(SELECT 1 {DOCUMENTS})))
             ORDER BY r.check_at,r.created_at,r.id LIMIT 8");
        Ok(vals!(self, &sql, owner, now()))
    }
}
impl PgRead {
    pub async fn review_maintenance(&mut self, owner: &str) -> Result<Option<ReviewMaintenance>> {
        self.check_manager(owner)?;
        if !val!(
            self,
            "SELECT EXISTS(SELECT FROM app.memory_deletion_reviews
            WHERE wid=app.current_wid() AND (NOT routed OR check_at<=$1))",
            now()
        ) {
            return Ok(None);
        }
        let routes = self.route_candidates(owner, None).await?;
        let sweeps = self.sweep_candidates(owner).await?;
        Ok(
            (!routes.is_empty() || !sweeps.is_empty()).then_some(ReviewMaintenance {
                wid: self.context().wid(),
                routes,
                sweeps,
            }),
        )
    }
}
