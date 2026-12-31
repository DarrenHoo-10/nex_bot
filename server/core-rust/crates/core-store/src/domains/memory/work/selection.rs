use super::*;
use read::SOURCES;

// Source selection and exact validation share the eligibility predicates.
// Only the scheduler discovers keys. Receipts always supply a bounded batch.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub(super) enum Selection {
    Classes,
    Orphans,
    Migrate,
    Topics,
}

impl Selection {
    pub(super) fn kind(self) -> &'static str {
        match self {
            Self::Classes => "classes-v1",
            Self::Migrate | Self::Orphans => "migrate",
            Self::Topics => "topic",
        }
    }

    pub(super) fn migration(self) -> &'static str {
        match self {
            Self::Classes => "classes-v1",
            _ => "topics-v1",
        }
    }

    pub(super) fn limit(self) -> usize {
        match self {
            Self::Classes => CLASSES_LIMIT,
            Self::Orphans => ORPHANS_LIMIT,
            Self::Migrate => MIGRATE_LIMIT,
            Self::Topics => TOPICS_LIMIT,
        }
    }
}

const CLASSES_LIMIT: usize = 40;
const ORPHANS_LIMIT: usize = 40;
const MIGRATE_LIMIT: usize = 40;
const TOPICS_LIMIT: usize = 24;
// Batch-verify current refs for a bounded candidate page only. Every ref row
// votes, including duplicates and malformed/NULL fields; empty ref arrays never
// enter `page_refs` and therefore never enter `leaves`.
const BATCH_VERIFIED_REFS: &str = r#"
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

// Set-based equivalent of `review::private_grant(id, "$1", "$3")` over
// `check_ids(id)`. Short-circuits when no `'none'` grant exists for `'*'` or `$3`.
const BATCH_PRIVATE_DENIED: &str = r#"
  has_none AS MATERIALIZED (
    SELECT EXISTS (
      SELECT 1 FROM app.user_topic_access u
      WHERE u.wid=app.current_wid() AND u.principal IN ('*',$3) AND u.role='none'
    ) AS active
  ), grant_roots(target_id,leaf) AS (
    SELECT c.id,c.id FROM check_ids c WHERE (SELECT active FROM has_none)
    UNION
    SELECT c.id,link.topic_id
    FROM check_ids c
    JOIN app.assistant_topic_evidence link
      ON link.wid=app.current_wid() AND link.memory_id=c.id
    WHERE (SELECT active FROM has_none)
  ), grant_path(target_id,leaf,id,parent,depth) AS (
    SELECT r.target_id,r.leaf,t.topic_id,t.parent_id,1
    FROM grant_roots r
    JOIN app.assistant_topics t
      ON t.wid=app.current_wid() AND t.topic_id=r.leaf AND t.owner='user'
    JOIN app.assistant_memories a
      ON a.wid=t.wid AND a.id=t.topic_id AND a.status='active'
    JOIN app.bots b
      ON b.wid=a.wid AND b.id=a.bot_id AND b.owner_user_id=$1
    UNION ALL
    SELECT p.target_id,p.leaf,t.topic_id,t.parent_id,p.depth+1
    FROM grant_path p
    JOIN app.assistant_topics t
      ON t.wid=app.current_wid() AND t.topic_id=p.parent AND t.owner='user'
    JOIN app.assistant_memories a
      ON a.wid=t.wid AND a.id=t.topic_id AND a.status='active'
    JOIN app.bots b
      ON b.wid=a.wid AND b.id=a.bot_id AND b.owner_user_id=$1
    WHERE p.depth<3
  ), denied_ids AS MATERIALIZED (
    SELECT DISTINCT target_id AS id
    FROM (
      SELECT p.target_id,p.leaf
      FROM grant_path p
      JOIN app.user_topic_access u
        ON u.wid=app.current_wid() AND u.topic_id=p.id AND u.principal IN ('*',$3)
      GROUP BY p.target_id,p.leaf
      HAVING (array_agg(u.role ORDER BY p.depth,(u.principal=$3) DESC)
        FILTER (WHERE u.role IS NOT NULL))[1]='none'
    ) denied_leaves
  )
"#;

const SCAN_STAMP: &str = "jsonb_build_object('seq',m.legacy_seq,'version',m.version)";

const TOPIC_PAYLOAD: &str = "jsonb_build_object('id',m.id,'kind',m.kind,'title',m.title,'seq',m.legacy_seq,
  'content',m.content,'refs',m.refs_json::jsonb,
  'version',m.version,'sensitivity',m.sensitivity,'protected',m.asserted_by='user','target',m.kind='topic')";

const MIGRATE_PAYLOAD: &str = "jsonb_build_object('id',m.id,'kind',m.kind,'title',m.title,'seq',m.legacy_seq,
  'content',left(m.content,600),'refs',m.refs_json::jsonb,
  'version',m.version,'sensitivity',m.sensitivity,'protected',m.asserted_by='user','target',m.kind='topic')";

