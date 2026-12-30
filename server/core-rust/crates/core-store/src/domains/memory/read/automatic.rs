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

// Fetch only current refs for the candidate page. Every element contributes
// a vote, including duplicates and malformed refs. IS TRUE turns NULL into a
// rejection before bool_and, and an empty array cannot form a group.
const VERIFIED_REFS: &str = r#"
    page_refs AS MATERIALIZED (
      SELECT m.wid,m.id,m.bot_id,m.topic_owner,r.ref_id,r.ref_hash
      FROM candidates m JOIN LATERAL (
        SELECT ref_id,ref_hash FROM app.assistant_memory_refs
        WHERE wid=m.wid AND memory_id=m.id AND history_version IS NULL OFFSET 0
      ) r ON true
    ), source_ids AS MATERIALIZED (
      SELECT DISTINCT ref_id AS id FROM page_refs WHERE ref_id IS NOT NULL
    ), source_hashes AS MATERIALIZED (
      SELECT
        (SELECT jsonb_object_agg(s.id,jsonb_build_array(s.bot_id,s.content_hash))
         FROM originals s WHERE s.id=ANY(ARRAY(SELECT id FROM source_ids))) AS msgs,
        (SELECT jsonb_object_agg('episode:'||e.id,jsonb_build_array(e.bot_id,e.content_hash))
         FROM episodes e WHERE e.id=ANY(ARRAY(SELECT substr(id,9) FROM source_ids WHERE starts_with(id,'episode:')))) AS briefs
    ), leaves AS MATERIALIZED (
      SELECT m.wid,m.id FROM page_refs m GROUP BY m.wid,m.id
      HAVING bool_and((
        ((SELECT msgs FROM source_hashes)->m.ref_id->>1=m.ref_hash
         AND ((SELECT msgs FROM source_hashes)->m.ref_id->>0=$3 OR m.bot_id<>$3 OR m.topic_owner='user'))
        OR
        ((SELECT briefs FROM source_hashes)->m.ref_id->>1=m.ref_hash
         AND ((SELECT briefs FROM source_hashes)->m.ref_id->>0=$3 OR m.bot_id<>$3 OR m.topic_owner='user'))
      ) IS TRUE)
    )
"#;

pub(in crate::domains::memory) fn owner_verified_refs() -> String {
    VERIFIED_REFS.replace("$3", "m.bot_id")
}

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
   SELECT parent_id,bool_and(coalesce((SELECT ids FROM complete_keys) ? topic_id,false)) complete
   FROM children GROUP BY parent_id) children_ok) @> jsonb_build_object(c.id,true)
"#;

// An exact check needs grants for the candidates *and* every user topic
// that cites one of them, even outside the selected page. Limit only the
// roots, never the ancestor walk (sensitivity propagates beyond grant depth).
// Reuse TOPIC_CTES so the order of grants and the cycle guard stay identical.
fn scoped_rights() -> String {
    TOPIC_CTES
        .replace("active_topics AS (", "active_topics AS NOT MATERIALIZED (")
        .replace(
            "FROM active_topics",
            "FROM active_topics WHERE topic_id=ANY(ARRAY(
                SELECT id FROM needed
                UNION SELECT e.topic_id FROM needed n JOIN LATERAL (
                  SELECT topic_id FROM app.assistant_topic_evidence
                  WHERE wid=n.wid AND memory_id=n.id OFFSET 0
                ) e ON true))",
        )
        .replace(
            "JOIN active_topics p ON p.wid=a.wid AND p.topic_id=a.parent_id",
            "JOIN LATERAL (SELECT * FROM active_topics p
               WHERE p.wid=a.wid AND p.topic_id=a.parent_id LIMIT 1) p ON true",
        )
        .replace(
            "WHERE e.wid=app.current_wid()",
            "WHERE e.wid=app.current_wid() AND e.memory_id=ANY(ARRAY(SELECT id FROM needed))",
        )
}

// Append to the caller's WITH RECURSIVE after SOURCES. Only keys and
// authorization inputs cross the materialization boundary. Callers needing
// headers or resident text can fetch those by winner key after authorization.
pub(super) fn exact_keys(seed: &str) -> String {
    graph(seed, Access::Bot, "true", true)
}

