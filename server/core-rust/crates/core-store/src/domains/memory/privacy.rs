use super::*;
use crate::{
    domains::conversations::Services,
    postgres::registration::{self, Registration},
};
use core_domain::access::RequestHash;

pub type Erasers = dyn ForgetHooks<PgWrite>;
use core_domain::legacy_crypto::WorkspaceCipher;

impl<M: Send> PgTx<M> {
    pub(super) async fn chains(
        &mut self,
        owner: &str,
        docs: &[String],
        seeds: &[String],
    ) -> Result<Vec<String>> {
        Ok(vals!(self,"WITH RECURSIVE notes AS (SELECT id,source_ref,superseded_by FROM app.workspace_memories WHERE owner_user_id=$1 AND workspace_id='personal'),
    chain(id,next_id) AS (SELECT id,superseded_by FROM notes WHERE id=ANY($2) OR EXISTS(
      SELECT FROM unnest($3::text[]) AS doc WHERE source_ref='doc:'||doc OR starts_with(source_ref,'doc:'||doc||':'))
     UNION SELECT n.id,n.superseded_by FROM chain c JOIN notes n ON n.id=c.next_id OR n.superseded_by=c.id)
    SELECT id FROM chain ORDER BY id COLLATE \"C\"",owner,seeds,docs))
    }
    pub async fn memory_preview(&mut self, owner: &str, data: &Value) -> Result<ForgetPlan> {
        self.check_manager(owner)?;
        let bot = required(data, "botId", 100)?;
        self.memory_bot(owner, bot).await?;
        let doc = data["documentId"].as_str().map(|s| {
            s.trim()
                .strip_prefix("memory:")
                .or_else(|| s.trim().strip_prefix("personal:"))
                .unwrap_or(s.trim())
        });
        let q = if doc.is_none() {
            required(data, "query", 200)?
        } else {
            ""
        };
        // A large history can contain hundreds of MB of text. Match it in
        // bounded reads on the same snapshot. Only IDs enter the recursive
        // graph, whose edges do not need the original message bodies.
        // An already normalized prefix followed by a normalization
        // starter cannot compose with the remainder. For any uncertain
        // boundary (including combining marks) check the complete field.
        let mut matches = Vec::new();
        let mut doc_matches = Vec::new();
        if doc.is_none() {
            let mut after = i64::MIN;
            loop {
                let (end, ids): (Option<i64>, Vec<String>) = sqlx::query_as(
                    "WITH page AS MATERIALIZED (SELECT id,seq,content FROM app.message
                       WHERE wid=app.current_wid() AND owner_id=$1 AND bot_id=$2 AND seq>$4
                       ORDER BY seq LIMIT 1024),
                       needle AS MATERIALIZED (SELECT lower(normalize($3,NFKC)) AS q)
                     SELECT max(seq),coalesce(array_agg(id) FILTER(WHERE
                       CASE WHEN starts_with(content,q)
                         AND substr(content,char_length(q)+1,1) ~ '^[A-Za-z0-9一-鿿 ]$'
                         AND lower(normalize(q,NFKC))=q THEN true
                        ELSE strpos(lower(normalize(content,NFKC)),q)>0 END),'{}'::text[]) FROM page,needle",
                )
                .bind(owner)
                .bind(bot)
                .bind(q)
                .bind(after)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                let Some(next) = end else { break };
                matches.extend(ids);
                after = next;
            }
            let mut doc_after: Option<String> = None;
            loop {
                let (count, end, ids): (i64, Option<String>, Vec<String>) = sqlx::query_as(
                    "WITH page AS MATERIALIZED (
                       SELECT d.id,d.title,c.content,d.summary,d.page_slug
                       FROM app.memory_documents d
                       JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
                       WHERE d.wid=app.current_wid()
                         AND d.workspace_id='personal' AND d.owner_user_id=$1
                         AND (d.scope='workspace' OR d.bot_id=$2)
                         AND ($4::text IS NULL OR d.id>$4)
                       ORDER BY d.id LIMIT 256
                     ), needle AS MATERIALIZED (SELECT lower(normalize($3,NFKC)) AS q)
                     SELECT count(*),max(id),coalesce(array_agg(id) FILTER(WHERE
                       strpos(lower(normalize(concat_ws(E'\n',title,content,summary,page_slug),NFKC)),q)>0
                     ),'{}'::text[]) FROM page,needle",
                )
                .bind(owner)
                .bind(bot)
                .bind(q)
                .bind(doc_after.as_deref())
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                doc_matches.extend(ids);
                if count < 256 {
                    break;
                }
                let Some(next) = end else { break };
                doc_after = Some(next);
            }
            let mut ver_doc: Option<String> = None;
            let mut ver_num: i64 = 0;
            loop {
                let (count, next_doc, next_ver, ids): (i64, Option<String>, Option<i64>, Vec<String>) =
                    sqlx::query_as(
                        "WITH page AS MATERIALIZED (
                           SELECT v.document_id,v.version,v.title,v.content
                           FROM app.memory_document_versions v
                           JOIN app.memory_documents d ON d.wid=v.wid AND d.id=v.document_id
                           JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
                           WHERE v.wid=app.current_wid()
                             AND d.workspace_id='personal' AND d.owner_user_id=$1
                             AND (d.scope='workspace' OR d.bot_id=$2)
                             AND NOT (v.document_id=ANY($6::text[]))
                             AND ($4::text IS NULL OR (v.document_id,v.version)>($4,$5))
                           ORDER BY v.document_id,v.version LIMIT 256
                         ), needle AS MATERIALIZED (SELECT lower(normalize($3,NFKC)) AS q),
                         tail AS (SELECT document_id,version FROM page ORDER BY document_id DESC,version DESC LIMIT 1)
                         SELECT count(*),(SELECT document_id FROM tail),(SELECT version FROM tail),
                           coalesce(array_agg(DISTINCT document_id) FILTER(WHERE
                             strpos(lower(normalize(title||E'\n'||content,NFKC)),q)>0
                           ),'{}'::text[]) FROM page,needle",
                    )
                    .bind(owner)
                    .bind(bot)
                    .bind(q)
                    .bind(ver_doc.as_deref())
                    .bind(ver_num)
                    .bind(&doc_matches)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?;
                doc_matches.extend(ids);
                if count < 256 {
                    break;
                }
                let (Some(d), Some(v)) = (next_doc, next_ver) else {
                    break;
                };
                ver_doc = Some(d);
                ver_num = v;
            }
        }
        let result: Vec<(String, Vec<String>)> = sqlx::query_as(include_str!("closure.sql"))
            .bind(owner)
            .bind(bot)
            .bind(q)
            .bind(doc)
            .bind(&matches)
            .bind(&doc_matches)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut p = ForgetPlan {
            matched_kb_books: Some(Vec::new()),
            ..Default::default()
        };
        for (kind, ids) in result {
            match kind.as_str() {
                "task" => p.tasks = ids,
                "msg" => p.messages = ids,
                "doc" => p.documents = ids,
                "topic" => p.memories = ids,
                "bot" => p.bots = ids,
                "note" => p.workspace_memories = ids,
                _ => {}
            }
        }
        p.messages.extend(matches);
        p.messages.sort_unstable();
        p.messages.dedup();
        if doc.is_some() && p.documents.is_empty() {
            return Err(error("记忆不存在"));
        }
        p.workspace_memories = self
            .chains(owner, &p.documents, &p.workspace_memories)
            .await?;
        let mut books: Vec<Value> = vec![];
        let library: bool = val!(self, "SELECT to_regclass('app.kb_books') IS NOT NULL");
        if library {
            if doc.is_none() {
                p.matched_kb_books = Some(vals!(
                    self,
                    "SELECT id FROM app.kb_books WHERE owner_user_id=$1 AND workspace_id='personal' AND (scope='workspace' OR bot_id=$2) AND strpos(lower(normalize(concat_ws(E'\\n',title,description,slug),NFKC)),lower(normalize($3,NFKC)))>0 ORDER BY id",
                    owner,
                    bot,
                    q
                ));
            }
            p.kb_books=vals!(self,"SELECT id FROM app.kb_books b WHERE owner_user_id=$1 AND (id=ANY($2) OR
       EXISTS(SELECT FROM app.memory_documents WHERE book_id=b.id AND id=ANY($3)))
       AND NOT EXISTS(SELECT FROM app.memory_documents WHERE book_id=b.id AND status='active' AND NOT id=ANY($3)) ORDER BY id",owner,p.matched_books(),&p.documents);
            books = vals!(
                self,
                "SELECT jsonb_build_object('id',id,'status',status,'version',version,'slug',slug,'title',title) FROM app.kb_books WHERE id=ANY($1) OR id=ANY($2) ORDER BY id",
                &p.kb_books,
                p.matched_books()
            );
        }
        let normalized: String = val!(self, "SELECT lower(normalize($1,NFKC))", q);
        let mut selector = json!({"botId":bot,"query":normalized});
        if let Some(k) = doc {
            selector["document"] = json!(k);
        }
        p.selector_hash = hash(&canonical(&selector));
        let mut revision = json!(p);
        if let Some(obj) = revision.as_object_mut() {
            obj.remove("revision");
            if p.matched_books().is_empty() {
                obj.remove("matchedKbBooks");
            }
        }
        let docs: Vec<Value> = vals!(
            self,
            "SELECT jsonb_build_object('id',id,'version',version,'content_hash',content_hash) FROM app.memory_documents WHERE owner_user_id=$1 ORDER BY legacy_seq",
            owner
        );
        let seqs: Vec<Value> = vals!(
            self,
            "SELECT jsonb_build_object('bot_id',bot_id,'next_seq',next_seq) FROM app.inbox WHERE owner_id=$1 ORDER BY bot_id",
            owner
        );
        let notes: Vec<Value> = vals!(
            self,
            "SELECT jsonb_build_object('id',id,'status',status,'version',version,'content_hash',content_hash) FROM app.workspace_memories WHERE id=ANY($1) ORDER BY id",
            &p.workspace_memories
        );
        revision["docs"] = json!(docs);
        revision["seqs"] = json!(seqs);
        revision["wmSnapshot"] = json!(notes);
        revision["kbSnapshot"] = json!(books);
        p.revision = hash(&canonical(&revision));
        Ok(p)
    }
}
impl PgWrite {
    pub async fn memory_consume(&mut self, task: &str, documents: &[String]) -> Result<()> {
        exec!(self,"INSERT INTO app.assistant_memory_uses SELECT app.current_wid(),t.id,'document:'||d.id FROM app.tasks t JOIN app.memory_documents d
      ON d.owner_user_id=t.owner_user_id AND d.status='active' AND d.id=ANY($2) WHERE t.id=$1 ON CONFLICT DO NOTHING",task,documents);
        exec!(self,"INSERT INTO app.assistant_memory_uses SELECT app.current_wid(),t.id,m.id FROM app.tasks t JOIN app.chat_visible m ON t.bot_id=m.bot_id
     WHERE t.id=$1 AND m.task_id IS DISTINCT FROM $1 AND m.content<>'[已遗忘]' ON CONFLICT DO NOTHING",task);
        exec!(self,"INSERT INTO app.memory_task_dependencies SELECT app.current_wid(),$1,parent FROM (
      SELECT m.task_id parent FROM app.assistant_memory_uses u JOIN app.message m ON m.id=u.message_id WHERE u.task_id=$1
      UNION (SELECT j.task_id FROM app.agent_journal j JOIN app.tasks t ON t.bot_id=j.bot_id WHERE t.id=$1 AND j.task_id<>$1 ORDER BY j.created_at DESC LIMIT 3)
      ) x WHERE parent IS NOT NULL AND parent<>$1 ON CONFLICT DO NOTHING",task);
        Ok(())
    }
    pub(super) async fn retract(&mut self, ids: &[String], redact: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.prune_decisions(ids, redact).await?;
        if redact {
            exec!(
                self,
                "UPDATE app.workspace_memory_versions SET title='[已遗忘]',content='',tags_json='[]' WHERE memory_id=ANY($1)",
                ids
            );
            exec!(self,"UPDATE app.workspace_memories SET title='[已遗忘]',content='',tags_json='[]',status='deleted',version=version+1,updated_at=$2,
      source_ref=CASE WHEN source_ref='' OR source_ref LIKE 'forgotten:%' THEN source_ref ELSE 'forgotten:'||encode(sha256(convert_to(source_ref,'UTF8')),'hex') END
      WHERE id=ANY($1) AND (status<>'deleted' OR content<>'' OR title<>'[已遗忘]')",ids,now());
        } else {
            exec!(
                self,
                "UPDATE app.workspace_memories SET status='deleted',version=version+1,updated_at=$2 WHERE id=ANY($1) AND status<>'deleted'",
                ids,
                now()
            );
        }
        exec!(
            self,
            "DELETE FROM app.memory_vectors WHERE kind='workspace_memory' AND ref_id=ANY($1)",
            ids
        );
        self.drop_refs(ids, &[]).await
    }
    pub(super) async fn drop_refs(&mut self, ids: &[String], episodes: &[String]) -> Result<()> {
        let mut refs: Vec<String> = ids
            .iter()
            .flat_map(|k| {
                [
                    format!("memory:{k}"),
                    format!("personal:{k}"),
                    format!("note:{k}"),
                ]
            })
            .collect();
        refs.extend_from_slice(episodes);
        exec!(
            self,
            "DELETE FROM app.task_recall WHERE refs_json::jsonb ?| $1 OR topic_ids::jsonb ?| $2 OR EXISTS(
                SELECT FROM jsonb_array_elements(CASE WHEN jsonb_typeof(hints_json::jsonb)='array' THEN hints_json::jsonb ELSE '[]'::jsonb END) h
                WHERE h->>'topic'=ANY($1) OR h->>'topic'=ANY($2))",
            &refs,
            ids
        );
        exec!(self,"UPDATE app.assistant_core_memory SET content=jsonb_set(content::jsonb,'{topics}',coalesce((
    SELECT jsonb_agg(x) FROM jsonb_array_elements(content::jsonb->'topics') x WHERE (x->>'ref'=ANY($1)) IS NOT TRUE),'[]'))::text,
    version=version+1,updated_at=$2 WHERE EXISTS(SELECT FROM jsonb_array_elements(content::jsonb->'topics') x WHERE x->>'ref'=ANY($1))",&refs,now());
        Ok(())
    }
    pub async fn invalidate_document(
        &mut self,
        owner: &str,
        key: &str,
        deleted: bool,
    ) -> Result<()> {
        self.check_manager(owner)?;
        self.invalidate_authorized_document(owner, key, deleted)
            .await
    }
    pub(super) async fn invalidate_authorized_document(
        &mut self,
        owner: &str,
        key: &str,
        deleted: bool,
    ) -> Result<()> {
        self.invalidate_authorized_documents(owner, &[key.to_owned()], deleted)
            .await
    }
    pub(super) async fn invalidate_authorized_documents(
        &mut self,
        owner: &str,
        ids: &[String],
        deleted: bool,
    ) -> Result<()> {
        self.drop_refs(ids, &[]).await?;
        exec!(
            self,
            "DELETE FROM app.memory_vectors WHERE kind='document' AND ref_id=ANY($1)",
            ids
        );
        if deleted {
            exec!(
                self,
                "DELETE FROM app.assistant_topic_members WHERE kind='document' AND ref_id=ANY($1)",
                ids
            );
            exec!(
                self,
                "DELETE FROM app.assistant_topic_member_scan WHERE kind='document' AND ref_id=ANY($1)",
                ids
            );
            let notes = self.chains(owner, ids, &[]).await?;
            self.retract(&notes, false).await?;
        }
        Ok(())
    }
    pub async fn remove_automatic(
        &mut self,
        owner: &str,
        key: &str,
        version: Option<i64>,
        explicit_nexbot_request: bool,
    ) -> Result<Value> {
        self.check_manager(owner)?;
        if !explicit_nexbot_request
            || matches!(
                self.context().principal(),
                Principal::Device(_) | Principal::ExternalBot(_)
            )
        {
            return Err(CoreError::Forbidden);
        }
        let key = key
            .strip_prefix("personal:")
            .or_else(|| key.strip_prefix("memory:"))
            .unwrap_or(key);
        let rows:Vec<(String,i64,Option<String>,Option<String>)>=sqlx::query_as("SELECT m.id,m.version,t.special,t.role FROM app.assistant_memories m JOIN app.bots b ON b.id=m.bot_id LEFT JOIN app.assistant_topics t ON t.topic_id=m.id
       WHERE b.owner_user_id=$1 AND b.status<>'deleted' AND m.status='active' AND (m.id=$2 OR lower(normalize(m.title,NFKC))=lower(normalize($2,NFKC)))
       ORDER BY (m.id=$2) DESC,(m.kind='topic') DESC,m.legacy_seq LIMIT 2 FOR UPDATE OF m").bind(owner).bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        let (k, v, special, role) = rows.first().ok_or(error("自动记忆不存在"))?;
        if k != key && rows.len() > 1 {
            return Err(error("有多条同名记忆，请用引用指明"));
        }
        if version.is_some_and(|x| x != *v) {
            return Err(error("记忆版本已变化"));
        }
        if special.as_deref() == Some("about_me") {
            return Err(error("「关于我」不能整篇删除"));
        }
        if role.as_deref() == Some("container") {
            return Err(error("请逐个删除容器里的主题"));
        }
        let mut targets:Vec<String>=vals!(self,"SELECT m.id FROM app.assistant_topic_evidence e JOIN app.assistant_memories m ON m.id=e.memory_id WHERE e.topic_id=$1 AND m.status='active'
           AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence o JOIN app.assistant_memories t ON t.id=o.topic_id
            WHERE o.memory_id=m.id AND o.topic_id<>e.topic_id AND t.status='active')",k);
        let mut result:Value=val!(self,"SELECT jsonb_build_object('id',m.id,'deleted',true,'title',m.title,'assistant',coalesce(to_jsonb(b)->>'name',b.id),'facts',$2::bigint)
          FROM app.assistant_memories m JOIN app.bots b ON b.id=m.bot_id WHERE m.id=$1",k,targets.len() as i64);
        let rewritten: Vec<String> = vals!(
            self,
            "SELECT title FROM app.assistant_memories t JOIN app.assistant_topic_evidence e ON e.topic_id=t.id WHERE e.memory_id=$1 AND t.status='active' ORDER BY t.legacy_seq",
            k
        );
        if !rewritten.is_empty() {
            result["rewriting"] = json!(rewritten);
        }
        targets.push(k.clone());
        self.erase_automatic(&targets, false).await?;
        Ok(result)
    }
    async fn erase_automatic(&mut self, keys: &[String], purge: bool) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let ids:Vec<String>=vals!(self,"WITH RECURSIVE links(a,b) AS (SELECT memory_id,topic_id FROM app.assistant_topic_evidence
     UNION SELECT topic_id,parent_id FROM app.assistant_topics WHERE parent_id IS NOT NULL),
     affected(k) AS (SELECT unnest($1::text[]) UNION SELECT b FROM links JOIN affected ON k=a) SELECT k FROM affected",keys);
        self.drop_refs(&ids, &[]).await?;
        exec!(
            self,
            "DELETE FROM app.topic_pairs_judged WHERE a=ANY($1) OR b=ANY($1)",
            &ids
        );
        for table in [
            "assistant_topic_members",
            "assistant_topic_moves",
            "user_topic_indexed",
            "user_topic_access",
            "resident_shortened",
            "topic_delegations",
        ] {
            exec!(
                self,
                &format!("DELETE FROM app.{table} WHERE topic_id=ANY($1)"),
                &ids
            );
        }
        exec!(
            self,
            "DELETE FROM app.assistant_topic_evidence WHERE topic_id=ANY($1) OR memory_id=ANY($1)",
            &ids
        );
        exec!(
            self,
            "UPDATE app.assistant_topics SET parent_id=NULL WHERE parent_id=ANY($1)",
            &ids
        );
        exec!(
            self,
            "DELETE FROM app.assistant_topics WHERE topic_id=ANY($1)",
            &ids
        );
        exec!(
            self,
            "DELETE FROM app.assistant_memory_versions WHERE id=ANY($1)",
            &ids
        );
        exec!(
            self,
            "DELETE FROM app.memory_vectors WHERE kind='memory' AND ref_id=ANY($1)",
            &ids
        );
        if purge {
            exec!(
                self,
                "DELETE FROM app.assistant_memories WHERE id=ANY($1)",
                &ids
            );
        } else {
            exec!(
                self,
                "UPDATE app.assistant_memories SET status='deleted',content='',version=version+1,updated_at=$2 WHERE id=ANY($1)",
                &ids,
                now()
            );
        }
        Ok(())
    }
    /// Import the encrypted journal. A repeated ID must have the same contents.
    pub async fn import_forget_journal(
        &mut self,
        cipher: &WorkspaceCipher,
        encrypted: &str,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<usize> {
        let journal: Journal = cipher.decrypt_json(encrypted)?;
        self.check_internal()?;
        for entry in &journal {
            self.queue_forget(entry, chat, hooks).await?;
        }
        Ok(journal.len())
    }
    pub async fn queue_forget(
        &mut self,
        entry: &JournalEntry,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        if self.insert_forget_rule(entry).await? {
            self.bind_forget_chat(&entry.id, chat, hooks).await?;
            self.notify_on_commit("memory.due");
        }
        Ok(())
    }
    async fn insert_forget_rule(&mut self, entry: &JournalEntry) -> Result<bool> {
        self.check_internal()?;
        if self.has_forget_rule(entry).await? {
            return Ok(false);
        }
        // A confirmed absence is final even if an old file later resurfaces.
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.inbound_receipt WHERE source='memory.journal' AND event_key=$1)",
            &entry.id
        ) {
            return Err(CoreError::Conflict);
        }
        exec!(
            self,
            "INSERT INTO app.memory_forget_rules(wid,id,selector_hash,plan_json,status,created_at) VALUES(app.current_wid(),$1,$2,$3,'pending',$4)",
            &entry.id,
            &entry.plan.selector_hash,
            json!(&entry.plan).to_string(),
            now()
        );
        Ok(true)
    }

