//! Each predicate selects only outstanding work. The final pass uses the
//! same predicates without a cursor, including rows inserted behind it.
use super::*;

pub(super) struct Step {
    pub name: &'static str,
    table: &'static str,
    predicate: &'static str,
    action: &'static str,
    key: Option<&'static str>,
}

const fn change(table: &'static str, predicate: &'static str, action: &'static str) -> Step {
    Step {
        name: table,
        table,
        predicate,
        action,
        key: None,
    }
}
const fn remove(table: &'static str, predicate: &'static str) -> Step {
    change(table, predicate, "")
}
impl Step {
    const fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }
    const fn named(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    fn expand(&self, s: &str) -> String {
        // All table names, columns and expressions come from the fixed list
        // below. Only the rule id, page size and keyset cursor are parameters.
        let mut s = s.to_owned();
        for kind in [
            "messages",
            "tasks",
            "documents",
            "workspaceMemories",
            "memories",
            "episodes",
            "bots",
            "kbBooks",
            "matchedKbBooks",
            "conversations",
            "editors",
            "refs",
            "identifiers",
        ] {
            let token = format!("@{kind}");
            if s.contains(&token) {
                let range =
                    "FROM app.memory_pending_targets WHERE wid=app.current_wid() AND rule_id=$1";
                let targets = match kind {
                    "identifiers" => format!(
                        "SELECT target_id {range} AND kind IN ('documents','workspaceMemories','memories')"
                    ),
                    "refs" => format!(
                        "SELECT prefix||target_id FROM (SELECT target_id {range} AND kind IN ('documents','workspaceMemories','memories')) k CROSS JOIN unnest(ARRAY['memory:','personal:','note:']) prefix UNION ALL SELECT 'episode:'||target_id {range} AND kind='episodes'"
                    ),
                    _ => format!("SELECT target_id {range} AND kind='{kind}'"),
                };
                s = s.replace(&token, &targets);
            }
        }
        s
    }
    fn scope(&self) -> String {
        self.expand(&format!(
            "FROM app.{} t WHERE t.wid=app.current_wid() AND ({})",
            self.table, self.predicate
        ))
    }
    pub fn heavy(&self) -> bool {
        matches!(
            self.table,
            "memory_content"
                | "memory_documents"
                | "assistant_memories"
                | "message"
                | "memory_document_versions"
        )
    }

    pub fn probe(&self) -> String {
        format!("EXISTS(SELECT 1 {})", self.scope())
    }

    pub async fn run(
        &self,
        tx: &mut PgWrite,
        rule: &str,
        after: &str,
        limit: i64,
        revisiting: bool,
    ) -> Result<(i64, String)> {
        // A cursor walks the indexed, stable target list. Each target
        // probes exactly one business PK. Avoid re-hashing or sorting 50k
        // candidates every eight writes, including the final partial slice.
        let picked = if revisiting && self.table == "message" {
            // A late message may sort before all previously erased rows.
            // Walk the outstanding-message index instead of performing a
            // fresh PK lookup for every already redacted row on that sweep.
            r#"SELECT t.ctid AS pos,t.id AS k FROM app.message t
                WHERE t.wid=app.current_wid() AND t.content IS DISTINCT FROM '[已遗忘]'
                  AND t.id COLLATE "C">$3
                  AND t.id IN (SELECT target_id FROM app.memory_pending_targets
                    WHERE wid=app.current_wid() AND rule_id=$1 AND kind='messages')
                ORDER BY t.id COLLATE "C" LIMIT $2 FOR UPDATE OF t"#
                .to_owned()
        } else if let Some(column) = self.key {
            let (kind, rest) = self
                .predicate
                .strip_prefix(&format!("t.{column} IN (@"))
                .and_then(|s| s.split_once(')'))
                .ok_or(CoreError::Internal)?;
            format!(
                r#"SELECT x.pos,p.target_id AS k FROM app.memory_pending_targets p
                CROSS JOIN LATERAL (SELECT t.ctid AS pos FROM app.{} t
                WHERE t.wid=p.wid AND t.{column}=p.target_id {} LIMIT 1 FOR UPDATE OF t) x
                WHERE p.wid=app.current_wid() AND p.rule_id=$1 AND p.kind='{kind}'
                  AND p.target_id COLLATE "C">$3
                ORDER BY p.target_id COLLATE "C" LIMIT $2"#,
                self.table,
                self.expand(rest)
            )
        } else {
            format!(
                "SELECT t.ctid pos,$3::text k {} LIMIT $2 FOR UPDATE OF t",
                self.scope()
            )
        };
        let op = if self.action.is_empty() {
            format!("DELETE FROM app.{} t", self.table)
        } else {
            format!(
                "UPDATE app.{} t SET {}",
                self.table,
                self.expand(self.action)
            )
        };
        let sql = format!(
            "WITH picked AS MATERIALIZED ({picked}),
           changed AS ({op} WHERE t.wid=app.current_wid() AND t.ctid=ANY(ARRAY(SELECT pos FROM picked)) RETURNING 1)
           SELECT (SELECT count(*) FROM changed),coalesce(max(k COLLATE \"C\"),'') FROM picked"
        );
        sqlx::query_as(&sql)
            .bind(rule)
            .bind(limit)
            .bind(after)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)
    }
}

pub(super) const STEPS:&[Step]=&[
    remove("conversation_note_item_history","t.bot_id IN (@bots)"),
    remove("conversation_note_item_history","jsonb_build_array(t.conversation_id,t.item_id)::text IN (@editors)").named("conversation_note_item_history_1"),
    remove("conversation_note_items","t.bot_id IN (@bots)"),
    remove("conversation_note_items","jsonb_build_array(t.conversation_id,t.id)::text IN (@editors)").named("conversation_note_items_1"),
    remove("conversation_handovers","t.bot_id IN (@bots)"),
    remove("conversation_handovers","t.conversation_id IN (@conversations)").named("conversation_handovers_1"),
    remove("conversation_handovers","t.conversation_id IN (SELECT conversation_id FROM app.message WHERE id IN (@messages))").named("conversation_handovers_2"),
    change("conversations","t.id IN (@conversations) AND t.title IS DISTINCT FROM '[已遗忘]'","title='[已遗忘]',version=t.version+1"),
    change("agent_routines","t.id IN (SELECT routine_id FROM app.routine_origins WHERE task_id IN (@tasks))
        AND (t.name<>'[已遗忘]' OR t.prompt<>'[已遗忘]' OR t.enabled<>0 OR t.next_due_at IS NOT NULL)",
        "name='[已遗忘]',prompt='[已遗忘]',enabled=0,next_due_at=NULL,version=t.version+1"),
    change("routine_occurrences","(t.task_id IN (@tasks) OR t.routine_id IN (SELECT routine_id FROM app.routine_origins WHERE task_id IN (@tasks)))
        AND (t.name<>'[已遗忘]' OR t.prompt<>'[已遗忘]' OR t.reason IS NOT NULL OR t.retry_at IS NOT NULL OR t.status IN ('pending','retrying','running'))",
        "name='[已遗忘]',prompt='[已遗忘]',reason=NULL,retry_at=NULL,status=CASE WHEN t.status IN ('pending','retrying','running') THEN 'cancelled' ELSE t.status END"),
    change("routine_occurrence_attempts","t.task_id IN (@tasks) AND t.error IS NOT NULL","error=NULL"),
    change("agent_jobs","t.conversation_id IN (@conversations) AND (t.title<>'[已遗忘]' OR t.brief_json<>'{}' OR t.progress IS NOT NULL OR t.stopped_at IS NULL)",
        "title='[已遗忘]',brief_json='{}',progress=NULL,stopped_at=coalesce(t.stopped_at,t.created_at)"),
    change("agent_job_reports","t.task_id IN (@tasks) AND (t.summary<>'[已遗忘]' OR t.detail IS NOT NULL OR (t.question IS NOT NULL AND t.question<>'[已遗忘]'))",
        "summary='[已遗忘]',question=CASE WHEN t.question IS NULL THEN NULL ELSE '[已遗忘]' END,detail=NULL"),
    change("job_splits","t.origin_task_id IN (@tasks) AND (t.title<>'[已遗忘]' OR t.stopped_at IS NULL)","title='[已遗忘]',stopped_at=coalesce(t.stopped_at,t.created_at)"),
    remove("task_recall",r#"t.bot_id IN (@bots) OR t.task_id IN (@tasks)
        OR t.refs_json::jsonb ?| ARRAY(@refs) OR t.topic_ids::jsonb ?| ARRAY(@identifiers)
        OR EXISTS(SELECT FROM jsonb_array_elements(CASE WHEN jsonb_typeof(t.hints_json::jsonb)='array'
            THEN t.hints_json::jsonb ELSE '[]' END) h WHERE h->>'topic' IN (@refs) OR h->>'topic' IN (@identifiers))"#),
    change("assistant_core_memory","EXISTS(SELECT FROM jsonb_array_elements(t.content::jsonb->'topics') x WHERE x->>'ref' IN (@refs))",
        "content=jsonb_set(t.content::jsonb,'{topics}',coalesce((SELECT jsonb_agg(e) FROM jsonb_array_elements(t.content::jsonb->'topics') e WHERE (e->>'ref' IN (@refs)) IS NOT TRUE),'[]'))::text, version=t.version+1,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint"),
    remove("memory_project_merges","t.history->'documents' ?| ARRAY(@documents) OR t.history->'notes' ?| ARRAY(@workspaceMemories)
        OR t.project_key IN (SELECT project_key FROM app.kb_books WHERE id IN (@kbBooks))"),
    remove("memory_vectors","(t.kind='episode' AND t.ref_id IN (@episodes))"),
    remove("memory_vectors","(t.kind='document' AND t.ref_id IN (@documents))").named("memory_vectors_1"),
    remove("memory_vectors","(t.kind='memory' AND t.ref_id IN (@memories))").named("memory_vectors_2"),
    remove("memory_vectors","(t.kind='workspace_memory' AND t.ref_id IN (@workspaceMemories))").named("memory_vectors_3"),
    remove("assistant_topic_members","t.bot_id IN (@bots)"),
    remove("assistant_topic_members","t.topic_id IN (@memories)").named("assistant_topic_members_1"),
    remove("assistant_topic_members","(t.kind='document' AND t.ref_id IN (@documents))").named("assistant_topic_members_2"),
    remove("assistant_topic_members","(t.kind='episode' AND t.ref_id IN (@episodes))").named("assistant_topic_members_3"),
    remove("assistant_topic_member_scan","t.bot_id IN (@bots)"),
    remove("assistant_topic_member_scan","(t.kind='document' AND t.ref_id IN (@documents))").named("assistant_topic_member_scan_1"),
    remove("assistant_topic_member_scan","(t.kind='episode' AND t.ref_id IN (@episodes))").named("assistant_topic_member_scan_2"),
    remove("assistant_topic_moves","t.bot_id IN (@bots)"),
    remove("assistant_topic_moves","t.topic_id IN (@memories)").named("assistant_topic_moves_1"),
    remove("user_topic_indexed","t.bot_id IN (@bots)"),
    remove("user_topic_indexed","t.topic_id IN (@memories)").named("user_topic_indexed_1"),
    remove("resident_shortened","t.bot_id IN (@bots)"),
    remove("resident_shortened","t.topic_id IN (@memories)").named("resident_shortened_1"),
    remove("topic_pairs_judged","t.a IN (@memories)"),
    remove("topic_pairs_judged","t.b IN (@memories)").named("topic_pairs_judged_1"),
    remove("topic_delegations","t.topic_id IN (@memories)"),
    remove("topic_delegations","t.target_bot_id IN (@bots)").named("topic_delegations_1"),
    remove("topic_delegations","t.task_id IN (SELECT id FROM app.tasks WHERE bot_id IN (@bots))").named("topic_delegations_2"),
    remove("user_topic_access","t.topic_id IN (@memories)"),
    remove("user_topic_access","t.principal IN (@bots)").named("user_topic_access_1"),
    change("user_topic_access","t.task_id IN (@tasks) AND (t.quote<>'' OR t.task_id<>'')","quote='',task_id=''").named("access_quotes"),
    remove("assistant_topic_evidence","t.topic_id IN (@memories)"),
    remove("assistant_topic_evidence","t.memory_id IN (@memories)").named("assistant_topic_evidence_1"),
    change("assistant_topics","t.parent_id IN (@memories) OR (t.owner='bot' AND t.bot_id IN (@bots) AND (t.parent_id IS NOT NULL OR t.split_from IS NOT NULL))",
        "parent_id=NULL,split_from=CASE WHEN t.owner='bot' AND t.bot_id IN (@bots) THEN NULL ELSE t.split_from END").named("parents"),
    remove("assistant_topics","t.topic_id IN (@memories)").key("topic_id"),
    remove("assistant_memory_versions","t.id IN (@memories)"),
    remove("assistant_memories","t.id IN (@memories)").key("id"),
    remove("conversation_episodes","t.id IN (@episodes)").key("id"),
    remove("assistant_topic_organize","t.bot_id IN (@bots) OR (starts_with(t.bot_id,'user:') AND substr(t.bot_id,6) IN (@bots))"),
    remove("assistant_working_notes","t.bot_id IN (@bots)"),
    remove("assistant_working_notes","t.task_id IN (@tasks)").named("assistant_working_notes_1"),
    remove("assistant_memory_imports","t.bot_id IN (@bots)"),
    remove("assistant_memory_steps","t.bot_id IN (@bots)"),
    remove("memory_work","t.bot_id IN (@bots)"),
    remove("context_checkpoints","t.bot_id IN (@bots)"),
    change("assistant_memory_settings","t.bot_id IN (@bots) AND (t.consolidated_at<>0 OR t.profile_at<>0)",
        "version=t.version+1,consolidated_at=0,profile_at=0"),
    change("workspace_memory_versions","t.memory_id IN (@workspaceMemories) AND (t.content<>'' OR t.title<>'[已遗忘]' OR t.tags_json<>'[]')",
        "title='[已遗忘]',content='',tags_json='[]'"),
    change("workspace_memories","t.id IN (@workspaceMemories) AND (t.status<>'deleted' OR t.content<>'' OR t.title<>'[已遗忘]' OR t.tags_json<>'[]' OR (t.source_ref<>'' AND t.source_ref NOT LIKE 'forgotten:%'))",
        "title='[已遗忘]',content='',tags_json='[]',status='deleted',version=t.version+1,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint,
        source_ref=CASE WHEN t.source_ref='' OR t.source_ref LIKE 'forgotten:%' THEN t.source_ref ELSE 'forgotten:'||encode(sha256(convert_to(t.source_ref,'UTF8')),'hex') END").key("id"),
    remove("kb_links","t.from_document_id IN (@documents)"),
    remove("kb_links","t.to_document_id IN (@documents)").named("kb_links_1"),
    change("memory_document_versions","t.document_id IN (@documents) AND (t.title<>'[已遗忘]' OR t.content<>'' OR t.content_hash<>encode(sha256(''::bytea),'hex'))",
        "title='[已遗忘]',content='',content_hash=encode(sha256(''::bytea),'hex')"),
    change("memory_content","t.document_id IN (@documents) AND t.content<>''","content=''").key("document_id"),
    // Receipts reference (wid,id) permanently. Keep identity and ownership
    // for replay, never the document's metadata, body or source information.
    change("memory_documents","t.id IN (@documents) AND (t.status<>'deleted' OR t.title<>'[已遗忘]' OR t.summary<>'' OR t.page_slug IS NOT NULL
        OR t.source_json<>'{}' OR t.storage_key<>'' OR t.content_hash<>encode(sha256(''::bytea),'hex')
        OR t.book_id IS NOT NULL OR t.page_order<>0 OR t.access_level<>'L3')",
        "status='deleted',title='[已遗忘]',summary='',page_slug=NULL,book_id=NULL,page_order=0,access_level='L3',
         storage_key='',source_json='{}',content_hash=encode(sha256(''::bytea),'hex'),
         version=t.version+(t.status='active')::int,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint").key("id"),
    change("kb_books","(t.id IN (@kbBooks) OR t.id IN (@matchedKbBooks)) AND (t.status<>'deleted' OR t.title<>'[已遗忘]' OR t.description<>'' OR t.index_document_id IS NOT NULL OR t.slug<>'redacted-'||substr(encode(sha256(convert_to(t.id,'UTF8')),'hex'),1,16)) AND NOT EXISTS(SELECT FROM app.memory_documents d WHERE d.wid=t.wid AND d.book_id=t.id AND d.status='active')",
        "status='deleted',title='[已遗忘]',description='',slug='redacted-'||substr(encode(sha256(convert_to(t.id,'UTF8')),'hex'),1,16),index_document_id=NULL,version=t.version+1,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint"),
    change("kb_books","t.status='active' AND t.id IN (@matchedKbBooks) AND (t.title<>'[已遗忘]' OR t.description<>'' OR t.slug<>'redacted-'||substr(encode(sha256(convert_to(t.id,'UTF8')),'hex'),1,16))",
        "title='[已遗忘]',description='',slug='redacted-'||substr(encode(sha256(convert_to(t.id,'UTF8')),'hex'),1,16),version=t.version+1,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint").named("book_metadata"),
    change("kb_books","t.index_document_id IN (@documents)",
        "index_document_id=(SELECT id FROM app.memory_documents d WHERE d.wid=t.wid AND d.book_id=t.id AND d.status='active' AND d.id NOT IN (@documents) ORDER BY page_order,created_at,legacy_seq LIMIT 1),version=t.version+1,updated_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint").named("book_index"),
    change("session_checkpoint","t.conversation_id IN (@conversations) AND (t.summary_id IS NOT NULL OR t.first_kept<>0
        OR EXISTS(SELECT FROM app.conversation_inputs i WHERE i.id=ANY(t.pending_input_ids) AND i.task_id IN (@tasks)))",
        "summary_id=NULL,first_kept=0,privacy_epoch=(SELECT privacy_epoch+1 FROM app.sync_head),
         pending_input_ids=ARRAY(SELECT unnest(t.pending_input_ids) EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id IN (@tasks))"),
    change("chat_dispatch","t.task_id IN (@tasks) AND t.stream_text<>''","stream_text=''"),
    change("tasks","t.id IN (@tasks) AND (t.objective IS DISTINCT FROM '[已遗忘]' OR t.result_summary IS DISTINCT FROM '[已遗忘]')",
        "objective='[已遗忘]',result_summary='[已遗忘]'").key("id"),
    change("runtime_input_deliveries","t.input_id IN (SELECT id FROM app.conversation_inputs WHERE task_id IN (@tasks)) AND (t.status<>'discarded' OR t.consumed_at IS NOT NULL)",
        "status='discarded',consumed_at=NULL"),
    change("conversation_inputs","t.task_id IN (@tasks) AND (t.status<>'discarded' OR t.content_json<>'{}' OR t.discarded_reason IS DISTINCT FROM 'privacy')",
        "content_json='{}',status='discarded',discarded_reason='privacy'"),
    change("transcript","t.task_id IN (@tasks) AND (t.content<>'[已遗忘]' OR t.stream_progress IS NOT NULL)","content='[已遗忘]',stream_progress=NULL"),
    change("agent_journal","t.task_id IN (@tasks) AND (t.objective IS DISTINCT FROM '[已遗忘]' OR t.result IS DISTINCT FROM '[已遗忘]')",
        "objective='[已遗忘]',result='[已遗忘]'"),
    change("a2a_messages","(t.parent_task_id IN (@tasks) OR t.child_task_id IN (@tasks)) AND (t.payload<>'{}' OR t.result IS NOT NULL)",
        "payload='{}',result=NULL"),
    change("tool_calls","t.task_id IN (@tasks) AND (t.arguments_json<>'{}' OR t.canonical_envelope<>'{}' OR t.result_json IS DISTINCT FROM 'null'
        OR t.authorization_snapshot_json IS NOT NULL OR t.result_artifact_id IS NOT NULL OR t.retention_stage<>2)",
        "arguments_json='{}',canonical_envelope='{}',result_json='null',authorization_snapshot_json=NULL,result_artifact_id=NULL,retention_stage=2"),
    change("agent_topic_inputs","(t.task_id IN (@tasks) OR t.message_id IN (@messages)) AND (t.content<>'[已遗忘]' OR t.status='pending')",
        "content='[已遗忘]',status=CASE WHEN t.status='pending' THEN 'cancelled' ELSE t.status END"),
    change("session_event","t.kind NOT IN ('session_start','branch','redaction') AND (t.source_ref IN (@messages) OR t.source_ref IN (SELECT 'message:'||v FROM (@messages) m(v))
        OR EXISTS(SELECT FROM app.chat_provenance p WHERE p.task_id IN (@tasks) AND p.conversation_id=t.conversation_id AND p.event_id=t.event_id)
        OR (t.conversation_id IN (@conversations) AND (t.kind IN ('summary','handover') OR NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=t.conversation_id AND p.event_id=t.event_id))))",
        "source_ref=NULL,kind='redaction',payload=jsonb_build_object('event_ids',jsonb_build_array(t.event_id),'reason','forgotten','privacy_epoch',(SELECT privacy_epoch+1 FROM app.sync_head))"),
    remove("pending_tool","t.conversation_id IN (@conversations) AND EXISTS(SELECT FROM app.session_event e WHERE e.wid=t.wid AND e.conversation_id=t.conversation_id AND e.event_id=t.event_id AND e.kind='redaction')"),
    change("message","t.id IN (@messages) AND t.content IS DISTINCT FROM '[已遗忘]'","content='[已遗忘]'").key("id"),
];