fn graph(seed: &str, access: Access, exact: &str, keys_only: bool) -> String {
    let (rights, policy, containers, verified) = match access {
        Access::Bot => (
            if keys_only {
                scoped_rights()
            } else {
                TOPIC_CTES.to_owned()
            },
            BOT_FILTER.to_string(),
            CONTAINERS,
            VERIFIED_REFS.to_string(),
        ),
        Access::Agent { external } => {
            let mut policy = AGENT_FILTER.to_string();
            if external {
                policy.push_str(" AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.wid=m.wid AND x.bot_id=m.bot_id)");
            }
            (AGENT_RIGHTS.to_owned(), policy, "", owner_verified_refs())
        }
    };
    let suppression = match access {
        Access::Bot => "permitted",
        Access::Agent { .. } => "visible",
    };
    let (memory, topic, fields) = if keys_only {
        (
            "wid,id,bot_id,status,kind",
            "owner,role,overview_stale",
            "m.wid,m.id,m.bot_id,t.owner AS topic_owner,t.role,t.overview_stale",
        )
    } else {
        (
            "*",
            "*",
            "m.*,t.owner AS topic_owner,t.role,t.overview_stale,t.parent_id,t.summary,t.aliases_json,t.anchor,t.special,
               coalesce(to_jsonb(b)->>'name',b.id) AS bot_name",
        )
    };
    format!(
        r#"requested AS MATERIALIZED ({seed}),
      targets AS MATERIALIZED (
        SELECT wid,id FROM requested
        UNION SELECT e.wid,e.topic_id FROM requested r JOIN LATERAL (
          SELECT wid,topic_id FROM app.assistant_topic_evidence a WHERE a.wid=r.wid AND a.memory_id=r.id OFFSET 0
        ) e ON true WHERE NOT {exact}
      ), children AS MATERIALIZED (
        SELECT c.wid,c.topic_id,c.parent_id FROM targets r JOIN LATERAL (
          SELECT wid,topic_id,parent_id FROM app.assistant_topics a WHERE a.wid=r.wid AND a.parent_id=r.id OFFSET 0
        ) c ON true
      ), reviewed AS MATERIALIZED (
        SELECT wid,id FROM targets UNION SELECT wid,topic_id FROM children
      ), evidence AS MATERIALIZED (
        SELECT e.wid,e.topic_id,e.memory_id FROM reviewed r JOIN LATERAL (
          SELECT wid,topic_id,memory_id FROM app.assistant_topic_evidence a WHERE a.wid=r.wid AND a.topic_id=r.id OFFSET 0
        ) e ON true
      ), needed AS MATERIALIZED (
        SELECT wid,id FROM targets UNION SELECT wid,topic_id FROM children UNION SELECT wid,memory_id FROM evidence
      ), {rights}, eligible AS MATERIALIZED (
        SELECT {fields}
        FROM needed n
        JOIN LATERAL (SELECT {memory} FROM app.assistant_memories a WHERE a.wid=n.wid AND a.id=n.id LIMIT 1) m ON true
        JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
        LEFT JOIN LATERAL (SELECT {topic} FROM app.assistant_topics a WHERE a.wid=m.wid AND a.topic_id=m.id LIMIT 1) t ON true
        {policy}
        AND b.owner_user_id=$1 AND m.status='active' AND m.kind IN ('topic','fact','experience')
        AND EXISTS(SELECT FROM app.workspace_memory_settings WHERE wid=app.current_wid() AND id=1 AND enabled=1)
        AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
      ), candidates AS (
        SELECT wid,id,bot_id,topic_owner FROM eligible WHERE role IS DISTINCT FROM 'container'
      ), {verified}, leaf_keys AS MATERIALIZED (
        SELECT coalesce(jsonb_object_agg(id,true),'{{}}') ids FROM leaves
      ), complete_leaves AS MATERIALIZED (
        SELECT wid,id FROM leaves
        EXCEPT SELECT e.wid,e.topic_id FROM evidence e WHERE NOT ((SELECT ids FROM leaf_keys) ? e.memory_id)
      ), complete_keys AS (
        SELECT coalesce(jsonb_object_agg(id,true),'{{}}') ids FROM complete_leaves
      ), permitted AS MATERIALIZED (
        SELECT wid,id FROM leaves {containers}
      ), visible AS MATERIALIZED (
        SELECT wid,id FROM permitted
        EXCEPT SELECT e.wid,e.topic_id FROM evidence e WHERE NOT ((SELECT ids FROM leaf_keys) ? e.memory_id)
      ), winners AS MATERIALIZED (
        SELECT wid,id FROM requested INTERSECT SELECT wid,id FROM visible
        EXCEPT SELECT e.wid,e.memory_id FROM evidence e
          WHERE NOT {exact} AND (SELECT jsonb_object_agg(id,true) FROM {suppression}) ? e.topic_id
      )"#
    )
}

