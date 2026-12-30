use super::*;

// The bot owns the candidate and the audience is private. The only ACL
// veto is therefore a nearest 'none' grant on the row or an enclosing
// evidence topic. As in TOPIC_CTES grants stop at the third level.
pub(in crate::domains::memory) fn private_grant(id: &str, owner: &str, bot: &str) -> String {
    format!(
        r#"
 NOT EXISTS (
  WITH RECURSIVE roots(id) AS (
    SELECT {id} UNION SELECT link.topic_id FROM app.assistant_topic_evidence link
      WHERE link.wid=m.wid AND link.memory_id={id}
  ), path(leaf,id,parent,depth) AS (
    SELECT r.id,t.topic_id,t.parent_id,1 FROM roots r
    JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=r.id AND t.owner='user'
    JOIN app.assistant_memories a ON a.wid=t.wid AND a.id=t.topic_id AND a.status='active'
    JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id AND b.owner_user_id={owner}
    UNION ALL
    SELECT p.leaf,t.topic_id,t.parent_id,p.depth+1 FROM path p
    JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=p.parent AND t.owner='user'
    JOIN app.assistant_memories a ON a.wid=t.wid AND a.id=t.topic_id AND a.status='active'
    JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id AND b.owner_user_id={owner}
    WHERE p.depth<3
  )
  SELECT FROM path p JOIN app.user_topic_access u ON u.wid=m.wid AND u.topic_id=p.id
    AND u.principal IN ('*',{bot})
  GROUP BY p.leaf HAVING (array_agg(u.role ORDER BY p.depth,(u.principal={bot}) DESC)
    FILTER(WHERE u.role IS NOT NULL))[1]='none'
 )"#
    )
}

