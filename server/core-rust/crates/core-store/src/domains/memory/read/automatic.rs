//! Select the page before reading any references. All membership checks are
//! set joins over the page and its dependencies, never rescans per result.
use super::*;

pub(in crate::domains::memory) enum Access {
    Bot,
    Agent { external: bool },
}

pub(in crate::domains::memory) fn keys(param: &str) -> String {
    format!("SELECT DISTINCT app.current_wid() AS wid,unnest({param}::text[]) AS id")
}

const AGENT_RIGHTS: &str = r#"
 blocked(wid,id) AS (
    SELECT wid,topic_id FROM app.user_topic_access WHERE wid=app.current_wid()
     AND (role='none' OR (principal<>'*' AND (role='reader' OR task_id<>'' OR quote<>'')))
    UNION SELECT t.wid,t.topic_id FROM app.assistant_topics t JOIN blocked p ON p.wid=t.wid AND p.id=t.parent_id
 ), denied(wid,id) AS (
    SELECT wid,id FROM blocked
    UNION SELECT t.wid,t.parent_id FROM app.assistant_topics t JOIN denied d ON d.wid=t.wid AND d.id=t.topic_id
      WHERE t.parent_id IS NOT NULL
 )
"#;

// Hash each authorized source once, irrespective of how many facts cite it.
// The map is a scalar InitPlan. A missing or malformed reference fails closed.
const VERIFIED_REFS: &str = r#"
    jsonb_array_length(m.refs_json::jsonb)>0 AND NOT EXISTS (
        SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref
        WHERE (
            ((SELECT msgs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
             AND ((SELECT msgs FROM source_hashes)->(ref->>'id')->>0=$3 OR m.bot_id<>$3 OR m.topic_owner='user'))
            OR
            ((SELECT briefs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
             AND ((SELECT briefs FROM source_hashes)->(ref->>'id')->>0=$3 OR m.bot_id<>$3 OR m.topic_owner='user'))
        ) IS NOT TRUE
    )
"#;

const BOT_FILTER: &str = r#"
 WHERE b.status<>'deleted' AND coalesce(((SELECT jsonb_object_agg(id,allowed) FROM
    (SELECT id,bool_and(readable) allowed FROM memory_rights WHERE wid=app.current_wid() GROUP BY id) r)->>m.id)::boolean,m.bot_id=$3)
 AND EXISTS(SELECT FROM app.assistant_memory_settings WHERE wid=app.current_wid() AND bot_id=$3 AND enabled=1)
"#;

const AGENT_FILTER: &str = r#"
 JOIN app.assistant_memory_settings s ON s.wid=b.wid AND s.bot_id=b.id AND s.enabled=1
 WHERE b.status='active' AND m.sensitivity='normal' AND coalesce(t.sensitivity,'normal')='normal'
 AND t.role IS DISTINCT FROM 'container'
 AND NOT EXISTS(SELECT FROM denied d WHERE d.wid=m.wid AND d.id=m.id)
 AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN blocked x ON x.wid=e.wid AND x.id=e.topic_id
     WHERE e.wid=m.wid AND e.memory_id=m.id)
 AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='bots' AND h.ids ? b.id)
"#;

// Containers are returned only when there is at least one child and every
// child is a permitted leaf. An inaccessible child cannot leak its summary.
const CONTAINERS: &str = r#"
 UNION ALL
 SELECT c.wid,c.id FROM eligible c
 WHERE NOT $2 AND c.role='container' AND c.overview_stale=0
 AND (SELECT jsonb_object_agg(parent_id,complete) FROM (
   SELECT parent_id,bool_and(coalesce((SELECT ids FROM leaf_keys) ? topic_id,false)) complete
   FROM children GROUP BY parent_id) children_ok) @> jsonb_build_object(c.id,true)
"#;