pub(in crate::domains::memory) fn authorized(seed: &str, access: Access, exact: &str) -> String {
    let extra = match access {
        Access::Bot => {
            "'assertedBy',m.asserted_by,'sensitivity',m.sensitivity,'role',m.role,'anchor',m.anchor,'parent',m.parent_id,'summary',m.summary,'special',m.special"
        }
        Access::Agent { .. } => "'source','assistant','botName',m.bot_name",
    };
    let graph = graph(seed, access, exact, false);
    format!(
        r#"WITH RECURSIVE {SOURCES}, {graph}
      SELECT m.wid,m.id,m.title,m.content,m.version,m.updated_at,
         jsonb_build_object('botId',m.bot_id,'kind',m.kind,'refs',CASE WHEN m.role='container' THEN (
           SELECT jsonb_agg(DISTINCT obj.ref ORDER BY obj.ref)
           FROM children c JOIN eligible child ON child.id=c.topic_id AND child.wid=c.wid
           JOIN complete_leaves ok ON ok.id=child.id AND ok.wid=child.wid
           JOIN app.assistant_memory_refs r ON r.wid=child.wid AND r.memory_id=child.id AND r.history_version IS NULL
           CROSS JOIN LATERAL (SELECT child.refs_json::jsonb -> ((r.ord-1)::int) AS ref) obj
           WHERE c.parent_id=m.id AND c.wid=m.wid
         ) ELSE m.refs_json::jsonb END,'aliases',m.aliases_json::jsonb,{extra}) extra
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
        // The projection uses ->>, which also stringifies numbers. Preserve
        // the old JSON string match before applying the candidate limit.
        let source = if message.is_some() {
            "AND EXISTS (SELECT FROM app.assistant_memory_refs r
              WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL AND r.ref_id=$6
                AND m.refs_json::jsonb -> ((r.ord-1)::int) -> 'id'=to_jsonb($6::text))"
        } else {
            ""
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
          {source}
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
    // The score stream stays private to this repeatable-read transaction.
    // Validate the best candidates together, then refill from the same
    // ranking if folding or permissions removed too many. No raw IDs or
    // counts escape and no vector has to be read twice.
    pub(in crate::domains::memory) async fn automatic_vectors(
        &mut self,
        owner: &str,
        bot: &str,
        public: bool,
        exact: bool,
        access: Access,
        query: &Vector,
    ) -> Result<Vec<(f64, String)>> {
        let stride = (524288 / query.values.len().max(1)).clamp(1, 256);
        // Each bounded row has one ordered key array and a binary payload.
        // The schema guarantees a fixed length per vector. While the next
        // batch arrives, one CPU worker scores the previous page. It cannot
        // access the database, and cancellation leaves at most one page.
        use sqlx::Row;
        let width = query
            .values
            .len()
            .checked_mul(4)
            .filter(|n| *n > 0)
            .ok_or(CoreError::Invalid)?;
        let mut after = String::new();
        let values = std::sync::Arc::new(query.values.clone());
        let mut ranked = Vec::new();
        type Scores = Result<Vec<(f64, String)>>;
        let mut scoring: Option<tokio::task::JoinHandle<Scores>> = None;
        loop {
            let page=sqlx::query("SELECT array_agg(ref_id ORDER BY ref_id),string_agg(vector,''::bytea ORDER BY ref_id)
                FROM (SELECT ref_id,vector FROM app.memory_vectors
                 WHERE wid=app.current_wid() AND kind='memory' AND model=$1 AND dims=$2 AND ref_id>$3
                 ORDER BY ref_id LIMIT $4) x HAVING count(*)>0")
                .bind(&query.model).bind(query.values.len() as i64).bind(&after).bind(stride as i64)
                .fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(previous) = scoring.take() {
                ranked.extend(previous.await.map_err(|_| CoreError::Internal)??);
            }
            let Some(page) = page else { break };
            let ids: Vec<String> = page.try_get(0).map_err(db_error)?;
            after.clone_from(ids.last().ok_or(CoreError::Internal)?);
            let values = values.clone();
            scoring = Some(tokio::task::spawn_blocking(move || {
                let scorer = CosineQuery::new(&values);
                let bytes: &[u8] = page.try_get(1).map_err(db_error)?;
                if bytes.len() != ids.len() * width {
                    return Err(CoreError::Internal);
                }
                Ok(ids
                    .into_iter()
                    .zip(bytes.chunks_exact(width))
                    .filter_map(|(id, row)| scorer.score(row).map(|score| (score, id)))
                    .collect())
            }));
        }
        let live = authorized(&keys("$5"), access, "$4");
        let sql = format!("WITH params AS (SELECT $3::text) SELECT id FROM ({live}) authorized");
        ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut winners = Vec::new();
        let mut start = 0;
        let mut size = 128;
        while start < ranked.len() {
            let end = (start + size).min(ranked.len());
            let group = &ranked[start..end];
            let ids = group.iter().map(|(_, id)| id.as_str()).collect::<Vec<_>>();
            let visible: Vec<String> = vals!(self, &sql, owner, public, bot, exact, &ids);
            let allowed = visible
                .into_iter()
                .collect::<std::collections::HashSet<_>>();
            winners.extend(
                group
                    .iter()
                    .filter(|(_, id)| allowed.contains(id))
                    .take(60 - winners.len())
                    .cloned(),
            );
            if winners.len() == 60 {
                break;
            }
            start = end;
            size = (size * 2).min(2048);
        }
        Ok(winners)
    }
}
