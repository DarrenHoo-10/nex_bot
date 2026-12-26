use super::*;
use core_domain::legacy_crypto::WorkspaceCipher;
use read::{SOURCES, VERIFIED};
pub struct AgentScope<'a> {
    pub owner: &'a str,
    pub project: Option<&'a str>,
    pub others: bool,
    pub only: bool,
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
    async fn agent_automatic(&mut self, owner: &str, model: &str, exact: bool) -> Result<Vec<Row>> {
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
        ),eligible AS (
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
        ),visible AS (
           SELECT * FROM eligible m WHERE NOT EXISTS(SELECT FROM app.assistant_topic_evidence e WHERE e.topic_id=m.id AND NOT EXISTS(SELECT FROM eligible r WHERE r.id=e.memory_id))
        ) SELECT m.id,m.title,m.content,m.version,m.updated_at,
           jsonb_build_object('kind',m.kind,'source','assistant','botId',m.bot_id,'botName',m.name,'aliases',m.aliases_json::jsonb,'refs',m.refs_json::jsonb),
           v.vector,v.content_hash
           FROM visible m LEFT JOIN app.memory_vectors v ON v.ref_id=m.id AND v.kind='memory' AND v.model=$3
           WHERE $4 OR NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN visible t ON t.id=e.topic_id WHERE e.memory_id=m.id)
           ORDER BY m.updated_at DESC,m.id"#
        );
        let rows = sqlx::query_as(&sql)
            .bind(owner)
            .bind(false)
            .bind(model)
            .bind(exact)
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

    pub async fn agent_rows(
        &mut self,
        s: &AgentScope<'_>,
        model: Option<(&str, usize)>,
        exact: bool,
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
        let sql=format!("SELECT d.id,d.title,c.content,d.version,d.updated_at,jsonb_build_object(
         'source',CASE WHEN coalesce(p.project_key,k.project_key) IS NULL THEN 'kb' ELSE 'matter' END,
         'projectKey',coalesce(p.project_key,k.project_key),'pageSlug',d.page_slug,'bookSlug',CASE WHEN k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks') THEN k.slug END,'conclusion',d.summary,
         'ongoing',p.ongoing,'open',p.open,'concludedAt',p.concluded_at,'turns',coalesce(p.turns_json::jsonb,'[]'),
         'aliases',coalesce(p.aliases_json::jsonb,'[]'),'absorbed',coalesce(p.absorbed_json::jsonb,'[]')),v.vector,v.content_hash {} {DOCUMENT_VISIBLE}
         ORDER BY (coalesce(p.project_key,k.project_key) IS NOT DISTINCT FROM $3) DESC,d.updated_at DESC,d.id",
         PAGES.replace("WHERE d.scope","LEFT JOIN app.memory_vectors v ON v.kind='document' AND v.model=$6 AND v.ref_id=d.id WHERE d.scope"));
        let docs = sqlx::query_as(&sql)
            .bind(s.owner)
            .bind(false)
            .bind(s.project)
            .bind(s.others)
            .bind(s.only)
            .bind(name)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let docs = candidates(Pool::Document, docs);
        let mut notes = self
            .memory_rows(
                &Reader::owner(s.owner),
                Pool::Note,
                &Filter {
                    project: if s.others { None } else { s.project },
                    all: s.others,
                    project_only: s.only,
                    unified: true,
                    model,
                    ..Default::default()
                },
                i64::MAX,
            )
            .await?;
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
            self.agent_automatic(s.owner, name, exact).await?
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
                .agent_automatic(s.owner, "", true)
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
            let query=format!("WITH {SOURCES} SELECT jsonb_build_object('ref','message:'||x.id,'role',x.role,'content',x.content,'at',x.created_at)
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
            "SELECT bool_and(to_regclass(t) IS NOT NULL) FROM unnest(ARRAY['app.cli_agent_turns','app.cli_agent_sessions','app.group_cli_scope','app.cli_team_workers','app.cli_agent_conversation']) t"
        );
        if !ready {
            return Err(CoreError::MissingService);
        }
        let turn:Value=opt!(self,"SELECT jsonb_build_object('digest',t.digest_json,'at',t.ended_at,'items',coalesce((
            SELECT jsonb_agg(c.body ORDER BY c.seq,c.ts,c.legacy_seq) FROM app.cli_agent_conversation c WHERE c.session_key=t.session_key AND c.turn_id IN (t.turn_id,t.turn_id||':started')),'[]'))
            FROM app.cli_agent_turns t JOIN app.cli_agent_sessions s ON s.key=t.session_key
            WHERE 'cli:'||t.session_key||':'||t.turn_id=$1 AND s.hidden=0 AND t.ended_at IS NOT NULL
            AND NOT EXISTS(SELECT FROM app.group_cli_scope g WHERE g.session_key=t.session_key)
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
