use super::*;
use read::{SOURCES, VERIFIED};

// Source selection and exact validation share the eligibility predicates.
// Only a reader may supply an empty key set to discover the next page.
#[derive(Clone, Copy, PartialEq)]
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
}

impl<M: Send> PgTx<M> {
    pub(super) async fn selection(
        &mut self,
        owner: &str,
        bot: &str,
        selection: Selection,
        ids: &[String],
    ) -> Result<Vec<Value>> {
        if selection == Selection::Classes {
            let seed = "SELECT m.wid,m.id FROM app.assistant_memories m
                JOIN app.assistant_memory_migrations q ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='classes-v1'
                WHERE m.wid=app.current_wid() AND m.bot_id=$3 AND m.asserted_by IS NULL AND m.kind IN ('fact','experience')
                  AND q.state='running' AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
                  AND (cardinality($4::text[])=0 OR m.id=ANY($4))";
            let visible = read::authorized(seed, read::Access::Bot, "true");
            let sql=format!("WITH visible AS ({visible})
                SELECT jsonb_build_object('id',m.id,'seq',m.legacy_seq,'version',m.version,'title',m.title,'content',left(m.content,600),'kind',m.kind,
                 'roles',coalesce((SELECT jsonb_agg(coalesce(s.role,'episode') ORDER BY r.ord)
                 FROM app.assistant_memory_refs r LEFT JOIN app.message s ON s.wid=r.wid AND s.id=r.ref_id
                 WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL),'[]'))
                FROM app.assistant_memories m JOIN visible v ON v.wid=m.wid AND v.id=m.id
                ORDER BY m.legacy_seq LIMIT 40");
            return Ok(vals!(self, &sql, owner, false, bot, ids));
        }

        let access = review::private_grant("m.id", "$1", "$3");
        let evidence = review::private_grant("e.memory_id", "$1", "$3");
        let predicate=match selection {
            Selection::Orphans=>format!("m.kind IN ('fact','experience','observation') AND q.state='running'
              AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
              AND NOT EXISTS(SELECT FROM app.assistant_memory_refs r
                  JOIN app.memory_pending_reviews j ON j.wid=r.wid AND j.message_ids ? r.ref_id
                  WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL)
              AND NOT {VERIFIED}"),
            Selection::Migrate=>format!("m.kind IN ('fact','experience','observation') AND q.state='running'
              AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid AND {VERIFIED}"),
            Selection::Topics=>format!("{VERIFIED} AND ((m.kind IN ('fact','experience','observation') AND
              (q.state='done' OR m.legacy_seq<=q.snapshot_rowid)
              AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN app.assistant_memories p ON p.wid=e.wid AND p.id=e.topic_id AND p.status='active'
                WHERE e.wid=m.wid AND e.memory_id=m.id))
              OR (m.kind='topic' AND t.role='leaf' AND t.owner='bot' AND t.special IS NULL
                AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e
                  WHERE e.wid=m.wid AND e.topic_id=m.id AND NOT ({evidence}))))"),
            Selection::Classes=>unreachable!()
        };
        let payload = if selection == Selection::Orphans {
            "jsonb_build_object('id',m.id,'version',m.version)"
        } else {
            "jsonb_build_object('id',m.id,'kind',m.kind,'title',m.title,'seq',m.legacy_seq,
             'content',CASE WHEN $5 THEN left(m.content,600) ELSE m.content END,'refs',m.refs_json::jsonb,
             'version',m.version,'sensitivity',m.sensitivity,'protected',m.asserted_by='user','target',m.kind='topic')"
        };
        let sql=format!("WITH {SOURCES}
            SELECT {payload} FROM app.assistant_memories m
            LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
            JOIN app.assistant_memory_migrations q ON q.wid=m.wid AND q.bot_id=m.bot_id AND q.name='topics-v1'
            WHERE m.wid=app.current_wid() AND m.bot_id=$3 AND m.status='active'
              AND (cardinality($4::text[])=0 OR m.id=ANY($4)) AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
              AND {access} AND {predicate}
            ORDER BY (m.kind='topic'),m.legacy_seq LIMIT CASE WHEN $5 THEN 40 ELSE 24 END");
        let mut rows: Vec<Value> = vals!(
            self,
            &sql,
            owner,
            false,
            bot,
            ids,
            selection != Selection::Topics
        );
        if selection == Selection::Topics && rows.iter().all(|v| v["target"] == true) {
            rows.clear()
        }
        Ok(rows)
    }
}
