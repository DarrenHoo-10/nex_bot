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
        let result: Vec<(String, Vec<String>)> = sqlx::query_as(include_str!("closure.sql"))
            .bind(owner)
            .bind(bot)
            .bind(q)
            .bind(doc)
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
        self.lock_workflow().await?;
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
        self.lock_workflow().await?;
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
        self.lock_workflow().await?;
        let ids = [key.to_owned()];
        self.drop_refs(&ids, &[]).await?;
        exec!(
            self,
            "DELETE FROM app.memory_vectors WHERE kind='document' AND ref_id=$1",
            key
        );
        if deleted {
            exec!(
                self,
                "DELETE FROM app.assistant_topic_members WHERE kind='document' AND ref_id=$1",
                key
            );
            exec!(
                self,
                "DELETE FROM app.assistant_topic_member_scan WHERE kind='document' AND ref_id=$1",
                key
            );
            let notes = self.chains(owner, &ids, &[]).await?;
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
        self.lock_workflow().await?;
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
    /// Imports the legacy encrypted journal under the same workflow lock used
    /// for normal previews. A duplicate id with different contents is corruption.
    pub async fn import_forget_journal(
        &mut self,
        cipher: &WorkspaceCipher,
        encrypted: &str,
    ) -> Result<usize> {
        let journal: Journal = cipher.decrypt_json(encrypted)?;
        self.lock_workflow().await?;
        self.check_internal()?;
        for entry in &journal {
            self.queue_forget(entry).await?;
        }
        Ok(journal.len())
    }
    pub async fn queue_forget(&mut self, entry: &JournalEntry) -> Result<()> {
        if self.insert_forget_rule(entry).await? {
            self.notify_on_commit("memory.due");
        }
        Ok(())
    }
    async fn insert_forget_rule(&mut self, entry: &JournalEntry) -> Result<bool> {
        self.lock_workflow().await?;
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
    pub async fn pending_forget(&mut self) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        self.check_internal()?;
        Ok(vals!(
            self,
            "SELECT f.id FROM app.memory_forget_rules f LEFT JOIN app.memory_forget_retry r ON f.wid=r.wid AND f.id=r.rule_id
             WHERE NOT EXISTS(SELECT FROM app.memory_journal_intents j WHERE j.rule_id=f.id) AND f.status<>'completed' AND coalesce(r.attempts,0)<8 AND coalesce(r.due,0)<=$1 ORDER BY f.created_at,f.id LIMIT 16 FOR UPDATE OF f",now()
        ))
    }
    pub async fn defer_forget(&mut self, key: &str) -> Result<()> {
        self.lock_workflow().await?;
        self.check_internal()?;
        exec!(self,"INSERT INTO app.memory_forget_retry(wid,rule_id,due) SELECT wid,id,$2::bigint+30000 FROM app.memory_forget_rules WHERE id=$1 AND status<>'completed'
          ON CONFLICT(wid,rule_id) DO UPDATE SET attempts=least(memory_forget_retry.attempts+1,8),
            due=$2::bigint+(30000::bigint<<least(memory_forget_retry.attempts,7))",key,now());
        Ok(())
    }
    pub async fn apply_forget(
        &mut self,
        owner: &str,
        key: &str,
        hooks: Option<&Services>,
        erasers: Option<&Erasers>,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        let (raw, status): (String, String) = sqlx::query_as(
            "SELECT plan_json,status FROM app.memory_forget_rules WHERE id=$1 FOR UPDATE",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        let p: ForgetPlan = serde_json::from_str(&raw).map_err(|_| CoreError::Invalid)?;
        let response = json!({"id":key,"status":"completed","documents":p.documents.len(),"messages":p.messages.len(),"workspaceMemories":p.workspace_memories.len(),"kbBooks":p.kb_books.len()});
        if status == "completed" {
            return Ok(response);
        }
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.memory_journal_intents WHERE rule_id=$1)",
            key
        ) {
            return Err(CoreError::Busy);
        }
        let erasers = erasers.ok_or(CoreError::MissingService)?;
        if !p.tasks.is_empty() {
            erasers.redact_routine_receipts(self, &p.tasks).await?;
            erasers.redact_job_receipts(self, &p.tasks).await?;
            let remaining:bool=val!(self,"WITH calls AS (SELECT id,task_id,target_id,tool_name FROM app.tool_calls WHERE wid=app.current_wid()),
                origins AS (SELECT routine_id FROM app.routine_origins WHERE task_id=ANY($1))
                SELECT EXISTS(SELECT FROM app.routine_tool_receipts r JOIN calls c ON r.call_id=c.id WHERE
                (c.task_id=ANY($1) OR (c.tool_name='routine.save' AND EXISTS(SELECT FROM origins o WHERE c.target_id=o.routine_id OR 'tool:'||c.id=o.routine_id)))
                AND r.result_json::jsonb<>jsonb_build_object('forgotten',true))
                OR EXISTS(SELECT FROM app.job_tool_receipts r JOIN calls c ON r.call_id=c.id WHERE c.task_id=ANY($1)
                AND r.result_json::jsonb<>jsonb_build_object('forgotten',true))",&p.tasks);
            if remaining {
                return Err(CoreError::Conflict);
            }
        }
        erasers.redact_related(self, &p).await?;
        exec!(
            self,
            "INSERT INTO app.memory_privacy_maintenance VALUES(app.current_wid(),1,1) ON CONFLICT(wid,id) DO UPDATE SET active=1"
        );
        let notes = self
            .chains(owner, &p.documents, &p.workspace_memories)
            .await?;
        exec!(
            self,
            "DELETE FROM app.memory_project_merges WHERE (history->'documents') ?| $1 OR (history->'notes') ?| $2 OR project_key IN (SELECT project_key FROM app.kb_books WHERE id=ANY($3))",
            &p.documents,
            &notes,
            &p.kb_books
        );
        self.retract(&notes, true).await?;
        for k in &p.documents {
            self.invalidate_document(owner, k, true).await?;
        }
        exec!(
            self,
            "UPDATE app.memory_documents SET status='deleted',title='[已遗忘]',summary='',page_slug=NULL,version=version+(status='active')::int,updated_at=$2 WHERE id=ANY($1)",
            &p.documents,
            now()
        );
        exec!(
            self,
            "UPDATE app.memory_content SET content='' WHERE document_id=ANY($1)",
            &p.documents
        );
        exec!(
            self,
            "UPDATE app.memory_document_versions SET title='[已遗忘]',content='' WHERE document_id=ANY($1)",
            &p.documents
        );
        let library: bool = val!(self, "SELECT to_regclass('app.kb_books') IS NOT NULL");
        if library {
            exec!(
                self,
                "DELETE FROM app.kb_links WHERE from_document_id=ANY($1) OR to_document_id=ANY($1)",
                &p.documents
            );
            exec!(
                self,
                "UPDATE app.kb_books b SET status='deleted',title='[已遗忘]',description='',slug='redacted-'||substr(encode(sha256(convert_to(id,'UTF8')),'hex'),1,16),index_document_id=NULL,version=version+1,updated_at=$2
                  WHERE (id=ANY($1) OR id=ANY($3)) AND NOT EXISTS(SELECT FROM app.memory_documents d WHERE d.book_id=b.id AND d.status='active')",
                &p.kb_books,now(),p.matched_books()
            );
            exec!(self,"UPDATE app.kb_books SET title='[已遗忘]',description='',slug='redacted-'||substr(encode(sha256(convert_to(id,'UTF8')),'hex'),1,16),version=version+1,updated_at=$2
                        WHERE status='active' AND id=ANY($1)",p.matched_books(),now()
            );
            exec!(
                self,
                "UPDATE app.kb_books b SET index_document_id=(SELECT id FROM app.memory_documents d WHERE d.book_id=b.id AND d.status='active' ORDER BY page_order,created_at,legacy_seq LIMIT 1),updated_at=$2,version=version+1 WHERE index_document_id=ANY($1)",
                &p.documents,
                now()
            );
        } else if !p.kb_books.is_empty() || !p.matched_books().is_empty() {
            return Err(CoreError::MissingService);
        }
        let episodes: Vec<String> = vals!(
            self,
            "DELETE FROM app.conversation_episodes WHERE bot_id=ANY($1) RETURNING 'episode:'||id",
            &p.bots
        );
        let mut erased = p.messages.clone();
        erased.extend_from_slice(&episodes);
        let mut lost:Vec<String>=vals!(self,"SELECT DISTINCT id FROM (SELECT id,refs_json FROM app.assistant_memories UNION ALL SELECT id,refs_json FROM app.assistant_memory_versions) v
      WHERE EXISTS(SELECT FROM jsonb_array_elements(v.refs_json::jsonb) ref WHERE ref->>'id'=ANY($1))",&erased);
        lost.extend_from_slice(&p.memories);
        let containers: Vec<String> = vals!(
            self,
            "SELECT topic_id FROM app.assistant_topics WHERE bot_id=ANY($1) AND owner='bot' AND role='container'",
            &p.bots
        );
        lost.extend(containers);
        exec!(
            self,
            "UPDATE app.assistant_topics SET parent_id=NULL,split_from=NULL WHERE bot_id=ANY($1) AND owner='bot'",
            &p.bots
        );
        exec!(
            self,
            "DELETE FROM app.assistant_topic_organize WHERE bot_id=ANY($1) OR bot_id IN (SELECT 'user:'||unnest($1::text[]))",
            &p.bots
        );
        exec!(
            self,
            "DELETE FROM app.topic_delegations WHERE target_bot_id=ANY($1) OR task_id IN (SELECT id FROM app.tasks WHERE bot_id=ANY($1))",
            &p.bots
        );
        self.erase_automatic(&lost, true).await?;
        self.drop_refs(&p.documents, &episodes).await?;
        for table in [
            "conversation_note_item_history",
            "conversation_note_items",
            "conversation_handovers",
            "assistant_working_notes",
            "assistant_memory_imports",
            "assistant_memory_steps",
            "assistant_topic_member_scan",
            "assistant_topic_members",
            "assistant_topic_moves",
            "task_recall",
            "user_topic_indexed",
            "resident_shortened",
            "memory_work",
            "context_checkpoints",
        ] {
            exec!(
                self,
                &format!("DELETE FROM app.{table} WHERE bot_id=ANY($1)"),
                &p.bots
            );
        }
        exec!(
            self,
            "UPDATE app.assistant_memory_settings SET version=version+1,consolidated_at=0,profile_at=0 WHERE bot_id=ANY($1)",
            &p.bots
        );
        exec!(
            self,
            "DELETE FROM app.user_topic_access WHERE principal=ANY($1)",
            &p.bots
        );
        exec!(
            self,
            "DELETE FROM app.task_recall WHERE task_id=ANY($1)",
            &p.tasks
        );
        exec!(
            self,
            "UPDATE app.user_topic_access SET quote='',task_id='' WHERE task_id=ANY($1)",
            &p.tasks
        );
        if !p.bots.is_empty() {
            exec!(self,"INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at)
              SELECT t.wid,t.topic_id,c.id,'steward','system','','',$3
              FROM app.assistant_topics t JOIN app.assistant_memories m ON m.id=t.topic_id
              CROSS JOIN LATERAL(
                SELECT b.id FROM app.bots b LEFT JOIN app.user_topic_access u ON u.topic_id=t.topic_id AND u.principal=b.id
                LEFT JOIN app.user_topic_access w ON w.topic_id=t.topic_id AND w.principal='*'
                WHERE b.status='active' AND b.owner_user_id=$1 AND NOT b.id=ANY($2)
                 AND (coalesce(u.role,w.role)='reader' OR (b.id=m.bot_id AND coalesce(u.role,w.role) IS NULL))
                ORDER BY (coalesce(u.role,w.role)='reader') DESC NULLS LAST,
                 (SELECT max(created_ms) FROM app.message WHERE bot_id=b.id AND role='user') DESC NULLS LAST,b.id LIMIT 1
              ) c
              WHERE t.owner='user' AND t.parent_id IS NULL AND m.status='active'
                AND NOT EXISTS(SELECT FROM app.user_topic_access u WHERE u.topic_id=t.topic_id AND u.role='steward')
              ON CONFLICT(wid,topic_id,principal) DO UPDATE SET role='steward',granted_by_bot='system',quote='',task_id='',updated_at=excluded.updated_at",owner,&p.bots,now());
        }
        if !p.tasks.is_empty() || !p.messages.is_empty() {
            self.erase_tasks(&p, hooks).await?;
        }
        exec!(
            self,
            "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
            key
        );
        exec!(
            self,
            "UPDATE app.memory_forget_rules SET status='completed',completed_at=$2 WHERE id=$1",
            key,
            now()
        );
        exec!(
            self,
            "UPDATE app.memory_privacy_maintenance SET active=0 WHERE id=1"
        );
        Ok(response)
    }
    async fn erase_tasks(&mut self, p: &ForgetPlan, hooks: Option<&Services>) -> Result<()> {
        let tasks = &p.tasks;
        let active: Vec<String> = vals!(
            self,
            "SELECT id FROM app.tasks WHERE id=ANY($1) AND ended_at IS NULL ORDER BY id",
            tasks
        );
        if !active.is_empty() {
            self.stop_tasks(
                &active,
                "消息已撤回",
                hooks.ok_or(CoreError::MissingService)?,
            )
            .await?;
        }
        exec!(
            self,
            "INSERT INTO app.memory_forgotten_tasks SELECT app.current_wid(),id FROM app.tasks WHERE id=ANY($1) ON CONFLICT DO NOTHING",
            tasks
        );
        exec!(
            self,
            "UPDATE app.message SET content='[已遗忘]' WHERE id=ANY($1) OR task_id=ANY($2)",
            &p.messages,
            tasks
        );
        exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id IN (SELECT conversation_id FROM app.message WHERE id=ANY($1))",
            &p.messages
        );
        // Drop all versions of a note touched by a forgotten editor,
        // including the current row created by a different task.
        exec!(self,"WITH affected AS MATERIALIZED (
            SELECT conversation_id,item_id AS id FROM app.conversation_note_item_history
              WHERE edited_by_task_id=ANY($1) OR task_id=ANY($1)
            UNION SELECT conversation_id,id FROM app.conversation_note_items WHERE task_id=ANY($1) OR deleted_by_task_id=ANY($1)
        ), history AS (DELETE FROM app.conversation_note_item_history h USING affected a WHERE h.conversation_id=a.conversation_id AND h.item_id=a.id)
        DELETE FROM app.conversation_note_items n USING affected a WHERE n.conversation_id=a.conversation_id AND n.id=a.id",tasks);
        for sql in [
            "UPDATE app.session_checkpoint SET summary_id=NULL,first_kept=0,privacy_epoch=(SELECT privacy_epoch+1 FROM app.sync_head),
       pending_input_ids=ARRAY(SELECT unnest(pending_input_ids) EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id=ANY($1))
       WHERE conversation_id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1))",
    "UPDATE app.chat_dispatch SET stream_text='' WHERE task_id=ANY($1)",
            "UPDATE app.tasks SET objective='[已遗忘]',result_summary='[已遗忘]' WHERE id=ANY($1)",
            "UPDATE app.runtime_input_deliveries SET status='discarded',consumed_at=NULL WHERE input_id IN (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($1))",
            "UPDATE app.conversation_inputs SET content_json='{}',status='discarded',discarded_reason='privacy' WHERE task_id=ANY($1)",
            "UPDATE app.transcript SET content='[已遗忘]',stream_progress=NULL WHERE task_id=ANY($1)",
            "UPDATE app.agent_journal SET objective='[已遗忘]',result='[已遗忘]' WHERE task_id=ANY($1)",
            "UPDATE app.a2a_messages SET payload='{}',result=NULL WHERE parent_task_id=ANY($1) OR child_task_id=ANY($1)",
            "UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',result_json='null',authorization_snapshot_json=NULL,result_artifact_id=NULL,retention_stage=2 WHERE task_id=ANY($1)",
            "DELETE FROM app.conversation_handovers WHERE conversation_id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1))",
            "UPDATE app.conversations SET title='[已遗忘]',version=version+1 WHERE id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1))",
            "UPDATE app.agent_routines SET name='[已遗忘]',prompt='[已遗忘]',enabled=0,next_due_at=NULL,version=version+1 WHERE id IN(SELECT routine_id FROM app.routine_origins WHERE task_id=ANY($1))",
            "UPDATE app.routine_occurrences SET name='[已遗忘]',prompt='[已遗忘]',reason=NULL,retry_at=NULL,status=CASE WHEN status IN ('pending','retrying','running') THEN 'cancelled' ELSE status END WHERE task_id=ANY($1) OR routine_id IN (SELECT routine_id FROM app.routine_origins WHERE task_id=ANY($1))",
            "UPDATE app.routine_occurrence_attempts SET error=NULL WHERE task_id=ANY($1)",
            "UPDATE app.agent_jobs SET title='[已遗忘]',brief_json='{}',progress=NULL,stopped_at=coalesce(stopped_at,created_at) WHERE conversation_id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1))",
            "UPDATE app.agent_job_reports SET summary='[已遗忘]',question=CASE WHEN question IS NULL THEN NULL ELSE '[已遗忘]' END,detail=NULL WHERE task_id=ANY($1)",
            "UPDATE app.job_splits SET title='[已遗忘]',stopped_at=coalesce(stopped_at,created_at) WHERE origin_task_id=ANY($1)",
        ] {
            exec!(self, sql, tasks);
        }
        exec!(
            self,
            "UPDATE app.agent_topic_inputs SET content='[已遗忘]',status=CASE WHEN status='pending' THEN 'cancelled' ELSE status END WHERE task_id=ANY($1) OR message_id=ANY($2)",
            tasks,
            &p.messages
        );
        exec!(self,"UPDATE app.session_event e SET source_ref=NULL,kind='redaction',payload=jsonb_build_object('event_ids',jsonb_build_array(e.event_id),'reason','forgotten','privacy_epoch',(SELECT privacy_epoch+1 FROM app.sync_head))
      WHERE kind NOT IN ('session_start','branch','redaction') AND (source_ref=ANY($2) OR source_ref IN(SELECT 'message:'||unnest($2::text[]))
        OR EXISTS(SELECT FROM app.chat_provenance p WHERE p.task_id=ANY($1) AND p.conversation_id=e.conversation_id AND p.event_id=e.event_id)
        OR (conversation_id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1)) AND (kind IN ('summary','handover')
         OR NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id))))",tasks,&p.messages);
        exec!(
            self,
            "DELETE FROM app.pending_tool p USING app.session_event e WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id AND e.kind='redaction' AND p.conversation_id IN(SELECT conversation_id FROM app.tasks WHERE id=ANY($1))",
            tasks
        );
        Ok(())
    }
}