const ORPHAN_PAYLOAD: &str = "jsonb_build_object('id',m.id,'seq',m.legacy_seq,'version',m.version)";

impl<M: Send> PgTx<M> {
    pub(super) async fn selection(
        &mut self,
        owner: &str,
        bot: &str,
        stage: Selection,
        ids: &[String],
    ) -> Result<Vec<Value>> {
        if ids.is_empty() || ids.len() > stage.limit() {
            return Ok(Vec::new());
        }
        match stage {
            Selection::Classes => self.verify_classes(owner, bot, ids, false).await,
            Selection::Orphans | Selection::Migrate => {
                self.verify_triage_exact(owner, bot, stage, ids, stage.limit())
                    .await
            }
            Selection::Topics => {
                let mut rows = self.verify_topics(owner, bot, ids, false).await?;
                if rows.iter().all(|v| v["target"] == true) {
                    rows.clear();
                }
                Ok(rows)
            }
        }
    }

    pub(super) async fn verify_classes(
        &mut self,
        owner: &str,
        bot: &str,
        ids: &[String],
        stamps_only: bool,
    ) -> Result<Vec<Value>> {
        let seed = "SELECT m.wid,m.id FROM app.assistant_memories m
                JOIN app.assistant_memory_migrations q
                  ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='classes-v1'
                WHERE m.wid=app.current_wid() AND m.bot_id=$3
                  AND m.status='active' AND m.asserted_by IS NULL
                  AND m.kind IN ('fact','experience')
                  AND q.state='running'
                  AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
                  AND m.id=ANY($4::text[])";
        let graph = read::exact_keys(seed);
        let payload = if stamps_only {
            SCAN_STAMP
        } else {
            "jsonb_build_object('id',m.id,'seq',m.legacy_seq,'version',m.version,'title',m.title,'content',left(m.content,600),'kind',m.kind,
              'roles',coalesce((SELECT jsonb_agg(coalesce(s.role,'episode') ORDER BY r.ord)
              FROM app.assistant_memory_refs r LEFT JOIN app.message s ON s.wid=r.wid AND s.id=r.ref_id
              WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL),'[]'))"
        };
        let sql = format!(
            "WITH RECURSIVE {SOURCES}, {graph}
             SELECT {payload}
             FROM app.assistant_memories m JOIN winners v ON v.wid=m.wid AND v.id=m.id
             ORDER BY m.legacy_seq LIMIT {CLASSES_LIMIT}"
        );
        Ok(vals!(self, &sql, owner, false, bot, ids))
    }

    async fn verify_triage_exact(
        &mut self,
        owner: &str,
        bot: &str,
        selection: Selection,
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<Value>> {
        let access = review::private_grant("m.id", "$1", "$3");
        let (extra_filter, payload, leaves_clause) = match selection {
            Selection::Orphans => (
                "AND NOT EXISTS(SELECT FROM app.assistant_memory_refs r
                    JOIN app.memory_pending_reviews j ON j.wid=r.wid AND j.message_ids ? r.ref_id
                    WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL)",
                ORPHAN_PAYLOAD,
                "WHERE NOT EXISTS(SELECT 1 FROM leaves l WHERE l.wid=m.wid AND l.id=m.id)",
            ),
            Selection::Migrate => (
                "",
                MIGRATE_PAYLOAD,
                "JOIN leaves l ON l.wid=m.wid AND l.id=m.id",
            ),
            Selection::Classes | Selection::Topics => unreachable!(),
        };
        let sql = format!(
            "WITH {SOURCES},
             has_none AS MATERIALIZED (
               SELECT EXISTS (
                 SELECT 1 FROM app.user_topic_access u
                 WHERE u.wid=app.current_wid() AND u.principal IN ('*',$3) AND u.role='none'
               ) AS active
             ),
             candidates AS MATERIALIZED (
               SELECT m.wid,m.id,m.bot_id,m.kind,m.title,m.content,m.refs_json,
                      m.version,m.sensitivity,m.asserted_by,m.legacy_seq,t.owner AS topic_owner
               FROM app.assistant_memories m
               LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
               JOIN app.assistant_memory_migrations q
                 ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='topics-v1'
               WHERE m.wid=app.current_wid() AND m.bot_id=$3 AND m.status='active'
                 AND m.id=ANY($4::text[])
                 AND m.kind IN ('fact','experience','observation')
                 AND q.state='running'
                 AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
                 AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
                 AND (NOT (SELECT active FROM has_none) OR {access})
                 {extra_filter}
             ),
             {BATCH_VERIFIED_REFS}
             SELECT {payload}
             FROM candidates m
             {leaves_clause}
             ORDER BY m.legacy_seq LIMIT $5"
        );
        Ok(vals!(self, &sql, owner, false, bot, ids, limit as i64))
    }

    pub(super) async fn classify_page(
        &mut self,
        owner: &str,
        bot: &str,
        page_ids: &[String],
    ) -> Result<Vec<(i64, i64, bool, bool)>> {
        let classify_sql = format!(
            "WITH RECURSIVE {SOURCES},
             raw_candidates AS MATERIALIZED (
               SELECT m.wid,m.id,m.bot_id,m.version,m.legacy_seq,t.owner AS topic_owner
               FROM app.assistant_memories m
               LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
               JOIN app.assistant_memory_migrations q
                 ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='topics-v1'
               WHERE m.wid=app.current_wid() AND m.bot_id=$3 AND m.status='active'
                 AND m.id=ANY($4::text[])
                 AND m.kind IN ('fact','experience','observation')
                 AND q.state='running'
                 AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
                 AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
             ),
             check_ids(id) AS MATERIALIZED (
               SELECT id FROM raw_candidates
             ),
             {BATCH_PRIVATE_DENIED},
             candidates AS MATERIALIZED (
               SELECT m.* FROM raw_candidates m
               WHERE NOT EXISTS(SELECT 1 FROM denied_ids d WHERE d.id=m.id)
             ),
             {BATCH_VERIFIED_REFS}
             SELECT
               m.legacy_seq,
               m.version,
               (l.id IS NOT NULL) AS verified,
               EXISTS (
                 SELECT 1
                 FROM page_refs r
                 JOIN app.memory_pending_reviews j
                   ON j.wid=r.wid AND j.message_ids ? r.ref_id
                 WHERE r.wid=m.wid AND r.id=m.id
               ) AS pending_review
             FROM candidates m
             LEFT JOIN leaves l ON l.wid=m.wid AND l.id=m.id
             ORDER BY m.legacy_seq"
        );

        sqlx::query_as(&classify_sql)
            .bind(owner)
            .bind(false)
            .bind(bot)
            .bind(page_ids)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    pub(super) async fn verify_topics(
        &mut self,
        owner: &str,
        bot: &str,
        ids: &[String],
        stamps_only: bool,
    ) -> Result<Vec<Value>> {
        let payload = if stamps_only {
            SCAN_STAMP
        } else {
            TOPIC_PAYLOAD
        };
        let sql = format!(
            "WITH RECURSIVE {SOURCES},
             raw_candidates AS MATERIALIZED (
               SELECT m.wid,m.id,m.bot_id,m.kind,m.title,m.content,m.refs_json,
                      m.version,m.sensitivity,m.asserted_by,m.legacy_seq,t.owner AS topic_owner
               FROM app.assistant_memories m
               LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
               JOIN app.assistant_memory_migrations q
                 ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='topics-v1'
               WHERE m.wid=app.current_wid() AND m.bot_id=$3 AND m.status='active'
                 AND m.id=ANY($4::text[])
                 AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
                 AND (
                   (m.kind IN ('fact','experience','observation')
                    AND (q.state='done' OR m.legacy_seq<=q.snapshot_rowid)
                    AND NOT EXISTS (
                      SELECT 1
                      FROM app.assistant_topic_evidence e
                      JOIN app.assistant_memories p
                        ON p.wid=e.wid AND p.id=e.topic_id AND p.status='active'
                      WHERE e.wid=m.wid AND e.memory_id=m.id
                    ))
                   OR
                   (m.kind='topic' AND t.role='leaf' AND t.owner='bot' AND t.special IS NULL)
                 )
             ),
             topic_ev AS MATERIALIZED (
               SELECT e.topic_id,e.memory_id
               FROM raw_candidates c
               JOIN app.assistant_topic_evidence e
                 ON e.wid=c.wid AND e.topic_id=c.id
               WHERE c.kind='topic'
             ),
             check_ids(id) AS MATERIALIZED (
               SELECT id FROM raw_candidates
               UNION
               SELECT memory_id FROM topic_ev
             ),
             {BATCH_PRIVATE_DENIED},
             candidates AS MATERIALIZED (
               SELECT m.* FROM raw_candidates m
               WHERE NOT EXISTS(SELECT 1 FROM denied_ids d WHERE d.id=m.id)
                 AND (m.kind<>'topic' OR NOT EXISTS (
                   SELECT 1 FROM topic_ev e
                   JOIN denied_ids d ON d.id=e.memory_id
                   WHERE e.topic_id=m.id
                 ))
             ),
             {BATCH_VERIFIED_REFS}
             SELECT {payload}
             FROM candidates m
             JOIN leaves l ON l.wid=m.wid AND l.id=m.id
             ORDER BY (m.kind='topic'),m.legacy_seq LIMIT {TOPICS_LIMIT}"
        );

        Ok(vals!(self, &sql, owner, false, bot, ids))
    }
}