pub(in crate::domains::memory) fn authorized(seed: &str, access: Access, exact: &str) -> String {
    let (rights, policy, containers, verified, extra) = match access {
        Access::Bot => (
            TOPIC_CTES,
            BOT_FILTER.to_string(),
            CONTAINERS,
            VERIFIED_REFS.to_string(),
            "'assertedBy',m.asserted_by,'sensitivity',m.sensitivity,'role',m.role,'anchor',m.anchor,'parent',m.parent_id,'summary',m.summary,'special',m.special",
        ),
        Access::Agent { external } => {
            let mut policy = AGENT_FILTER.to_string();
            if external {
                policy.push_str(" AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.wid=m.wid AND x.bot_id=m.bot_id)");
            }
            (
                AGENT_RIGHTS,
                policy,
                "",
                VERIFIED_REFS.replace("$3", "m.bot_id"),
                "'source','assistant','botName',m.bot_name",
            )
        }
    };
    let suppression = match access {
        Access::Bot => "permitted",
        Access::Agent { .. } => "visible",
    };
    format!(
        r#"WITH RECURSIVE {SOURCES}, {rights},
      requested AS MATERIALIZED ({seed}),
      targets AS MATERIALIZED (
        SELECT wid,id FROM requested
        UNION SELECT e.wid,e.topic_id FROM requested r JOIN LATERAL (
          SELECT wid,topic_id FROM app.assistant_topic_evidence a WHERE a.wid=r.wid AND a.memory_id=r.id OFFSET 0
        ) e ON true WHERE NOT {exact}
      ), children AS MATERIALIZED (
        SELECT c.wid,c.topic_id,c.parent_id FROM targets r JOIN LATERAL (
          SELECT wid,topic_id,parent_id FROM app.assistant_topics a WHERE a.wid=r.wid AND a.parent_id=r.id OFFSET 0
        ) c ON true
      ), evidence AS MATERIALIZED (
        SELECT e.wid,e.topic_id,e.memory_id FROM targets r JOIN LATERAL (
          SELECT wid,topic_id,memory_id FROM app.assistant_topic_evidence a WHERE a.wid=r.wid AND a.topic_id=r.id OFFSET 0
        ) e ON true
      ), needed AS MATERIALIZED (
        SELECT wid,id FROM targets UNION SELECT wid,topic_id FROM children UNION SELECT wid,memory_id FROM evidence
      ), eligible AS MATERIALIZED (
        SELECT m.*,t.owner AS topic_owner,t.role,t.overview_stale,t.parent_id,t.summary,t.aliases_json,t.anchor,t.special,
               coalesce(to_jsonb(b)->>'name',b.id) AS bot_name
        FROM needed n
        JOIN LATERAL (SELECT * FROM app.assistant_memories a WHERE a.wid=n.wid AND a.id=n.id LIMIT 1) m ON true
        JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
        LEFT JOIN LATERAL (SELECT * FROM app.assistant_topics a WHERE a.wid=m.wid AND a.topic_id=m.id LIMIT 1) t ON true
        {policy}
        AND b.owner_user_id=$1 AND m.status='active' AND m.kind IN ('topic','fact','experience')
        AND EXISTS(SELECT FROM app.workspace_memory_settings WHERE wid=app.current_wid() AND id=1 AND enabled=1)
        AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
      ), source_ids AS MATERIALIZED (
        SELECT DISTINCT ref->>'id' AS id FROM eligible m CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) ref
        WHERE m.role IS DISTINCT FROM 'container'
      ), source_hashes AS MATERIALIZED (
        SELECT
          (SELECT jsonb_object_agg(s.id,jsonb_build_array(s.bot_id,encode(sha256(convert_to(s.content,'UTF8')),'hex')))
           FROM originals s WHERE s.id=ANY(ARRAY(SELECT id FROM source_ids))) AS msgs,
          (SELECT jsonb_object_agg('episode:'||e.id,jsonb_build_array(e.bot_id,encode(sha256(convert_to(e.body,'UTF8')),'hex')))
           FROM episodes e WHERE e.id=ANY(ARRAY(SELECT substr(id,9) FROM source_ids WHERE starts_with(id,'episode:')))) AS briefs
      ), leaves AS MATERIALIZED (
        SELECT wid,id FROM eligible m WHERE role IS DISTINCT FROM 'container' AND {verified}
      ), leaf_keys AS MATERIALIZED (
        SELECT coalesce(jsonb_object_agg(id,true),'{{}}') ids FROM leaves
      ), permitted AS MATERIALIZED (
        SELECT wid,id FROM leaves {containers}
      ), visible AS MATERIALIZED (
        SELECT wid,id FROM permitted
        EXCEPT SELECT e.wid,e.topic_id FROM evidence e WHERE NOT ((SELECT ids FROM leaf_keys) ? e.memory_id)
      ), winners AS MATERIALIZED (
        SELECT wid,id FROM requested INTERSECT SELECT wid,id FROM visible
        EXCEPT SELECT e.wid,e.memory_id FROM evidence e
          WHERE NOT {exact} AND (SELECT jsonb_object_agg(id,true) FROM {suppression}) ? e.topic_id
      )
      SELECT m.wid,m.id,m.title,m.content,m.version,m.updated_at,
         jsonb_build_object('botId',m.bot_id,'kind',m.kind,'refs',m.refs_json::jsonb,'aliases',m.aliases_json::jsonb,{extra}) extra
      FROM eligible m WHERE (SELECT jsonb_object_agg(id,true) FROM winners) ? m.id"#
    )
}