impl PgWrite {
    pub(super) async fn retire_memories(&mut self, keys: &[String]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let ids:Vec<String>=vals!(self,"WITH RECURSIVE relation(a,b) AS (SELECT memory_id,topic_id FROM app.assistant_topic_evidence
    UNION SELECT topic_id,parent_id FROM app.assistant_topics WHERE parent_id IS NOT NULL),
    stale(id) AS (SELECT unnest($1::text[]) UNION SELECT b FROM stale JOIN relation ON id=a)
    UPDATE app.assistant_memories SET status='retired',updated_at=$2 WHERE id IN (SELECT id FROM stale) AND status='active' RETURNING id",keys,now());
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

impl PgRead {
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
impl PgWrite {
    /// Install a per-generation SQL barrier before publishing a journal.
    /// No filesystem operation runs inside this transaction.
    pub async fn prepare_memory_intent(
        &mut self,
        owner: &str,
        selector: &Value,
        entry: &JournalEntry,
    ) -> Result<()> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        let current = self.memory_preview(owner, selector).await?;
        if current.revision != string(selector, "revision")
            || canonical(&json!(current)) != canonical(&json!(entry.plan))
        {
            return Err(error("清理范围已变化，请重新预览"));
        }
        if !self.insert_forget_rule(entry).await? {
            return Err(CoreError::Conflict);
        }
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
        tx.lock_workflow().await?;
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
