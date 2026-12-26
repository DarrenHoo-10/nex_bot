use super::*;
use crate::domains::library::StoredVector;
use core_domain::legacy_crypto::WorkspaceCipher;
use read::{SOURCES, VERIFIED};
pub struct AgentScope<'a> {
    pub owner: &'a str,
    pub project: Option<&'a str>,
    pub others: bool,
    pub only: bool,
}
#[derive(Default)]
struct Selection<'a> {
    query: Option<&'a str>,
    ids: &'a [String],
    slug: Option<&'a str>,
    message: Option<&'a str>,
    grams: Vec<String>,
}
impl Selection<'_> {
    fn any(&self) -> bool {
        self.grams.is_empty() && (self.ids.is_empty() || self.query.is_some())
    }
}
type Candidate = (
    String,
    String,
    String,
    i64,
    i64,
    Value,
    Option<Vec<u8>>,
    Option<String>,
);
fn candidates(kind: Pool, rows: Vec<Candidate>) -> Vec<Row> {
    rows.into_iter()
        .map(
            |(id, title, content, version, updated, extra, vector, vector_hash)| Row {
                pool: kind,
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
        .collect()
}
const PAGES: &str = r#"
 FROM app.memory_documents d JOIN app.memory_content c ON c.document_id=d.id
 LEFT JOIN app.kb_books k ON k.id=d.book_id
 LEFT JOIN app.matter_pages p ON p.document_id=d.id
 WHERE d.scope='workspace' AND d.id NOT LIKE 'nexagent-%'
 AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'
 AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions'
 AND (d.book_id IS NULL OR (k.owner_user_id=$1 AND k.scope='workspace' AND k.workspace_id='personal' AND k.status='active'))
 AND (p.document_id IS NULL OR (k.id IS NOT NULL AND (k.project_key IS NULL OR k.project_key=p.project_key)))
 AND ((coalesce(p.project_key,k.project_key) IS NULL AND NOT $5)
    OR (coalesce(p.project_key,k.project_key) IS NOT NULL AND d.page_slug<>'index'
      AND ($4 OR coalesce(p.project_key,k.project_key)=$3)))
 AND "#;

impl PgRead {
    pub async fn auto_titles(&mut self, owner: &str, project: Option<&str>) -> Result<Vec<Value>> {
        self.check_owner(owner)?;
        if self.memory_settings(owner).await?["enabled"] != 1 {
            return Ok(Vec::new());
        }
        let mut result: Vec<_> = self
            .memory_rows(
                &Reader::owner(owner),
                Pool::Note,
                &Filter {
                    metadata_only: true,
                    unified: true,
                    kind: Some("rule"),
                    project,
                    ..Default::default()
                },
                12,
            )
            .await?
            .iter()
            .map(Row::header)
            .collect();
        if let Some(project) = project {
            let query=format!("SELECT jsonb_build_object('title',d.title,'ref','memory:'||d.id) {PAGES} {DOCUMENT_VISIBLE}
                AND p.ongoing AND p.concluded_at>=$6 ORDER BY p.concluded_at DESC,d.id LIMIT 5");
            let ongoing: Vec<Value> = vals!(
                self,
                &query,
                owner,
                false,
                project,
                false,
                true,
                now() - 21 * 86400000
            );
            result.extend(ongoing);
        }
        Ok(result)
    }
    async fn automatic_sql(&mut self) -> Result<String> {
        let external: bool = val!(self, "SELECT to_regclass('app.external_bots') IS NOT NULL");
        let internal = if external {
            "AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.bot_id=m.bot_id)"
        } else {
            ""
        };
        let verified = VERIFIED.replace("$3", "m.bot_id");
        let sql = format!(
            r#"WITH RECURSIVE {SOURCES},blocked(id) AS (
           SELECT topic_id FROM app.user_topic_access WHERE role='none' OR (principal<>'*' AND (role='reader' OR task_id<>'' OR quote<>''))
           UNION SELECT t.topic_id FROM app.assistant_topics t JOIN blocked p ON p.id=t.parent_id
        ),denied(id) AS (
           SELECT id FROM blocked UNION SELECT t.parent_id FROM app.assistant_topics t JOIN denied d ON d.id=t.topic_id WHERE t.parent_id IS NOT NULL
        ),eligible AS NOT MATERIALIZED (
           SELECT m.*,t.aliases_json,coalesce(to_jsonb(b)->>'name',b.id) AS name
           FROM app.assistant_memories m JOIN app.bots b ON b.id=m.bot_id
           JOIN app.assistant_memory_settings s ON s.bot_id=b.id AND s.enabled=1 LEFT JOIN app.assistant_topics t ON t.topic_id=m.id
           WHERE b.owner_user_id=$1 AND b.status='active' AND m.status='active' AND m.kind IN ('topic','fact','experience')
           AND EXISTS(SELECT FROM app.workspace_memory_settings WHERE enabled=1)
           AND m.sensitivity='normal' AND coalesce(t.sensitivity,'normal')='normal' AND t.role IS DISTINCT FROM 'container'
           AND NOT EXISTS(SELECT FROM denied WHERE id=m.id)
           AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN blocked x ON x.id=e.topic_id WHERE e.memory_id=m.id)
           AND NOT EXISTS(SELECT FROM app.memory_blocked f WHERE (f.kind='memories' AND f.id=m.id) OR (f.kind='bots' AND f.id=b.id))
           {internal} AND {verified}
        ),visible AS NOT MATERIALIZED (
           SELECT * FROM eligible m WHERE NOT EXISTS(SELECT FROM app.assistant_topic_evidence e WHERE e.topic_id=m.id AND NOT EXISTS(SELECT FROM eligible r WHERE r.id=e.memory_id))
        )"#
        );
        Ok(sql)
    }

    async fn agent_automatic(
        &mut self,
        owner: &str,
        model: &str,
        exact: bool,
        filter: &Selection<'_>,
    ) -> Result<Vec<Row>> {
        let visible = self.automatic_sql().await?;
        let candidates_sql = if filter.any() {
            "true"
        } else if filter.grams.is_empty() {
            "m.id=ANY($5)"
        } else {
            "m.id IN (SELECT unnest($5::text[]) UNION SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind IN ('memory','topic-alias') AND gram=ANY($6))"
        };
        let sql = format!(
            r#"{visible}, params AS (SELECT $5::text[],$6::text[]) SELECT m.id,m.title,m.content,m.version,m.updated_at,
           jsonb_build_object('kind',m.kind,'source','assistant','botId',m.bot_id,'botName',m.name,'aliases',m.aliases_json::jsonb,'refs',m.refs_json::jsonb),
           v.vector,v.content_hash
           FROM visible m LEFT JOIN LATERAL (SELECT x.vector,x.content_hash FROM app.memory_vectors x
             WHERE x.wid=app.current_wid() AND x.ref_id=m.id AND x.kind='memory' AND x.model=$3 LIMIT 1) v ON true
           WHERE ($4 OR NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN visible t ON t.id=e.topic_id WHERE e.memory_id=m.id))
           AND {candidates_sql}
           AND ($7::text IS NULL OR m.refs_json::jsonb @>jsonb_build_array(jsonb_build_object('id',$7::text)))
           ORDER BY (m.id=ANY($5)) DESC,m.updated_at DESC,m.id LIMIT 200"#
        );
        let rows = sqlx::query_as(&sql)
            .bind(owner)
            .bind(false)
            .bind(model)
            .bind(exact)
            .bind(filter.ids)
            .bind(&filter.grams)
            .bind(filter.message)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(candidates(Pool::Memory, rows)
            .into_iter()
            .filter(|r| {
                validate_content(&r.title, &r.content).is_ok() && !permission_memory(&r.text())
            })
            .collect())
    }

    #[cfg(test)]
    pub async fn agent_rows(
        &mut self,
        s: &AgentScope<'_>,
        model: Option<(&str, usize)>,
        exact: bool,
    ) -> Result<Vec<Vec<Row>>> {
        self.agent_candidates(s, model, exact, &Selection::default())
            .await
    }
    pub async fn agent_lookup(&mut self, s: &AgentScope<'_>, key: &str) -> Result<Vec<Vec<Row>>> {
        let bare = key.split_once(':').map_or(key, |(_, id)| id);
        self.agent_candidates(
            s,
            None,
            true,
            &Selection {
                ids: &[bare.to_owned(), key.to_owned()],
                slug: Some(key),
                ..Default::default()
            },
        )
        .await
    }
    pub async fn agent_recheck(
        &mut self,
        s: &AgentScope<'_>,
        ids: &[String],
    ) -> Result<Vec<Vec<Row>>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        if ids.len() > 20 {
            return Err(CoreError::Invalid);
        }
        self.agent_candidates(
            s,
            None,
            false,
            &Selection {
                ids,
                ..Default::default()
            },
        )
        .await
    }
    pub async fn agent_search(
        &mut self,
        s: &AgentScope<'_>,
        query: &str,
        v: Option<&Vector>,
        ids: &[String],
    ) -> Result<(Vec<Vec<Row>>, Vec<StoredVector>)> {
        if ids.len() > 60 {
            return Err(CoreError::Invalid);
        }
        let groups = self
            .agent_candidates(
                s,
                v.map(|v| (v.model.as_str(), v.values.len())),
                false,
                &Selection {
                    ids,
                    query: Some(query),
                    grams: read::posting_keys(Some(query)),
                    ..Default::default()
                },
            )
            .await?;
        let Some(v) = v else {
            return Ok((groups, Vec::new()));
        };
        // The CLI scores only matter pieces, not the entire library chunk
        // history. Keep the combined vector and best valid piece per winner.
        let mut pieces = std::collections::HashMap::new();
        for row in groups
            .iter()
            .flatten()
            .filter(|r| r.pool != Pool::Memory && ids.contains(&r.id))
        {
            pieces.insert(row.id.clone(), matter_pieces(row));
        }
        if pieces.is_empty() {
            return Ok((groups, Vec::new()));
        }
        let keys: Vec<_> = pieces.keys().cloned().collect();
        let mut best = std::collections::BTreeMap::new();
        let mut cursor = (String::new(), 0i64);
        let page = (524288 / v.values.len().max(1)).clamp(1, 256);
        loop {
            let batch:Vec<(String,i64,String,Vec<u8>)>=sqlx::query_as("SELECT document_id,piece,content_hash,vector FROM app.matter_vectors WHERE wid=app.current_wid() AND model=$1 AND dims=$2 AND document_id=ANY($3) AND (document_id,piece)>($4,$5) ORDER BY document_id,piece LIMIT $6")
                .bind(&v.model).bind(v.values.len() as i64).bind(&keys).bind(&cursor.0).bind(cursor.1).bind(page as i64).fetch_all(self.connection()).await.map_err(db_error)?;
            let done = batch.len() < page;
            for (id, line, digest, bytes) in batch {
                cursor = (id.clone(), line);
                if pieces
                    .get(&id)
                    .and_then(|p| p.get(line as usize))
                    .is_none_or(|s| hash(s) != digest)
                {
                    continue;
                }
                let Some(score) = similarity(&v.values, &bytes) else {
                    continue;
                };
                let key = (id.clone(), line == 0);
                if best.get(&key).is_none_or(|(old, _)| score > *old) {
                    best.insert(
                        key,
                        (
                            score,
                            StoredVector {
                                id,
                                chunk: -1,
                                line,
                                digest,
                                bytes,
                            },
                        ),
                    );
                }
            }
            if done {
                break;
            }
        }
        Ok((groups, best.into_values().map(|(_, v)| v).collect()))
    }
    async fn agent_candidates(
        &mut self,
        s: &AgentScope<'_>,
        model: Option<(&str, usize)>,
        exact: bool,
        selection: &Selection<'_>,
    ) -> Result<Vec<Vec<Row>>> {
        self.check_owner(s.owner)?;
        if !matches!(
            self.context().principal(),
            Principal::User(_) | Principal::Device(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        if s.only && s.project.is_none() {
            return Err(error("请指定项目"));
        }
        let name = model.map(|m| m.0).unwrap_or_default();
        let candidates_sql = if selection.any() {
            "true"
        } else if selection.slug.is_some() {
            "(d.id=ANY($7) OR d.page_slug=$8 OR (k.slug||'/'||d.page_slug=$8 AND k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks')))"
        } else if selection.grams.is_empty() {
            "d.id=ANY($7)"
        } else {
            "d.id IN (SELECT unnest($7::text[]) UNION SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind IN ('document','body','matter','summary') AND gram=ANY($9))"
        };
        let sql=format!("WITH params AS (SELECT $7::text[],$8::text,$9::text[]) SELECT d.id,d.title,c.content,d.version,d.updated_at,jsonb_build_object(
         'source',CASE WHEN coalesce(p.project_key,k.project_key) IS NULL THEN 'kb' ELSE 'matter' END,
         'projectKey',coalesce(p.project_key,k.project_key),'pageSlug',d.page_slug,'bookSlug',CASE WHEN k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks') THEN k.slug END,'conclusion',d.summary,
         'ongoing',p.ongoing,'open',p.open,'concludedAt',p.concluded_at,'turns',coalesce(p.turns_json::jsonb,'[]'),
         'aliases',coalesce(p.aliases_json::jsonb,'[]'),'absorbed',coalesce(p.absorbed_json::jsonb,'[]')),v.vector,v.content_hash {} {DOCUMENT_VISIBLE}
         AND {candidates_sql}
         ORDER BY (d.id=ANY($7)) DESC,(coalesce(p.project_key,k.project_key) IS NOT DISTINCT FROM $3) DESC,d.updated_at DESC,d.id LIMIT 200",
         PAGES.replace("WHERE d.scope","LEFT JOIN LATERAL (SELECT x.vector,x.content_hash FROM app.memory_vectors x WHERE x.wid=d.wid AND x.kind='document' AND x.model=$6 AND x.ref_id=d.id LIMIT 1) v ON true WHERE d.scope"));
        let docs = sqlx::query_as(&sql)
            .bind(s.owner)
            .bind(false)
            .bind(s.project)
            .bind(s.others)
            .bind(s.only)
            .bind(name)
            .bind(selection.ids)
            .bind(selection.slug)
            .bind(&selection.grams)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let docs = candidates(Pool::Document, docs);
        let scope = Filter {
            project: if s.others { None } else { s.project },
            all: s.others,
            project_only: s.only,
            unified: true,
            model,
            ..Default::default()
        };
        let reader = Reader::owner(s.owner);
        let mut notes = if selection.query.is_some() || selection.ids.is_empty() {
            self.memory_rows(
                &reader,
                Pool::Note,
                &Filter {
                    query: selection.query,
                    ..scope
                },
                200,
            )
            .await?
        } else {
            vec![]
        };
        if !selection.ids.is_empty() {
            let winners = self
                .memory_rows(
                    &reader,
                    Pool::Note,
                    &Filter {
                        ids: selection.ids,
                        ..scope
                    },
                    200,
                )
                .await?;
            for row in winners {
                if !notes.iter().any(|n| n.id == row.id) {
                    notes.push(row);
                }
            }
        }
        if !exact {
            let absorbed: std::collections::HashSet<_> = docs
                .iter()
                .flat_map(|r| r.extra["absorbed"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .collect();
            notes.retain(|r| !absorbed.contains(r.id.as_str()));
        }
        let auto = if s.only {
            vec![]
        } else {
            self.agent_automatic(s.owner, name, exact, selection)
                .await?
        };
        Ok(vec![docs, notes, auto])
    }
}
impl PgRead {
    pub async fn agent_source(
        &mut self,
        s: &AgentScope<'_>,
        key: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        self.check_owner(s.owner)?;
        if !matches!(
            self.context().principal(),
            Principal::Device(_) | Principal::User(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        if let Some(id) = key.strip_prefix("message:") {
            let denied = || error("这条来源消息不能在这里看，请到 NexBot 里查看");
            if s.only {
                return Err(denied());
            }
            let allowed = self
                .agent_automatic(
                    s.owner,
                    "",
                    true,
                    &Selection {
                        message: Some(id),
                        ..Default::default()
                    },
                )
                .await?
                .into_iter()
                .any(|r| {
                    r.extra["refs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|v| v["id"] == id)
                });
            if !allowed {
                return Err(denied());
            }
            let query=format!("WITH {SOURCES} SELECT jsonb_build_object('ref','message:'||x.id,'id',x.id,'botId',x.bot_id,'botName',(SELECT name FROM app.bots b WHERE b.id=x.bot_id),'role',x.role,'content',x.content,'at',x.created_at)
                FROM originals x JOIN app.message m ON x.id=m.id WHERE x.id=$3 AND m.source_key NOT LIKE 'secret-submit:%' AND m.source_key NOT LIKE 'secret-dismiss:%'
                AND trim(x.content)<>'' AND NOT EXISTS(SELECT FROM app.conversations c WHERE c.id=m.conversation_id AND c.status='deleted')");
            let item: Value = opt!(self, &query, s.owner, false, id).ok_or_else(denied)?;
            validate_content("", string(&item, "content")).map_err(|_| denied())?;
            return Ok(item);
        }
        if !key.starts_with("cli:") {
            return Err(error("请提供 cli: 或 message: 来源标识"));
        }
        let denied = || error("这条来源轮次不能在这里看");
        let query=format!("SELECT coalesce(p.project_key,k.project_key) {PAGES} {DOCUMENT_VISIBLE}
            AND EXISTS(SELECT FROM jsonb_array_elements(p.turns_json::jsonb) r WHERE r->>'ref'=$6) ORDER BY (p.project_key=$3) DESC,d.id LIMIT 1");
        let project: String = opt!(
            self, &query, s.owner, false, s.project, s.others, s.only, key
        )
        .ok_or_else(denied)?;
        let ready: bool = val!(
            self,
            "SELECT bool_and(to_regclass(t) IS NOT NULL) FROM unnest(ARRAY['app.cli_agent_turns','app.cli_agent_sessions','app.group_cli_sessions','app.cli_team_workers','app.cli_agent_conversation']) t"
        );
        if !ready {
            return Err(CoreError::MissingService);
        }
        let turn:Value=opt!(self,"SELECT jsonb_build_object('digest',t.digest_json,'at',t.ended_at,'items',coalesce((
            SELECT jsonb_agg(c.body ORDER BY c.seq,c.ts,c.legacy_seq) FROM app.cli_agent_conversation c WHERE c.session_key=t.session_key AND c.turn_id IN (t.turn_id,t.turn_id||':started')),'[]'))
            FROM app.cli_agent_turns t JOIN app.cli_agent_sessions s ON s.key=t.session_key
            WHERE 'cli:'||t.session_key||':'||t.turn_id=$1 AND s.hidden=0 AND t.ended_at IS NOT NULL
            AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.session_key=t.session_key)
            AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.session_key=t.session_key)",key).ok_or_else(denied)?;
        let digest: Value = cipher
            .decrypt_json(string(&turn, "digest"))
            .unwrap_or_default();
        let mut prompt = String::new();
        let mut reply = String::new();
        for text in turn["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let Ok(item) = cipher.decrypt_json::<Value>(text) else {
                continue;
            };
            match string(&item, "kind") {
                "user" if item["queued"] != true => prompt = string(&item, "text").to_owned(),
                "assistant" => reply = string(&item, "text").to_owned(),
                _ => {}
            }
        }
        let digest_only = prompt.is_empty();
        if digest_only {
            prompt = string(&digest, "prompt").to_owned();
        }
        if reply.is_empty() {
            reply = string(&digest, "reply").to_owned();
        }
        if validate_content(key, string(&digest, "prompt")).is_err()
            || validate_content("", &prompt).is_err()
        {
            return Err(denied());
        }
        if validate_content("", &reply).is_err() {
            reply.clear();
        }
        if prompt.trim().is_empty() && reply.trim().is_empty() {
            return Err(denied());
        }
        Ok(
            json!({"ref":key,"projectKey":project,"at":turn["at"],"prompt":clip(&prompt,3000),"reply":clip(&reply,3000),"digestOnly":digest_only}),
        )
    }
}

impl PgRead {
    /// Dense retrieval only projects id/bytes. Derive permitted keys in
    /// SQL, then re-authorize all winners when fetching the candidates.
    pub async fn agent_dense(&mut self, s: &AgentScope<'_>, query: &Vector) -> Result<Vec<String>> {
        self.check_owner(s.owner)?;
        if !matches!(
            self.context().principal(),
            Principal::Device(_) | Principal::User(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        let automatic = self.automatic_sql().await?;
        let notes = format!(
            "{} {DOCUMENT_VISIBLE})) AND n.sensitivity='normal' AND n.scope<>'bot'",
            read::NOTE
        );
        let params = "WITH params AS (SELECT $1::text,$2::boolean,$3::text,$4::boolean,$5::boolean,$6::text,$7::bigint,$8::text,$9::text,$10::boolean,$11::boolean,$12::bigint,$13::bigint)";
        let docs = format!("SELECT d.id {PAGES} {DOCUMENT_VISIBLE}");
        let mut winners = Vec::new();
        let mut top = std::collections::HashMap::<String, f64>::new();
        let limit = (524288 / query.values.len().max(1)).clamp(1, 256);
        // The two indexes have different leading keys. Page each stream in
        // its own index order so no UNION has to sort all remaining vectors.
        for (kind, live) in [
            ("workspace_memory", notes.clone()),
            ("document", docs.clone()),
            ("memory", format!("{automatic} SELECT id FROM visible")),
            (
                "matter",
                format!("SELECT id FROM ({docs}) d UNION ALL SELECT id FROM ({notes}) n"),
            ),
        ] {
            if kind == "memory" && s.only {
                continue;
            }
            let sql = if kind == "matter" {
                format!(
                    "{params}, live AS ({live})
                    SELECT v.document_id,v.vector,v.piece FROM app.matter_vectors v
                    WHERE v.wid=app.current_wid() AND v.model=$6 AND v.dims=$7
                      AND (v.document_id,v.piece)>($8,$13)
                      AND (SELECT 1 FROM live l WHERE l.id=v.document_id LIMIT 1) IS NOT NULL
                    ORDER BY v.document_id,v.piece LIMIT $12"
                )
            } else {
                format!("{params}, live AS ({live})
                    SELECT v.ref_id,v.vector,0::bigint FROM app.memory_vectors v
                    WHERE v.wid=app.current_wid() AND v.kind='{kind}' AND v.model=$6 AND v.dims=$7 AND v.ref_id>$8
                      AND (SELECT 1 FROM live l WHERE l.id=v.ref_id LIMIT 1) IS NOT NULL
                    ORDER BY v.ref_id LIMIT $12")
            };
            let mut after = (String::new(), 0i64);
            loop {
                let rows: Vec<(String, Vec<u8>, i64)> = sqlx::query_as(&sql)
                    .bind(s.owner)
                    .bind(false)
                    .bind(s.project)
                    .bind(s.others)
                    .bind(s.only)
                    .bind(&query.model)
                    .bind(query.values.len() as i64)
                    .bind(&after.0)
                    .bind(if s.others { None } else { s.project })
                    .bind(s.only)
                    .bind(s.others)
                    .bind(limit as i64)
                    .bind(after.1)
                    .fetch_all(self.connection())
                    .await
                    .map_err(db_error)?;
                let done = rows.len() < limit;
                for (key, bytes, piece) in rows {
                    after = (key.clone(), piece);
                    if let Some(score) = similarity(&query.values, &bytes) {
                        let e = top.entry(key).or_insert(score);
                        *e = e.max(score);
                    }
                }
                winners.extend(top.drain().map(|(k, v)| (v, k)));
                winners.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                winners.truncate(60);
                top.extend(winners.drain(..).map(|(v, k)| (k, v)));
                if done {
                    break;
                }
            }
        }
        Ok(top.into_keys().collect())
    }
}
