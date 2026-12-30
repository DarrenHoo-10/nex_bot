use super::*;

mod automatic;
pub(super) use automatic::{Access, CandidateQuery, Page, authorized, keys};

pub(super) const SOURCES: &str = r#"
 hidden AS MATERIALIZED (
   SELECT kind,jsonb_object_agg(id,true) ids FROM app.memory_blocked
   WHERE kind IN ('memories','bots','episodes') AND EXISTS(SELECT FROM app.memory_forget_rules WHERE wid=app.current_wid() AND status<>'completed')
   GROUP BY kind
 ), public_chat AS (
    SELECT conversation_id FROM app.agent_topics WHERE audience='public'
    UNION ALL SELECT c.conversation_id FROM app.agent_topic_children c JOIN app.agent_topics t
    ON t.conversation_id=c.root_conversation_id AND t.audience='public'
    WHERE NOT EXISTS(SELECT FROM app.agent_topics x WHERE x.conversation_id=c.conversation_id)
 ), pending_references AS MATERIALIZED (
    SELECT jsonb_object_agg(ref.id,true) AS ids
    FROM app.memory_pending_reviews r CROSS JOIN LATERAL
       jsonb_array_elements_text(r.message_ids) ref(id)
    WHERE ref.id IS NOT NULL
 ), episodes AS NOT MATERIALIZED (
   SELECT e.*,concat_ws(E'\n',e.title,e.summary,e.open_items,e.refs_json,e.detail_json) AS body
   FROM app.conversation_episodes e JOIN app.bots b ON b.wid=e.wid AND b.id=e.bot_id
   WHERE b.owner_user_id=$1 AND b.status<>'deleted'
    AND NOT EXISTS(SELECT FROM hidden h WHERE (h.kind='episodes' AND h.ids ? e.id) OR (h.kind='bots' AND h.ids ? e.bot_id))
    AND NOT EXISTS(SELECT FROM app.conversations c WHERE c.wid=e.wid AND c.id=e.conversation_id AND c.status='deleted')
    AND (NOT $2 OR e.conversation_id IN (SELECT conversation_id FROM public_chat))
    -- A withdrawn event can belong to a task or transcript whose original
    -- message lies outside the episode's wall clock interval.
    AND NOT EXISTS(SELECT FROM app.session_event x WHERE x.wid=e.wid AND x.conversation_id=e.conversation_id
      AND x.event_id=ANY(e.archive_events) AND x.kind='redaction')
    AND NOT EXISTS(SELECT FROM app.chat_erase_batch p WHERE p.wid=e.wid AND p.scope=e.conversation_id
      AND p.kind='event' AND p.ids && e.archive_events)
    -- A copied message can have no task. D07 keeps the page until it
    -- tombstones the body, even when D27 has finished an empty review.
    AND NOT EXISTS(SELECT FROM app.message m
     WHERE m.wid=e.wid AND m.conversation_id=e.conversation_id
       AND m.created_ms BETWEEN e.started_at AND e.ended_at
       AND (((m.archive_redaction IS NOT NULL OR m.deleted_ms IS NOT NULL OR m.content IN ('[已遗忘]','[已替换]')
           OR (m.task_id IS NOT NULL AND EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id)))
           AND (m.archive_redaction IS NULL OR (e.archive_omissions->>m.id) IS DISTINCT FROM m.archive_redaction))
         OR (m.archive_redaction LIKE 'image:%' AND m.task_id IS NOT NULL AND EXISTS(
             SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id))
         OR m.id IN (SELECT id FROM app.chat_hidden_messages)
         OR (SELECT ids FROM pending_references) ? m.id
         OR EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=m.wid
             AND ((p.kind='messages' AND p.target_id=m.id) OR (p.kind='tasks' AND p.target_id=m.task_id)))))
 ), originals AS NOT MATERIALIZED (
   SELECT m.id,m.content,m.bot_id,m.created_at,m.role FROM app.chat_visible m JOIN app.bots b ON b.wid=app.current_wid() AND b.id=m.bot_id
    WHERE m.owner_user_id=$1 AND b.owner_user_id=$1 AND b.status<>'deleted' AND m.content NOT IN ('[已遗忘]','[已替换]')
    AND NOT EXISTS(SELECT FROM app.memory_pending_targets h WHERE h.wid=app.current_wid() AND h.kind='messages' AND h.target_id=m.id)
    AND NOT EXISTS(SELECT FROM app.memory_pending_targets h WHERE h.wid=app.current_wid() AND h.kind='tasks' AND h.target_id=m.task_id)
    AND (NOT $2 OR m.conversation_id IN (SELECT conversation_id FROM public_chat))
    AND ((SELECT ids FROM pending_references) ? m.id) IS NOT TRUE
 )