// Keyset pagination preserves ordering when a whole raw page is rejected.
// No raw candidate or cursor crosses the repository boundary.
#[derive(Default)]
pub(in crate::domains::memory) struct Page {
    pub ids: Vec<String>,
    cursor: Option<(bool, i64, String)>,
}
impl Page {
    pub(in crate::domains::memory) async fn next<M: Send>(
        &mut self,
        tx: &mut PgTx<M>,
        query: CandidateQuery<'_>,
    ) -> Result<bool> {
        let CandidateQuery {
            ids,
            grams,
            agent,
            any,
            message,
            missing,
        } = query;
        let restrict = if any {
            ""
        } else if grams.is_empty() {
            "AND m.id=ANY($1)"
        } else if agent {
            "AND m.id IN (SELECT unnest($1::text[]) UNION SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind IN ('memory','topic-alias') AND gram=ANY($2))"
        } else {
            "AND (cardinality($1)=0 OR m.id=ANY($1)) AND m.id IN (SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind='memory' AND gram=ANY($2))"
        };
        let boost = if agent { "m.id=ANY($1)" } else { "false" };
        let absent = if missing.is_some() {
            "AND NOT EXISTS(SELECT FROM app.memory_vectors v WHERE v.wid=m.wid AND v.kind='memory' AND v.ref_id=m.id AND v.model=$7 AND ($8=0 OR v.dims=$8)) AND trim(m.title||m.content)<>''"
        } else {
            ""
        };
        let sql=format!("WITH params AS (SELECT $1::text[],$2::text[],$3::boolean,$4::bigint,$5::text,$6::text,$7::text,$8::bigint)
         SELECT ({boost}) AS priority,m.updated_at,m.id FROM app.assistant_memories m
         WHERE m.wid=app.current_wid() AND m.status='active' AND m.kind IN ('topic','fact','experience') {restrict} {absent}
          AND ($6 IS NULL OR m.refs_json::jsonb @>jsonb_build_array(jsonb_build_object('id',$6::text)))
          AND ($3 IS NULL OR ({boost})<$3 OR (({boost})=$3 AND (m.updated_at<$4 OR (m.updated_at=$4 AND m.id>$5))))
         ORDER BY priority DESC,m.updated_at DESC,m.id LIMIT 512");
        let (model, dims) = missing.unwrap_or_default();
        let rows: Vec<(bool, i64, String)> = sqlx::query_as(&sql)
            .bind(ids)
            .bind(grams)
            .bind(self.cursor.as_ref().map(|r| r.0))
            .bind(self.cursor.as_ref().map(|r| r.1))
            .bind(self.cursor.as_ref().map(|r| &r.2))
            .bind(message)
            .bind(model)
            .bind(dims as i64)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
        self.cursor = rows.last().cloned();
        self.ids = rows.into_iter().map(|r| r.2).collect();
        Ok(self.ids.len() == 512)
    }
}
pub(in crate::domains::memory) struct CandidateQuery<'a> {
    pub ids: &'a [String],
    pub grams: &'a [String],
    pub agent: bool,
    pub any: bool,
    pub message: Option<&'a str>,
    pub missing: Option<(&'a str, usize)>,
}

impl PgRead {
    // This two-stage walk is confined to one repeatable-read snapshot.
    // Authorization runs once per bounded key page. Only permitted keys
    // reach the byte fetch, whose page size also respects vector width.
    pub(in crate::domains::memory) async fn automatic_vectors(
        &mut self,
        owner: &str,
        bot: &str,
        public: bool,
        exact: bool,
        access: Access,
        query: &Vector,
    ) -> Result<Vec<(f64, String)>> {
        const WINDOW: i64 = 2048;
        let live = authorized("SELECT wid,id FROM vector_page", access, "$4");
        let sql = format!(
            r#"WITH vector_page AS MATERIALIZED (
             SELECT wid,ref_id AS id FROM app.memory_vectors
             WHERE wid=app.current_wid() AND kind='memory' AND model=$5 AND dims=$6 AND ref_id>$7
             ORDER BY ref_id LIMIT $8
          ), params AS (SELECT $3::text), live AS ({live})
          SELECT max(id),count(*),ARRAY(SELECT id FROM live) FROM vector_page"#
        );
        let stride = (524288 / query.values.len().max(1)).clamp(1, 256);
        let mut after = String::new();
        let mut top = Vec::new();
        loop {
            let (next, count, allowed): (Option<String>, i64, Vec<String>) = sqlx::query_as(&sql)
                .bind(owner)
                .bind(public)
                .bind(bot)
                .bind(exact)
                .bind(&query.model)
                .bind(query.values.len() as i64)
                .bind(&after)
                .bind(WINDOW)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
            for ids in allowed.chunks(stride) {
                let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
                    "SELECT ref_id,vector FROM app.memory_vectors WHERE wid=app.current_wid()
                     AND kind='memory' AND ref_id=ANY($1) AND model=$2 AND dims=$3 LIMIT 256",
                )
                .bind(ids)
                .bind(&query.model)
                .bind(query.values.len() as i64)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                top.extend(
                    rows.into_iter()
                        .filter_map(|(key, raw)| similarity(&query.values, &raw).map(|v| (v, key))),
                );
                top.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                top.truncate(60);
            }
            if count < WINDOW {
                break;
            }
            after = next.ok_or(CoreError::Internal)?;
        }
        Ok(top)
    }
}