impl<M: Send> PgTx<M> {
    // Only scheduling may sweep an exhausted page. A receipt or organizer
    // read can never advance an unrelated review.
    pub(in crate::domains::memory) async fn review_sources(
        &mut self,
        owner: &str,
        bot: &str,
        exact: Option<&Value>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let at = now();
        if !val!(
            self,
            "SELECT EXISTS(SELECT FROM app.memory_deletion_reviews
             WHERE wid=app.current_wid() AND bot_id=$1 AND routed AND next_attempt<=$2)",
            bot,
            at
        ) {
            return Ok((vec![], None));
        }
        let pick=format!("SELECT r.id FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.owner_user_id=$1 AND b.status='active'
             WHERE r.wid=app.current_wid() AND r.bot_id=$2 AND r.routed AND r.next_attempt<=$3
               AND NOT {UNSETTLED}
             ORDER BY r.next_attempt,r.created_at,r.id LIMIT 1");
        let job: Option<String> = opt!(self, &pick, owner, bot, at);
        let Some(job) = job else {
            return Ok((vec![], None));
        };
        if exact.is_some_and(|v| v["job"] != job) {
            return Ok((vec![], None));
        }
        let item = if exact.is_some_and(|v| v["type"] == "document") {
            None
        } else {
            self.review_memory(owner, bot, &job, exact.and_then(|v| v["id"].as_str()))
                .await?
        };
        let mut v = if let Some(mut memory) = item {
            memory["evidence"] = Value::Array(self.review_evidence(owner, &memory).await?);
            memory
        } else {
            if exact.is_some_and(|v| v["type"] != "document") {
                return Ok((vec![], None));
            }
            let document = format!(
                r#"SELECT to_jsonb(p)||jsonb_build_object('type','document','job',r.id,'cursor',r.document_cursor)
                   FROM app.memory_deletion_reviews r CROSS JOIN LATERAL (
                     SELECT d.id,d.version,d.legacy_seq AS seq,d.title,c.content,
                       t.id AS call,t.task_id AS task,d.content_hash AS digest,f.ordinary_deletion AS ordinary
                     {DOCUMENTS}
                       AND ($4::text IS NULL OR d.id=$4)
                       AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='documents' AND h.id=d.id)
                         OR (h.kind='tasks' AND h.id=t.task_id) OR (h.kind='bots' AND h.id=t.bot_id)
                         OR (h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id))
                     ORDER BY d.legacy_seq LIMIT 1
                   ) p WHERE r.wid=app.current_wid() AND r.id=$2 AND r.bot_id=$3"#
            );
            let doc: Option<Value> = opt!(
                self,
                &document,
                owner,
                &job,
                bot,
                exact.and_then(|v| v["id"].as_str())
            );
            let Some(doc) = doc else {
                return Ok((vec![], Some(job)));
            };
            doc
        };
        let cursor = v["cursor"].as_i64().ok_or(CoreError::Conflict)?;
        // PgWrite is READ COMMITTED. A grant or erasure barrier may
        // change while earlier evidence pages are being checked.
        let boundary = if v["type"] == "memory" {
            let access = private_grant("m.id", "$7", "$2");
            format!("r.cursor=$3 AND EXISTS(SELECT FROM app.assistant_memories m WHERE m.wid=r.wid
                 AND m.id=$5 AND m.bot_id=r.bot_id AND m.status='active' AND m.version=$6
                 AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='memories' AND h.id=m.id)
                 AND {access})")
        } else {
            "r.document_cursor=$3 AND EXISTS(SELECT FROM app.memory_documents a WHERE a.wid=r.wid
                 AND a.id=$5 AND a.status='active' AND a.version=$6)"
                .to_owned()
        };
        let check=format!("SELECT EXISTS(SELECT FROM app.memory_deletion_reviews r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id AND b.status='active' AND b.owner_user_id=$7
             WHERE r.wid=app.current_wid() AND r.id=$1 AND r.bot_id=$2 AND r.routed AND r.next_attempt<=$4
               AND NOT {UNSETTLED} AND {boundary})");
        if !val!(
            self,
            &check,
            &job,
            bot,
            cursor,
            at,
            string(&v, "id"),
            v["version"].as_i64(),
            owner
        ) {
            return Ok((vec![], None));
        }
        for key in ["title", "content"] {
            let s = string(&v, key);
            v[key] = if validate_content("", s).is_ok() {
                json!(clip(s, 1500))
            } else {
                json!("[敏感信息]")
            };
        }
        Ok((vec![v], None))
    }

    async fn review_memory(
        &mut self,
        owner: &str,
        bot: &str,
        job: &str,
        key: Option<&str>,
    ) -> Result<Option<Value>> {
        // Keyset over reverse hits only. Do not fetch denied bodies or
        // advance the durable cursor past a temporarily denied row.
        let candidates = format!(
            "SELECT m.id,m.legacy_seq FROM app.memory_deletion_reviews r
          CROSS JOIN LATERAL (SELECT m.id,m.legacy_seq {MEMORIES}
            AND ($3::bigint IS NULL OR m.legacy_seq>$3)
            ORDER BY m.legacy_seq LIMIT 32) m
          WHERE r.wid=app.current_wid() AND r.id=$1 AND r.bot_id=$2 ORDER BY m.legacy_seq"
        );
        let access = private_grant("m.id", "$1", "$2");
        let query = format!(
            "SELECT to_jsonb(p)||jsonb_build_object('type','memory','job',r.id,'cursor',r.cursor)
          FROM app.memory_deletion_reviews r CROSS JOIN LATERAL (
            SELECT m.id,m.version,m.legacy_seq AS seq,m.title,m.content
            FROM app.assistant_memories m
            LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id
            WHERE m.wid=r.wid AND m.bot_id=r.bot_id AND m.id=ANY($4) AND m.status='active' AND m.legacy_seq>r.cursor
              AND (NOT r.shared_only OR (m.kind='topic' AND t.owner='user'))
              AND EXISTS(SELECT FROM app.assistant_memory_refs x WHERE x.wid=m.wid AND x.memory_id=m.id
                 AND x.history_version IS NULL AND r.message_ids ? x.ref_id)
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='memories' AND h.id=m.id)
              AND {access}
            ORDER BY m.legacy_seq LIMIT 1
          ) p WHERE r.wid=app.current_wid() AND r.id=$3 AND r.bot_id=$2"
        );
        let mut after = None::<i64>;
        loop {
            let (keys, more) = if let Some(key) = key {
                (vec![key.to_owned()], false)
            } else {
                let page: Vec<(String, i64)> = sqlx::query_as(&candidates)
                    .bind(job)
                    .bind(bot)
                    .bind(after)
                    .fetch_all(self.connection())
                    .await
                    .map_err(db_error)?;
                if page.is_empty() {
                    return Ok(None);
                }
                after = page.last().map(|v| v.1);
                let more = page.len() == 32;
                (page.into_iter().map(|v| v.0).collect(), more)
            };
            let item: Option<Value> = opt!(self, &query, owner, bot, job, &keys);
            if item.is_some() || !more {
                return Ok(item);
            }
        }
    }

    async fn review_evidence(&mut self, owner: &str, memory: &Value) -> Result<Vec<Value>> {
        // A page of unsafe excerpts must not hide a later safe reference.
        let sql=format!("WITH {SOURCES}
           SELECT p.ord,jsonb_build_object('id',p.id,'botId',p.bot_id,'hash',p.ref_hash,'content',p.body)
           FROM app.assistant_memories m
           LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id AND t.bot_id=m.bot_id
           CROSS JOIN LATERAL (
             SELECT r.ord,o.id,o.bot_id,r.ref_hash,left(o.content,1000) AS body {LIVE_REFS}
               AND r.ord>$5 ORDER BY r.ord LIMIT 32
           ) p WHERE m.wid=app.current_wid() AND m.id=$3 AND m.version=$4 AND m.status='active'
           ORDER BY p.ord");
        let mut items = Vec::new();
        let mut after = 0i64;
        loop {
            let page: Vec<(i64, Value)> = sqlx::query_as(&sql)
                .bind(owner)
                .bind(false)
                .bind(string(memory, "id"))
                .bind(memory["version"].as_i64())
                .bind(after)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            let more = page.len() == 32;
            for (ord, row) in page {
                after = ord;
                if validate_content("", string(&row, "content")).is_ok() {
                    items.push(row);
                    if items.len() == 24 {
                        return Ok(items);
                    }
                }
            }
            if !more {
                return Ok(items);
            }
        }
    }
}