"#;
// Keep the primary-key probe inside the scalar subquery, and extract non-leakproof
// jsonb/substr fields behind OFFSET 0 so PostgreSQL pushes s.id=r.ref_id and
// e.id=r.ep_id past the runtime RLS security barrier onto primary-key indexes.
pub(super) const VERIFIED: &str = r#"
  (jsonb_array_length(m.refs_json::jsonb)>0 AND NOT EXISTS(
   SELECT FROM (
     SELECT ref->>'id' AS ref_id, ref->>'hash' AS ref_hash,
            starts_with(ref->>'id','episode:') AS is_ep,
            substr(ref->>'id',9) AS ep_id
     FROM jsonb_array_elements(m.refs_json::jsonb) ref
     OFFSET 0
   ) r
   WHERE (SELECT 1 FROM originals s WHERE s.id=r.ref_id
     AND (s.bot_id=$3 OR m.bot_id<>$3 OR t.owner='user')
     AND encode(sha256(convert_to(s.content,'UTF8')),'hex')=r.ref_hash LIMIT 1) IS NULL
   AND CASE WHEN r.is_ep THEN
     (SELECT 1 FROM episodes e WHERE e.id=r.ep_id
     AND (e.bot_id=$3 OR m.bot_id<>$3 OR t.owner='user')
     AND encode(sha256(convert_to(e.body,'UTF8')),'hex')=r.ref_hash LIMIT 1) IS NULL
   ELSE true END))