    async fn has_forget_rule(&mut self, entry: &JournalEntry) -> Result<bool> {
        let old: Option<String> = opt!(
            self,
            "SELECT plan_json FROM app.memory_forget_rules WHERE id=$1 FOR UPDATE",
            &entry.id
        );
        if let Some(old) = old {
            let original: ForgetPlan =
                serde_json::from_str(&old).map_err(|_| CoreError::Invalid)?;
            if canonical(&json!(original)) != canonical(&json!(entry.plan)) {
                return Err(CoreError::Conflict);
            }
            return Ok(true);
        }
        Ok(false)
    }
    /// A cancelled withdrawal can leave an old journal entry on disk.
    /// Ignore only an exact negative receipt. Mismatches remain conflicts.
    pub async fn replay_memory_entry(
        &mut self,
        entry: &JournalEntry,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        self.check_internal()?;
        let digest = RequestHash::of(canonical(&json!([false, entry.plan])).as_bytes());
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.inbound_receipt WHERE source='memory.journal' AND event_key=$1 AND request_hash=$2)",
            &entry.id,
            digest.bytes().as_slice()
        ) {
            return Ok(());
        }
        self.queue_forget(entry, chat, hooks).await
    }
}
impl<M: Send> PgTx<M> {
    // A hint only. The former FOR UPDATE was released before processing
    // started. apply_forget rechecks the journal and current progress.
    pub async fn pending_forget(&mut self) -> Result<Vec<String>> {
        Ok(self
            .pending_forget_pages()
            .await?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    pub async fn pending_forget_pages(&mut self) -> Result<Vec<(String, i64)>> {
        self.check_internal()?;
        sqlx::query_as(
            "SELECT f.id,coalesce(p.pages,0) FROM app.memory_forget_rules f
              LEFT JOIN app.memory_forget_retry r ON f.wid=r.wid AND f.id=r.rule_id
              LEFT JOIN app.memory_erasure_progress p ON f.wid=p.wid AND f.id=p.rule_id
              WHERE NOT EXISTS(SELECT FROM app.memory_journal_intents j WHERE j.rule_id=f.id)
                AND (p.phase IS DISTINCT FROM 'chat' OR NOT EXISTS (
                    SELECT FROM unnest(f.chat_jobs) x(id)
                    JOIN app.message_deletion_jobs j ON j.wid=f.wid AND j.id=x.id WHERE j.completed_at IS NULL))
                AND f.status<>'completed' AND coalesce(r.attempts,0)<8 AND coalesce(r.due,0)<=$1
              ORDER BY coalesce(p.updated_at,f.created_at),f.id LIMIT 16",
        )
        .bind(now())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    #[cfg(test)]
    pub async fn defer_forget(&mut self, key: &str) -> Result<()> {
        self.defer_forget_page(key, 0, &CoreError::Busy).await
    }

    /// An acknowledgement may have been lost after COMMIT, or a second
    /// worker may have advanced the same rule. Never charge that as failure.
    pub async fn defer_forget_page(
        &mut self,
        key: &str,
        expected_pages: i64,
        error: &CoreError,
    ) -> Result<()> {
        let reason = match error {
            CoreError::StaleFence => return Err(CoreError::StaleFence),
            CoreError::Busy => "busy",
            CoreError::Conflict => "conflict",
            CoreError::Timeout => "timeout",
            CoreError::MissingService => "missing_service",
            CoreError::Invalid => "invalid",
            _ => "internal",
        };
        self.check_internal()?;
        exec!(
            self,
            "INSERT INTO app.memory_forget_retry(wid,rule_id,due,last_failure,last_error)
            SELECT f.wid,f.id,$2::bigint+30000,$2,$4 FROM app.memory_forget_rules f
            LEFT JOIN app.memory_erasure_progress p ON p.wid=f.wid AND p.rule_id=f.id
            WHERE f.id=$1 AND f.status<>'completed' AND coalesce(p.pages,0)=$3
            ON CONFLICT(wid,rule_id) DO UPDATE SET attempts=least(memory_forget_retry.attempts+1,8),
            last_failure=$2,last_error=$4,due=$2::bigint+(30000::bigint<<least(memory_forget_retry.attempts,7))",
            key,
            now(),
            expected_pages,reason
        );
        self.notify_on_commit("memory.due");
        Ok(())
    }
}

mod chat;
mod pages;
mod steps;
impl PgWrite {
    pub(super) async fn retire_memories(&mut self, keys: &[String]) -> Result<()> {
        self.retire_tree(keys, None).await
    }
    pub(super) async fn retire_reviewed_memory(&mut self, key: &str, version: i64) -> Result<()> {
        self.retire_tree(&[key.to_owned()], Some(&[version])).await
    }
    pub(super) async fn retire_tree(
        &mut self,
        keys: &[String],
        expected: Option<&[i64]>,
    ) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let ids:Vec<String>=vals!(self,"WITH RECURSIVE relation(a,b) AS (SELECT memory_id,topic_id FROM app.assistant_topic_evidence
    UNION SELECT topic_id,parent_id FROM app.assistant_topics WHERE parent_id IS NOT NULL),
    stale(id) AS (SELECT unnest($1::text[]) UNION SELECT b FROM stale JOIN relation ON id=a)
    UPDATE app.assistant_memories SET status='retired',updated_at=$2 WHERE id IN (SELECT id FROM stale) AND status='active'
       AND ($3::bigint[] IS NULL OR id<>ALL($1) OR version=($3::bigint[])[array_position($1,id)]) RETURNING id",keys,now(),expected);
        if expected.is_some() && !keys.iter().all(|key| ids.contains(key)) {
            // The caller rolls back this item, including its derived topics.
            return Err(CoreError::Conflict);
        }
        exec!(
            self,
            "DELETE FROM app.assistant_topic_evidence WHERE topic_id=ANY($1) OR memory_id=ANY($1)",
            &ids
        );
        exec!(
            self,
            "DELETE FROM app.user_topic_indexed WHERE topic_id=ANY($1)",
            &ids
        );
        self.drop_refs(&ids, &[]).await
    }
}

impl<M: Send> PgTx<M> {
    /// Prepared plans survive caller cancellation, including cancellation
    /// between the atomic rename and directory sync. Never return raw data.
    pub async fn memory_intents(&mut self) -> Result<Journal> {
        self.check_internal()?;
        let rows:Vec<(String,String)>=sqlx::query_as("SELECT j.rule_id,f.plan_json FROM app.memory_journal_intents j JOIN app.memory_forget_rules f ON f.id=j.rule_id ORDER BY j.rule_id LIMIT 32")
            .fetch_all(self.connection()).await.map_err(db_error)?;
        rows.into_iter()
            .map(|(id, raw)| {
                Ok(JournalEntry {
                    id,
                    plan: serde_json::from_str(&raw).map_err(|_| CoreError::Internal)?,
                })
            })
            .collect()
    }
}
/// This proof is private to the short gap between previewing the frozen
/// targets and recording their erasure. Never persist it or accept it from
/// a caller. Client notification revisions can lag behind database commits.
pub struct ForgetReview {
    wid: Uuid,
    owner: String,
    bot: String,
    targets: Vec<(i32, String, String)>,
    entry: JournalEntry,
}
impl ForgetReview {
    pub fn entry(&self) -> &JournalEntry {
        &self.entry
    }
}
impl<M: Send> PgTx<M> {
    async fn forget_targets(
        &mut self,
        bot: &str,
        plan: &ForgetPlan,
    ) -> Result<Vec<(i32, String, String)>> {
        // xmin is an opaque, short-lived row identity here, never a cursor
        // or a transaction ordering. It also covers edits to unversioned
        // messages. Fetch only keys and stamps in one statement snapshot.
        let mut rows =
            sqlx::query_as::<_, (i32, String, String)>(include_str!("forget_targets.sql"))
                .bind(bot)
                .bind(&plan.bots)
                .bind(&plan.documents)
                .bind(&plan.workspace_memories)
                .bind(&plan.memories)
                .bind(&plan.kb_books)
                .bind(plan.matched_books())
                .bind(&plan.tasks)
                .bind(&plan.messages)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        rows.sort_unstable();
        Ok(rows)
    }
}
impl PgRead {
    pub async fn review_forget(&mut self, owner: &str, selector: &Value) -> Result<ForgetReview> {
        let plan = self.memory_preview(owner, selector).await?;
        if plan.revision != string(selector, "revision") {
            return Err(error("清理范围已变化，请重新预览"));
        }
        let bot = required(selector, "botId", 100)?;
        Ok(ForgetReview {
            wid: self.context().wid(),
            owner: owner.into(),
            bot: bot.to_owned(),
            targets: self.forget_targets(bot, &plan).await?,
            entry: JournalEntry { id: id(), plan },
        })
    }
}
impl PgWrite {
    pub async fn stage_reviewed_forget(
        &mut self,
        review: &ForgetReview,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        self.check_manager(&review.owner)?;
        if self.context().wid() != review.wid {
            return Err(CoreError::Forbidden);
        }
        self.memory_bot(&review.owner, &review.bot).await?;
        if self.forget_targets(&review.bot, &review.entry.plan).await? != review.targets {
            return Err(error("清理范围已变化，请重新预览"));
        }
        self.stage_memory_intent(&review.entry, chat, hooks).await
    }

    /// Install a per-generation SQL barrier before publishing a journal.
    /// No filesystem operation runs inside this transaction.
    pub async fn prepare_memory_intent(
        &mut self,
        owner: &str,
        selector: &Value,
        entry: &JournalEntry,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        self.check_manager(owner)?;
        let current = self.memory_preview(owner, selector).await?;
        if current.revision != string(selector, "revision")
            || canonical(&json!(current)) != canonical(&json!(entry.plan))
        {
            return Err(error("清理范围已变化，请重新预览"));
        }
        self.stage_memory_intent(entry, chat, hooks).await
    }

    pub(super) async fn stage_memory_intent(
        &mut self,
        entry: &JournalEntry,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        if !self.insert_forget_rule(entry).await? {
            return Err(CoreError::Conflict);
        }
        self.invalidate_runtime();
        self.bind_forget_chat(&entry.id, chat, hooks).await?;
        exec!(
            self,
            "INSERT INTO app.memory_journal_intents(wid,rule_id) VALUES(app.current_wid(),$1)",
            &entry.id
        );
        Ok(())
    }
}

/// A publication result only settles the exact, previously staged generation.
/// Importing an older backup without an intent is a separate operation.
pub enum JournalResult<'a> {
    Published(&'a [JournalEntry]),
    Unpublished(&'a JournalEntry),
}

impl registration::sealed::Sealed for JournalResult<'_> {}
impl Registration for JournalResult<'_> {
    type Output = ();

    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.check_internal()?;
        let (entries, published) = match *self {
            Self::Published(entries) => (entries, true),
            Self::Unpublished(entry) => (std::slice::from_ref(entry), false),
        };
        for entry in entries {
            let digest = RequestHash::of(canonical(&json!([published, entry.plan])).as_bytes());
            let receipt = format!("memory.journal:{}", entry.id);
            if tx
                .accept_delivery("memory.journal", &entry.id, digest, &receipt)
                .await?
                .is_some()
            {
                continue;
            }
            if !tx.has_forget_rule(entry).await? {
                return Err(CoreError::StaleFence);
            }
            let changed = if published {
                exec!(
                    tx,
                    "DELETE FROM app.memory_journal_intents WHERE rule_id=$1",
                    &entry.id
                )
            } else {
                // A failed rename is conclusive only while its unique source
                // still exists. The FK cascades to this generation's intent.
                exec!(
                    tx,
                    "DELETE FROM app.memory_forget_rules f WHERE f.id=$1 AND f.status='pending'
                    AND cardinality(f.chat_jobs)=0 AND NOT EXISTS(SELECT FROM app.memory_pending_targets t
                        WHERE t.wid=f.wid AND t.rule_id=f.id AND t.kind IN ('bots','tasks','messages'))
                    AND EXISTS(SELECT FROM app.memory_journal_intents i WHERE i.rule_id=f.id)",
                    &entry.id
                )
            };
            if changed != 1 {
                return Err(CoreError::StaleFence);
            }
            if published {
                tx.notify_on_commit("memory.due");
            }
        }
        Ok(())
    }
}