"#;
pub(super) const NOTE: &str = r#"
 SELECT n.id,n.title,n.content,n.version,n.updated_at,
  jsonb_build_object('scope',n.scope,'projectKey',n.project_key,'botId',n.bot_id,'kind',n.kind,
    'tags',n.tags_json::jsonb,'sourceKind',n.source_kind,'sourceRef',n.source_ref,'sensitivity',n.sensitivity,
    'status',n.status,'supersededBy',n.superseded_by,'contentHash',n.content_hash,'createdAt',n.created_at) extra
 FROM app.workspace_memories n
 WHERE n.wid=app.current_wid() AND n.workspace_id='personal' AND n.owner_user_id=$1 AND n.status='active'
 AND n.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')
 AND NOT $2 AND (
   (n.scope='bot' AND n.bot_id=$3 AND $3<>'' AND NOT $10)
   OR (n.scope='workspace' AND NOT $10)
   OR (n.scope='project' AND (n.project_key=$9 OR ($9 IS NULL AND $11 AND NOT $10))))
 AND (n.source_ref NOT LIKE 'doc:%' OR EXISTS(SELECT FROM app.memory_documents d
   WHERE (n.source_ref='doc:'||d.id OR starts_with(n.source_ref,'doc:'||d.id||':')) AND "#;
const DOCUMENT: &str = r#"
 SELECT d.id,d.title,c.content,d.version,d.updated_at,
 jsonb_build_object('scope',d.scope,'botId',d.bot_id,'accessLevel',d.access_level,
 'generated',coalesce(d.source_json::jsonb->>'origin','')='nexagent-decisions' OR coalesce(d.source_json::jsonb->>'generatedBy','')='nexagent-decisions',
 'bookId',d.book_id,'summary',d.summary,'contentHash',d.content_hash,'pageSlug',d.page_slug,
 'bookSlug',(SELECT k.slug FROM app.kb_books k WHERE k.wid=d.wid AND k.id=d.book_id AND k.owner_user_id=$1 AND k.status='active' AND k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks'))) extra
 FROM app.memory_documents d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
 WHERE (d.scope='workspace' OR EXISTS(SELECT FROM app.bots b WHERE b.id=d.bot_id AND b.owner_user_id=$1 AND b.status<>'deleted')) AND "#;
pub(super) fn permitted_memories() -> String {
    select(Pool::Memory, true).replace("$12", "true")
}
fn select(pool: Pool, exact: bool) -> String {
    match pool {
        Pool::Note => format!("{NOTE} {DOCUMENT_VISIBLE}))"),
        Pool::Document => format!("{DOCUMENT} {DOCUMENT_VISIBLE}"),
        Pool::Message => format!(
            "WITH {SOURCES} SELECT id,role title,content,1::bigint AS version,created_at updated_at,'{{}}'::jsonb extra FROM originals WHERE bot_id=$3"
        ),
        Pool::Episode => format!(
            "WITH {SOURCES} SELECT id,title,{} AS content,1::bigint AS version,ended_at updated_at,jsonb_build_object('conversationId',conversation_id) extra FROM episodes WHERE bot_id=$3",
            if exact { "body" } else { "summary" }
        ),
        Pool::Memory => authorized(
            "SELECT wid,id FROM app.assistant_memories WHERE wid=app.current_wid() AND status='active'",
            Access::Bot,
            "$12",
        ),
    }
}
pub(super) fn posting_keys(query: Option<&str>) -> Vec<String> {
    let terms = query.map(query_terms).unwrap_or_default();
    let needles = if terms.long.is_empty() {
        terms.short
    } else {
        terms.long
    };
    let mut keys = Vec::new();
    for t in &needles {
        let key = t.chars().take(3).collect::<String>();
        if key.chars().count() < 2
            || key
                .chars()
                .any(|c| !c.is_ascii() && c.is_alphabetic() && !('㐀'..='鿿').contains(&c))
        {
            keys.clear();
            break;
        }
        keys.push(key);
    }
    keys
}
const PARAMS: &str = "WITH params AS (SELECT $1::text,$2::boolean,$3::text,$4::text[],$5::text,$6::bigint,$7::text,$8::bigint,$9::text,$10::boolean,$11::boolean,$12::boolean,$13::text[],$14::text,$15::boolean,$16::text)";
type DbRow = (
    String,
    String,
    String,
    i64,
    i64,
    Value,
    Option<Vec<u8>>,
    Option<String>,
);

impl<M: Send> PgTx<M> {
    async fn visible_sql(
        &mut self,
        reader: &Reader<'_>,
        pool: Pool,
        filter: &Filter<'_>,
    ) -> Result<Option<String>> {
        self.check_owner(reader.owner)?;
        if !reader.bot.is_empty() {
            self.memory_bot(reader.owner, reader.bot).await?;
        }
        if matches!(pool, Pool::Memory | Pool::Episode | Pool::Message)
            && (!reader.search_allowed || reader.bot.is_empty())
        {
            return Ok(None);
        }
        if pool == Pool::Note && !reader.bot.is_empty() && !reader.search_allowed {
            return Ok(None);
        }
        let mut body = select(pool, filter.exact);
        if matches!(self.context().principal(), Principal::ExternalBot(_))
            && !matches!(pool, Pool::Document | Pool::Note)
        {
            return Ok(None);
        }
        if pool == Pool::Document {
            let has_books: bool = val!(self, "SELECT to_regclass('app.kb_books') IS NOT NULL");
            if has_books {
                body.push_str(" AND (d.book_id IS NULL OR EXISTS(SELECT FROM app.kb_books k WHERE k.wid=d.wid AND k.id=d.book_id AND k.status='active' AND k.owner_user_id=d.owner_user_id AND (NOT $15 OR k.scope='workspace')))");
            } else {
                body.push_str(" AND d.book_id IS NULL");
            }
            if filter.unified
                || matches!(
                    self.context().principal(),
                    Principal::Device(_) | Principal::ExternalBot(_)
                )
            {
                if filter.project_only {
                    return Ok(None);
                }
                body.push_str(" AND d.scope='workspace' AND d.id NOT LIKE 'nexagent-%' AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions' AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'");
            }
        }
        if pool == Pool::Note {
            // The note and its source document share one erasure set. In a
            // read-only repeatable snapshot, an empty barrier can never gain
            // a rule. Avoid planning its recursive graph on every retrieval.
            // Writers still resolve the barrier in the statement reading data.
            let clear: bool = val!(self,"SELECT current_setting('transaction_read_only')='on'
                AND current_setting('transaction_isolation')='repeatable read'
                AND NOT EXISTS(SELECT FROM app.memory_forget_rules WHERE wid=app.current_wid() AND status<>'completed')");
            let blocked = if clear {
                "SELECT NULL::text kind,NULL::text id WHERE false"
            } else {
                "SELECT kind,id FROM app.memory_blocked WHERE kind IN ('workspaceMemories','documents')"
            };
            body = format!(
                "WITH note_blocked AS MATERIALIZED ({blocked}) {}",
                body.replace("app.memory_blocked", "note_blocked")
            );
            if filter.unified || matches!(self.context().principal(), Principal::ExternalBot(_)) {
                body.push_str(" AND n.sensitivity='normal'");
            }
            if matches!(
                self.context().principal(),
                Principal::Device(_) | Principal::ExternalBot(_)
            ) {
                body.push_str(" AND n.scope<>'bot'");
            }
            if filter.include_superseded
                && filter.ids.len() == 1
                && matches!(self.context().principal(), Principal::Device(_))
            {
                body = body.replace("n.status='active'", "n.status IN ('active','superseded')");
            }
            body.push_str(" AND ($16 IS NULL OR n.kind=$16)");
        }
        Ok(Some(body))
    }
    pub async fn memory_rows(
        &mut self,
        reader: &Reader<'_>,
        pool: Pool,
        filter: &Filter<'_>,
        limit: i64,
    ) -> Result<Vec<Row>> {
        let Some(body) = self.visible_sql(reader, pool, filter).await? else {
            return Ok(vec![]);
        };
        let grams = posting_keys(filter.query);
        if pool == Pool::Note && !grams.is_empty() && filter.ids.is_empty() {
            // For selective grams, start with an index-only probe and pass
            // concrete primary keys to the authorization query. A frequent
            // gram must keep the complete search and global ordering.
            let ids: Vec<String> = vals!(
                self,
                "SELECT ref FROM app.memory_posting WHERE wid=app.current_wid()
                    AND kind='workspace_memory' AND gram=ANY($1) LIMIT 513",
                &grams
            );
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            if ids.len() <= 512 {
                let current = Filter {
                    ids: &ids,
                    ..*filter
                };
                return self.hydrate(reader, pool, &current, limit, body, &[]).await;
            }
        }
        if pool == Pool::Memory {
            let mut page = Page::default();
            let limit = limit.clamp(0, 512);
            let mut rows = Vec::new();
            while (rows.len() as i64) < limit {
                let more = page
                    .next(
                        self,
                        CandidateQuery {
                            ids: filter.ids,
                            grams: &grams,
                            agent: false,
                            any: filter.ids.is_empty() && grams.is_empty(),
                            message: None,
                            missing: filter.model.filter(|_| filter.missing_vector),
                        },
                    )
                    .await?;
                if page.ids.is_empty() {
                    break;
                }
                let body = authorized(&keys("$4"), Access::Bot, "$12");
                let current = Filter {
                    ids: &page.ids,
                    ..*filter
                };
                rows.extend(
                    self.hydrate(reader, pool, &current, limit - rows.len() as i64, body, &[])
                        .await?,
                );
                if !more {
                    break;
                }
            }
            return Ok(rows);
        }
        self.hydrate(reader, pool, filter, limit, body, &grams)
            .await
    }
    async fn hydrate(
        &mut self,
        reader: &Reader<'_>,
        pool: Pool,
        filter: &Filter<'_>,
        limit: i64,
        body: String,
        keys: &[String],
    ) -> Result<Vec<Row>> {
        // The first trigram of every long term is a necessary condition.
        // Exact substring and frequency are checked on the live fields.
        let candidates = if keys.is_empty() || pool == Pool::Message {
            ""
        } else if pool == Pool::Document {
            "AND l.id IN (SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind IN ('document','body') AND gram=ANY($13))"
        } else {
            "AND l.id IN (SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind=$7 AND gram=ANY($13))"
        };
        // Typed parameters are shared by the individual source queries. Reuse
        // the same predicate when opening references and after every model call.
        let vector = filter.model.is_some() && !filter.metadata_only && !filter.missing_vector;
        let projection = if filter.metadata_only {
            "l.id,l.title,''::text,l.version,l.updated_at,'{}'::jsonb,NULL::bytea,NULL::text"
        } else if vector {
            "l.id,l.title,l.content,l.version,l.updated_at,l.extra,v.vector,v.content_hash"
        } else {
            "l.id,l.title,l.content,l.version,l.updated_at,l.extra,NULL::bytea,NULL::text"
        };
        let missing = if filter.missing_vector {
            "AND (SELECT 1 FROM app.memory_vectors v WHERE v.wid=app.current_wid() AND v.ref_id=l.id AND v.kind=$7 AND v.model=$5 AND ($6=0 OR v.dims=$6) LIMIT 1) IS NULL AND trim(l.title||l.content)<>''"
        } else {
            ""
        };
        // Fetch vectors by key only after the visible page is bounded. Avoid
        // joining the vector table at all on ordinary lists and lexical reads.
        let join = if vector {
            "LEFT JOIN LATERAL (SELECT x.vector,x.content_hash FROM app.memory_vectors x
             WHERE x.wid=app.current_wid() AND x.ref_id=l.id AND x.kind=$7 AND x.model=$5 AND ($6=0 OR x.dims=$6) LIMIT 1) v ON true"
        } else {
            ""
        };
        let ids = if filter.ids.is_empty() {
            "true"
        } else {
            "l.id=ANY($4)"
        };
        let sql = format!(
            "{PARAMS}, live AS ({body})
           SELECT {projection}
           FROM (SELECT * FROM live l WHERE {ids} {candidates} {missing}
             ORDER BY l.updated_at DESC,l.id LIMIT $8) l {join}
           ORDER BY l.updated_at DESC,l.id"
        );
        let (model, dims) = filter.model.unwrap_or(("", 0));
        let rows: Vec<DbRow> = sqlx::query_as(&sql)
            .bind(reader.owner)
            .bind(reader.public)
            .bind(reader.bot)
            .bind(filter.ids)
            .bind(model)
            .bind(dims as i64)
            .bind(pool.key())
            .bind(limit.clamp(0, 512))
            .bind(filter.project)
            .bind(filter.project_only)
            .bind(filter.all)
            .bind(filter.exact)
            .bind(keys)
            .bind("")
            .bind(
                filter.unified
                    || matches!(
                        self.context().principal(),
                        Principal::Device(_) | Principal::ExternalBot(_)
                    ),
            )
            .bind(filter.kind)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, title, content, version, updated, extra, vector, vector_hash)| Row {
                    pool,
                    id,
                    title,
                    content,
                    version,
                    updated,
                    extra,
                    vector,
                    vector_hash,
                },
            )
            .collect())
    }
    pub async fn memory_detail(
        &mut self,
        reader: &Reader<'_>,
        key: &str,
        from: Option<i64>,
    ) -> Result<Value> {
        self.check_owner(reader.owner)?;
        if !reader.bot.is_empty() {
            self.memory_bot(reader.owner, reader.bot).await?;
        }
        if matches!(
            self.context().principal(),
            Principal::Device(_) | Principal::ExternalBot(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        let sql=format!("SELECT jsonb_build_object('id',d.id,'title',d.title,'scope',d.scope,'botId',d.bot_id,'version',d.version,'updatedAt',d.updated_at,'content',c.content,'previous',
    (SELECT jsonb_build_object('version',v.version,'title',v.title,'content',v.content)
      FROM app.memory_document_versions v WHERE v.document_id=d.id AND v.wid=d.wid AND v.version<d.version
      AND $4::bigint<>0 AND NOT $2 AND $5='' AND {HISTORY_VISIBLE}
      ORDER BY (v.version=$4) DESC,v.version DESC LIMIT 1))
    FROM app.memory_documents d JOIN app.memory_content c ON c.document_id=d.id WHERE d.id=$3 AND {DOCUMENT_VISIBLE}
    AND (d.scope='workspace' OR EXISTS(SELECT FROM app.bots b WHERE b.id=d.bot_id AND b.owner_user_id=$1 AND b.status<>'deleted'))");
        opt!(
            self,
            &sql,
            reader.owner,
            reader.public,
            key,
            from.unwrap_or(-1),
            reader.bot
        )
        .ok_or(CoreError::Legacy {
            status: 404,
            message: "记忆不存在或已撤回".into(),
            code: None,
        })
    }
}
impl PgRead {
    /// No body, source quotation, snippet or embedding may enter model context.
    pub async fn memory_index(
        &mut self,
        reader: &Reader<'_>,
        project: Option<&str>,
    ) -> Result<Vec<Value>> {
        let mut result = vec![];
        for pool in [Pool::Note, Pool::Memory, Pool::Document, Pool::Episode] {
            result.extend(
                self.memory_rows(
                    reader,
                    pool,
                    &Filter {
                        project,
                        metadata_only: true,
                        unified: reader.bot.is_empty(),
                        ..Default::default()
                    },
                    50,
                )
                .await?
                .iter()
                .map(Row::header),
            );
        }
        Ok(result)
    }
}

impl PgRead {
    pub async fn superseded_count(&mut self, owner: &str) -> Result<i64> {
        self.check_owner(owner)?;
        Ok(val!(self,"SELECT count(*) FROM app.workspace_memories WHERE status='superseded' AND owner_user_id=$1 AND scope<>'bot' AND workspace_id='personal'
     AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')",owner))
    }
}

impl<M: Send> PgTx<M> {
    /// Work spawned from a public topic (including nested jobs or A2A calls)
    /// keeps that audience. Missing group membership data cannot grant privacy.
    pub async fn task_memory_reader<'a>(
        &mut self,
        owner: &'a str,
        bot: &'a str,
        task: &str,
        allowed: bool,
    ) -> Result<Reader<'a>> {
        self.memory_bot(owner, bot).await?;
        let public:Option<bool>=opt!(self,"WITH RECURSIVE lineage AS(
      SELECT id,conversation_id FROM app.tasks WHERE id=$1 AND bot_id=$2 AND owner_user_id=$3 AND ended_at IS NULL
       AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='tasks') AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$1)
      UNION SELECT p.id,p.conversation_id FROM lineage l LEFT JOIN app.a2a_messages a ON a.child_task_id=l.id
       LEFT JOIN app.agent_jobs j ON j.conversation_id=l.conversation_id JOIN app.tasks p ON p.id=coalesce(a.parent_task_id,j.origin_task_id)
    ) SELECT bool_or(coalesce(own.audience,root.audience,'private')='public'
       OR (o.task_id IS NOT NULL AND (g.id IS NULL OR EXISTS(
        SELECT FROM app.group_members m JOIN app.bots b ON m.bot_id=b.id WHERE m.group_id=o.group_id AND b.status='active'
          AND coalesce(m.external_join,0)>=0))))
      FROM lineage l LEFT JOIN app.agent_topics own ON own.conversation_id=l.conversation_id
      LEFT JOIN app.agent_topic_children child ON child.conversation_id=l.conversation_id
      LEFT JOIN app.agent_topics root ON root.conversation_id=child.root_conversation_id
      LEFT JOIN app.group_task_origins o ON o.task_id=l.id AND o.execution=1 LEFT JOIN app.native_groups g ON g.id=o.group_id
      HAVING count(*)>0",task,bot,owner);
        Ok(Reader {
            owner,
            bot,
            public: public.ok_or(CoreError::Forbidden)?,
            search_allowed: allowed,
        })
    }
    /// D26's owner-only bookshelf receives no unverified or stale quotation.
    pub async fn library_materials(&mut self, owner: &str) -> Result<(bool, Vec<Value>)> {
        self.check_owner(owner)?;
        if !matches!(
            self.context().principal(),
            Principal::User(_) | Principal::Job(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        self.library_visible_materials(owner, None).await
    }

    // Called only after the public library check or the scoped D22 check.
    pub(super) async fn library_visible_materials(
        &mut self,
        owner: &str,
        bound: Option<&[String]>,
    ) -> Result<(bool, Vec<Value>)> {
        let enabled = self.memory_settings(owner).await?["enabled"] == 1;
        let sql=format!("WITH {SOURCES}, candidates AS MATERIALIZED (
      SELECT m.*,t.owner AS topic_owner,t.sensitivity AS topic_sensitivity,
       coalesce(to_jsonb(b)->>'name',b.id) AS name
      FROM app.assistant_memories m JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
      WHERE m.wid=app.current_wid() AND m.status='active' AND b.status<>'deleted' AND b.owner_user_id=$1
        AND m.kind IN ('topic','fact','experience') AND t.role IS DISTINCT FROM 'container'
        AND ($5::text[] IS NULL OR (
          'memory:'||m.id=ANY($5) AND m.sensitivity='normal' AND t.sensitivity IS DISTINCT FROM 'restricted'
          AND NOT EXISTS(SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref
              WHERE (('message:'||(ref->>'id'))=ANY($5)) IS NOT TRUE)))
        AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
        AND jsonb_array_length(m.refs_json::jsonb)>0
     ), source_ids AS MATERIALIZED (
       SELECT DISTINCT ref->>'id' AS id
       FROM candidates m CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) ref
     ), source_hashes AS MATERIALIZED (
       SELECT
         (SELECT jsonb_object_agg(s.id,jsonb_build_array(s.bot_id,encode(sha256(convert_to(s.content,'UTF8')),'hex')))
          FROM originals s WHERE s.id=ANY(ARRAY(SELECT id FROM source_ids))) AS msgs,
         (SELECT jsonb_object_agg('episode:'||e.id,jsonb_build_array(e.bot_id,encode(sha256(convert_to(e.body,'UTF8')),'hex')))
          FROM episodes e WHERE e.id=ANY(ARRAY(SELECT substr(id,9) FROM source_ids WHERE starts_with(id,'episode:')))) AS briefs
     ), valid AS MATERIALIZED (
       SELECT m.* FROM candidates m
       WHERE NOT EXISTS(
         SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref
         WHERE (
           ((SELECT msgs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
            AND ((SELECT msgs FROM source_hashes)->(ref->>'id')->>0=m.bot_id OR m.topic_owner='user'))
           OR
           ((SELECT briefs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
            AND ((SELECT briefs FROM source_hashes)->(ref->>'id')->>0=m.bot_id OR m.topic_owner='user'))
         ) IS NOT TRUE
       )
     ), current_material AS (
       SELECT v.* FROM valid v WHERE NOT EXISTS(
        SELECT FROM app.assistant_topic_evidence e LEFT JOIN valid f ON f.wid=e.wid AND e.memory_id=f.id
        WHERE e.wid=v.wid AND e.topic_id=v.id AND (f.id IS NULL OR f.kind='topic' OR (v.topic_owner='bot' AND v.bot_id<>f.bot_id)
         OR (f.kind='experience' AND (v.bot_id<>f.bot_id OR v.topic_owner='user'))))
     )
     SELECT jsonb_build_object('item',jsonb_build_object('id','memory:'||v.id,'kind',v.kind,'title',v.title,'content',v.content,
        'updatedAt',v.updated_at,'scope',CASE WHEN v.sensitivity='restricted' OR v.topic_sensitivity='restricted'
           OR EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN valid f ON f.wid=e.wid AND f.id=e.memory_id WHERE e.wid=v.wid AND e.topic_id=v.id AND f.sensitivity='restricted')
           THEN 'restricted' WHEN v.topic_owner='user' THEN 'workspace' ELSE 'bot' END,
        'assistants',jsonb_build_array(v.name),'origin',CASE WHEN v.kind='topic' THEN 'summary' WHEN v.asserted_by='user' THEN 'user' ELSE 'assistant' END,
        'evidence',coalesce((SELECT jsonb_agg(jsonb_build_object('content',f.content,'updatedAt',f.updated_at,'assistant',f.name,'origin',CASE WHEN f.asserted_by='user' THEN 'user' ELSE 'assistant' END)
           ORDER BY e.added_at DESC,e.legacy_seq DESC) FROM app.assistant_topic_evidence e JOIN valid f ON f.wid=e.wid AND f.id=e.memory_id WHERE e.wid=v.wid AND e.topic_id=v.id),'[]')),
        'botId',v.bot_id,'contributor',v.name,'aboutUser',coalesce(v.about='user',false),'createdAt',v.created_at,'version',v.version,'refs',v.refs_json::jsonb,
        'evidence',coalesce((SELECT jsonb_agg(jsonb_build_object('item',jsonb_build_object('id','memory:'||f.id,'title',f.title,'kind',f.kind,'content',f.content,'updatedAt',f.updated_at),'refs',f.refs_json::jsonb,'botId',f.bot_id,'version',f.version,'evidence','[]'::jsonb) ORDER BY e.legacy_seq DESC)
        FROM app.assistant_topic_evidence e JOIN valid f ON f.wid=e.wid AND f.id=e.memory_id WHERE e.wid=v.wid AND e.topic_id=v.id),'[]'))
        FROM current_material v WHERE NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN current_material t ON t.wid=e.wid AND t.id=e.topic_id WHERE e.wid=v.wid AND e.memory_id=v.id)
        AND ($3::bigint IS NULL OR v.updated_at<$3 OR (v.updated_at=$3 AND v.id>$4))
        ORDER BY v.updated_at DESC,v.id LIMIT 256");
        let mut results = vec![];
        let mut after: Option<(i64, String)> = None;
        loop {
            let batch: Vec<Value> = vals!(
                self,
                &sql,
                owner,
                false,
                after.as_ref().map(|x| x.0),
                after.as_ref().map(|x| &x.1),
                bound
            );
            if let Some(v) = batch.last() {
                after = Some((
                    v["item"]["updatedAt"].as_i64().ok_or(CoreError::Internal)?,
                    string(&v["item"], "id")
                        .strip_prefix("memory:")
                        .ok_or(CoreError::Internal)?
                        .to_owned(),
                ));
            }
            let done = batch.len() < 256;
            results.extend(batch);
            if done {
                break;
            }
        }
        Ok((enabled, results))
    }
}

impl<M: Send> PgTx<M> {
    /// Only expose versions behind a current, authorized note. A stale id must
    /// never be a shortcut into the history of a purged note or its mirrors.
    pub async fn device_note(&mut self, owner: &str, key: &str) -> Result<Value> {
        let row = self
            .memory_rows(
                &Reader::owner(owner),
                Pool::Note,
                &Filter {
                    ids: &[key.to_owned()],
                    all: true,
                    include_superseded: true,
                    ..Default::default()
                },
                1,
            )
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;
        let mut item = row.item();
        let mut versions:Vec<Value>=vals!(self,"SELECT jsonb_build_object('version',v.version,'title',v.title,'content',v.content,'tags',v.tags_json::jsonb,'contentHash',v.content_hash,'actor',v.actor,'createdAt',v.created_at)
    FROM app.workspace_memory_versions v JOIN app.workspace_memories n ON n.id=v.memory_id AND n.wid=v.wid
    WHERE n.id=$1 AND n.owner_user_id=$2 AND n.scope<>'bot' AND n.status IN ('active','superseded') ORDER BY v.version DESC LIMIT 20",key,owner);
        let mut size = 0;
        let keep = versions
            .iter()
            .take_while(|v| {
                let first = size == 0;
                size += v.to_string().len();
                first || size <= 128 * 1024
            })
            .count();
        versions.truncate(keep);
        let previous: Vec<String> = vals!(
            self,
            "SELECT id FROM app.workspace_memories WHERE superseded_by=$1 AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories') AND owner_user_id=$2 AND scope<>'bot' AND status='superseded' ORDER BY id LIMIT 80",
            key,
            owner
        );
        let count: i64 = val!(
            self,
            "SELECT count(*) FROM app.workspace_memory_versions WHERE memory_id=$1",
            key
        );
        item["versionsTotal"] = json!(count);
        item["versionsTruncated"] = json!(count > versions.len() as i64);
        item["versions"] = json!(versions);
        let previous_total: i64 = val!(
            self,
            "SELECT count(*) FROM app.workspace_memories WHERE superseded_by=$1 AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories') AND owner_user_id=$2 AND scope<>'bot' AND status='superseded'",
            key,
            owner
        );
        item["supersedesTotal"] = json!(previous_total);
        item["supersedesIds"] = json!(previous);
        Ok(json!({"item":item}))
    }
}

impl PgRead {
    pub async fn expand_memory_container(
        &mut self,
        reader: &Reader<'_>,
        row: &mut Row,
    ) -> Result<()> {
        if row.pool != Pool::Memory
            || row.extra["role"] != "container"
            || reader.public
            || !reader.search_allowed
        {
            return Ok(());
        }
        self.memory_bot(reader.owner, reader.bot).await?;
        let visible = permitted_memories();
        let sql=format!("WITH visible AS ({visible})
         SELECT jsonb_build_object('id',c.id,'title',c.title,'summary',c.extra->>'summary','total',count(*) OVER())
         FROM visible c JOIN visible p ON p.id=c.extra->>'parent' WHERE p.id=$4 AND p.extra->>'role'='container'
         ORDER BY (SELECT count(DISTINCT u.task_id) FROM app.assistant_memory_uses u WHERE u.message_id IN (SELECT r->>'id' FROM jsonb_array_elements(c.extra->'refs') r)) DESC,c.updated_at DESC,c.id LIMIT 20");
        let children: Vec<Value> = vals!(self, &sql, reader.owner, false, reader.bot, &row.id);
        if children.is_empty() {
            return Err(CoreError::NotFound);
        }
        let total = children[0]["total"].as_u64().unwrap_or_default();
        if row.extra["special"] == "about_me" {
            let about: Vec<String> = vals!(
                self,
                "SELECT '- '||v FROM app.assistant_core_memory c CROSS JOIN LATERAL jsonb_array_elements_text(c.content::jsonb->'about') v WHERE c.scope='workspace' AND c.bot_id='' AND NOT EXISTS(SELECT FROM app.memory_blocked WHERE kind='bots' AND id=$1)",
                reader.bot
            );
            row.content = about.join("\n");
        }
        row.content.push_str(&if total > 20 {
            format!("\n子主题（共 {total} 个，列出召回最多、最近更新的 20 个）：")
        } else {
            format!("\n子主题（{total} 个）：")
        });
        for c in children {
            row.content.push_str(&format!(
                "\n- {} — {} (memory:{})",
                string(&c, "title"),
                string(&c, "summary"),
                string(&c, "id")
            ));
        }
        Ok(())
    }
}

impl PgRead {
    /// Intersect memberships with both sides of the live ACL before ranking.
    pub async fn routing_members(
        &mut self,
        r: &Reader<'_>,
        targets: &[String],
    ) -> Result<Vec<(String, String, String)>> {
        if !r.search_allowed
            || r.bot.is_empty()
            || matches!(
                self.context().principal(),
                Principal::Device(_) | Principal::ExternalBot(_)
            )
        {
            return Ok(vec![]);
        }
        self.memory_bot(r.owner, r.bot).await?;
        let sql=format!("WITH topics AS ({}),docs AS ({}),ep AS ({})
           SELECT t.extra->>'parent',a.kind,a.ref_id FROM app.assistant_topic_members a JOIN topics t ON t.id=a.topic_id AND t.extra->>'parent' IS NOT NULL
           WHERE a.bot_id=$3 AND a.ref_id=ANY($4) AND ((a.kind='document' AND EXISTS(SELECT FROM docs d WHERE d.id=a.ref_id AND (d.extra->>'bookId' IS NULL OR EXISTS(SELECT FROM app.kb_books k WHERE k.id=d.extra->>'bookId' AND k.owner_user_id=$1 AND k.status='active'))))
           OR (a.kind='episode' AND EXISTS(SELECT FROM ep e WHERE e.id=a.ref_id)))
           ORDER BY a.ref_id,a.kind,a.topic_id LIMIT 2048",permitted_memories(),select(Pool::Document,false),select(Pool::Episode,false));
        sqlx::query_as(&sql)
            .bind(r.owner)
            .bind(r.public)
            .bind(r.bot)
            .bind(targets)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}

/// Only ids and vectors cross the database boundary during the dense scan.
/// Each returned id is still a candidate, never proof of permission. Read
/// the winning rows through memory_rows again and verify the input hash.
impl PgRead {
    pub async fn memory_vector_ids(
        &mut self,
        reader: &Reader<'_>,
        pool: Pool,
        filter: &Filter<'_>,
        query: &Vector,
    ) -> Result<Vec<String>> {
        let Some(body) = self.visible_sql(reader, pool, filter).await? else {
            return Ok(vec![]);
        };
        if pool == Pool::Memory {
            return Ok(self
                .automatic_vectors(
                    reader.owner,
                    reader.bot,
                    reader.public,
                    filter.exact,
                    Access::Bot,
                    query,
                )
                .await?
                .into_iter()
                .take(50)
                .map(|(_, id)| id)
                .collect());
        }
        let sql = format!(
            "{PARAMS},live AS ({body})
          SELECT v.ref_id,v.vector FROM app.memory_vectors v
          WHERE v.wid=app.current_wid() AND v.kind=$7 AND v.model=$5 AND v.dims=$6 AND v.ref_id>$14
           AND (SELECT 1 FROM live l WHERE l.id=v.ref_id LIMIT 1) IS NOT NULL
          ORDER BY v.ref_id LIMIT $8"
        );
        let mut after = String::new();
        let mut top = vec![];
        // Bound each network page by both item count and vector width.
        let page = (524288 / query.values.len().max(1)).clamp(1, 256);
        loop {
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(&sql)
                .bind(reader.owner)
                .bind(reader.public)
                .bind(reader.bot)
                .bind(filter.ids)
                .bind(&query.model)
                .bind(query.values.len() as i64)
                .bind(pool.key())
                .bind(page as i64)
                .bind(filter.project)
                .bind(filter.project_only)
                .bind(filter.all)
                .bind(filter.exact)
                .bind(Vec::<String>::new())
                .bind(&after)
                .bind(
                    filter.unified
                        || matches!(
                            self.context().principal(),
                            Principal::Device(_) | Principal::ExternalBot(_)
                        ),
                )
                .bind(filter.kind)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            let done = rows.len() < page;
            for (key, bytes) in rows {
                after.clone_from(&key);
                if let Some(score) = similarity(&query.values, &bytes) {
                    top.push((score, key));
                }
            }
            top.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            top.truncate(50);
            if done {
                break;
            }
        }
        Ok(top.into_iter().map(|(_, id)| id).collect())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn memory_counts(
        &mut self,
        reader: &Reader<'_>,
        pool: Pool,
        filter: &Filter<'_>,
    ) -> Result<Value> {
        let Some(body) = self.visible_sql(reader, pool, filter).await? else {
            return Ok(json!({"active":0,"embedded":0,"projects":[]}));
        };
        let body = if pool == Pool::Memory {
            authorized(
                "SELECT wid,id FROM app.assistant_memories WHERE wid=app.current_wid() AND status='active' AND bot_id=$3 AND (cardinality($4)=0 OR id=ANY($4))",
                Access::Bot,
                "$12",
            )
        } else {
            body
        };
        let by = match pool {
            Pool::Note => "coalesce(l.extra->>'projectKey','(workspace)')",
            Pool::Memory => "l.extra->>'kind'",
            _ => "'all'::text",
        };
        let grouped = if pool == Pool::Memory {
            "AND l.extra->>'botId'=$3"
        } else {
            ""
        };
        let sql=format!("{PARAMS},live AS ({body}),stats AS (
         SELECT {by} AS key,count(*) AS active,count(v.ref_id) AS embedded
         FROM live l LEFT JOIN app.memory_vectors v ON v.wid=app.current_wid() AND v.kind=$7 AND v.ref_id=l.id AND v.model=$5 AND ($6=0 OR v.dims=$6)
         WHERE (cardinality($4)=0 OR l.id=ANY($4)) {grouped} GROUP BY 1)
         SELECT jsonb_build_object('active',coalesce(sum(active),0),'embedded',coalesce(sum(embedded),0),
           'projects',coalesce((SELECT jsonb_agg(jsonb_build_object('projectKey',key,'active',active,'embedded',embedded) ORDER BY active DESC,key)
             FROM (SELECT * FROM stats ORDER BY active DESC,key LIMIT 30) p),'[]')) FROM stats");
        let (model, dims) = filter.model.unwrap_or(("", 0));
        Ok(val!(
            self,
            &sql,
            reader.owner,
            reader.public,
            reader.bot,
            filter.ids,
            model,
            dims as i64,
            pool.key(),
            0i64,
            filter.project,
            filter.project_only,
            filter.all,
            filter.exact,
            Vec::<String>::new(),
            "",
            filter.unified
                || matches!(
                    self.context().principal(),
                    Principal::Device(_) | Principal::ExternalBot(_)
                ),
            filter.kind
        ))
    }
}
