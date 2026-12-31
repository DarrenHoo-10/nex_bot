use super::*;
pub(super) fn classify(
    answer: &Value,
    legacy: &str,
    user_source: bool,
) -> (&'static str, &'static str, &'static str) {
    let about = match string(answer, "about") {
        "assistant" => "assistant",
        "user" => "user",
        "world" => "world",
        _ if legacy == "experience" => "assistant",
        _ => "world",
    };
    let speaker = match string(answer, "speaker") {
        "tool" => "tool",
        "assistant" => "assistant",
        _ if user_source => "user",
        _ => "assistant",
    };
    (
        if about == "assistant" {
            "experience"
        } else {
            "fact"
        },
        speaker,
        about,
    )
}
impl PgWrite {
    #[cfg(all(test, feature = "test-support"))]
    pub(super) async fn legacy_classes(&mut self, owner: &str, bot: &str) -> Result<Vec<Value>> {
        let visible = read::permitted_memories();
        let sql=format!("WITH visible AS ({visible})
                SELECT jsonb_build_object('id',m.id,'seq',m.legacy_seq,'version',m.version,'title',m.title,'content',left(m.content,600),'kind',m.kind,
                 'roles',coalesce((SELECT jsonb_agg(coalesce(s.role,'episode') ORDER BY r.ord)
                 FROM app.assistant_memory_refs r
                 LEFT JOIN app.message s ON s.wid=r.wid AND s.id=r.ref_id
                 WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL),'[]'))
                FROM app.assistant_memories m JOIN visible v ON v.wid=m.wid AND v.id=m.id
                JOIN app.assistant_memory_migrations q ON q.bot_id=m.bot_id AND q.name='classes-v1'
                WHERE m.bot_id=$3 AND m.asserted_by IS NULL AND m.kind IN ('fact','experience') AND q.state='running'
                  AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid ORDER BY m.legacy_seq LIMIT 40");
        Ok(vals!(self, &sql, owner, false, bot))
    }

    pub(super) async fn cleanup_batch(
        &mut self,
        owner: &str,
        bot: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<Vec<Value>> {
        // A concurrent classes migration needs its own bounded read plan.
        // Never fall back to discovering the batch in a writer.
        if kind != "dedupe-v1" {
            return Err(CoreError::Conflict);
        }
        if ids.len() != 2 {
            return Ok(vec![]);
        }
        let rows = self.pair_window(owner, bot, ids, 0, 2).await?;
        if rows.len() != 2
            || !compatible(&rows[0].0, &rows[1].0)
            || val!(
                self,
                "SELECT EXISTS(SELECT FROM app.topic_pairs_judged WHERE a=$1 AND b=$2)",
                &ids[0],
                &ids[1]
            )
        {
            return Ok(vec![]);
        }
        Ok(rows
            .into_iter()
            .map(|(mut item, _, _)| {
                if let Some(o) = item.as_object_mut() {
                    o.remove("permissions");
                }
                item
            })
            .collect())
    }
    pub(super) async fn cleanup_next(
        &mut self,
        owner: &str,
        bot: &str,
        proposal: Option<&DedupeWindow>,
    ) -> Result<Option<(&'static str, Vec<Value>)>> {
        let active:Vec<String>=vals!(self,"SELECT name FROM app.assistant_memory_migrations WHERE bot_id=$1 AND state='running' AND name IN ('classes-v1','dedupe-v1')
            AND EXISTS(SELECT FROM app.assistant_memory_migrations WHERE bot_id=$1 AND name='topics-v1' AND state='done')",bot);
        for name in ["classes-v1", "dedupe-v1"] {
            if !active.iter().any(|x| x == name) {
                continue;
            }
            let ids = if name == "dedupe-v1" {
                let Some(p) = proposal else { return Ok(None) };
                let advanced = exec!(
                    self,
                    "UPDATE app.assistant_memory_migrations SET triaged_rowid=$4,scan_after=$5 WHERE bot_id=$1 AND name='dedupe-v1' AND state='running' AND triaged_rowid=$2 AND scan_after=$3",
                    bot,
                    p.prev.0,
                    p.prev.1,
                    p.next.0,
                    p.next.1
                );
                if advanced != 1 {
                    return Ok(None);
                }
                if p.ids.is_empty() && !p.done {
                    return Ok(None);
                }
                &p.ids[..]
            } else {
                &[]
            };
            let batch = self.cleanup_batch(owner, bot, name, ids).await?;
            if name == "dedupe-v1"
                && !ids.is_empty()
                && proposal.is_some_and(|p| {
                    batch.len() != 2
                        || batch
                            .iter()
                            .zip(&p.versions)
                            .any(|(row, version)| row["version"] != *version)
                })
            {
                return Ok(None);
            }
            if !batch.is_empty() {
                return Ok(Some((name, batch)));
            }
            exec!(
                self,
                "UPDATE app.assistant_memory_migrations SET state='done',completed_at=$3 WHERE bot_id=$1 AND name=$2",
                bot,
                name,
                now()
            );
        }
        Ok(None)
    }
    pub(super) async fn reclassify(
        &mut self,
        bot: &str,
        rows: &[Value],
        output: &Value,
    ) -> Result<()> {
        let answers = output["items"]
            .as_array()
            .ok_or_else(|| error("记忆分类结果无效"))?;
        for v in rows {
            let answer = answers
                .iter()
                .find(|a| a["id"] == v["id"])
                .unwrap_or(&Value::Null);
            let user = v["roles"]
                .as_array()
                .is_some_and(|a| a.iter().any(|r| r == "user"));
            let (kind, by, about) = classify(answer, string(v, "kind"), user);
            let sensitive = matches!(
                string(answer, "category"),
                "health" | "finance" | "credential" | "family"
            ) || restricted(string(v, "title"))
                || restricted(string(v, "content"));
            let key = string(v, "id");
            exec!(
                self,
                "UPDATE app.assistant_memories SET kind=$2,asserted_by=$3,about=$4,sensitivity=CASE WHEN $5 THEN 'restricted' ELSE sensitivity END WHERE id=$1 AND asserted_by IS NULL",
                key,
                kind,
                by,
                about,
                sensitive
            );
            if sensitive {
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET sensitivity='restricted' WHERE topic_id IN (SELECT topic_id FROM app.assistant_topic_evidence WHERE memory_id=$1)",
                    key
                );
                exec!(
                    self,
                    "UPDATE app.assistant_memories SET sensitivity='restricted' WHERE id IN (SELECT topic_id FROM app.assistant_topic_evidence WHERE memory_id=$1)",
                    key
                );
            }
        }
        exec!(
            self,
            "UPDATE app.assistant_memory_migrations SET triaged_rowid=$2 WHERE bot_id=$1 AND name='classes-v1'",
            bot,
            rows.last().and_then(|r| r["seq"].as_i64())
        );
        Ok(())
    }
}
impl PgWrite {
    pub(super) async fn fold_pair(
        &mut self,
        bot: &str,
        rows: &[Value],
        output: &Value,
    ) -> Result<()> {
        let (a, b) = (&rows[0], &rows[1]);
        let keep = string(a, "id");
        let drop = string(b, "id");
        let same = output["same"]
            .as_bool()
            .ok_or_else(|| error("主题合并结论无效"))?;
        let ts = now();
        exec!(
            self,
            "INSERT INTO app.topic_pairs_judged(wid,a,b,verdict,judged_at) VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT DO NOTHING",
            keep,
            drop,
            if same { "same" } else { "different" },
            ts
        );
        if !same {
            return Ok(());
        }
        let result = output["topics"]
            .as_array()
            .filter(|v| v.len() == 1)
            .ok_or_else(|| error("合并同一件事的两个主题应只得到一个主题"))?;
        let item = &result[0];
        if item["id"] != keep {
            return Err(error("合并主题的标识已变化"));
        }
        let title = required(item, "title", 160)?;
        let body = limit_tokens(required(item, "body", 12000)?, 400);
        let summary = required(item, "summary", 200)?;
        validate_content(title, &body)?;
        validate_content("", summary)?;
        if permission_memory(&format!("{title}\n{body}\n{summary}")) {
            return Err(error("主题包含授权记录"));
        }
        let sensitive = restricted(title)
            || restricted(&body)
            || restricted(summary)
            || a["sensitivity"] == "restricted";
        let refs: Value = val!(
            self,
            "WITH pair AS MATERIALIZED (
                 SELECT wid,id,refs_json::jsonb AS refs FROM app.assistant_memories
                 WHERE wid=app.current_wid() AND id IN ($1,$2)
             )
             SELECT coalesce(jsonb_agg(DISTINCT (m.refs -> ((r.ord-1)::int))),'[]')
             FROM pair m JOIN app.assistant_memory_refs r ON (r.wid,r.memory_id)=(m.wid,m.id)
             WHERE r.history_version IS NULL",
            keep,
            drop
        );
        if refs.as_array().is_none_or(Vec::is_empty) {
            return Err(CoreError::Conflict);
        }
        let before: Value = val!(
            self,
            "SELECT jsonb_build_object('leaves',true,'keep',$1::text,'drop',$2::text,'evidence',coalesce((SELECT jsonb_agg(memory_id) FROM app.assistant_topic_evidence WHERE topic_id=$2),'[]'),'members',coalesce((SELECT jsonb_agg(to_jsonb(m)-'wid') FROM app.assistant_topic_members m WHERE m.topic_id=$2),'[]'))",
            keep,
            drop
        );
        if exec!(
            self,
            "UPDATE app.assistant_memories SET version=version+1,title=$2,content=$3,refs_json=$4,updated_at=$5,sensitivity=CASE WHEN $6 THEN 'restricted' ELSE sensitivity END WHERE id=$1 AND version=$7 AND status='active'",
            keep,
            title,
            body,
            json!(refs).to_string(),
            ts,
            sensitive,
            a["version"].as_i64()
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        self.version_memory(keep).await?;
        exec!(self,"UPDATE app.assistant_topics SET summary=$2,indexed_at=NULL,maintainer=CASE WHEN owner='user' THEN $3 ELSE maintainer END,sensitivity=CASE WHEN $4 THEN 'restricted' ELSE sensitivity END,
            resident=greatest(resident,(SELECT resident FROM app.assistant_topics WHERE topic_id=$5)) WHERE topic_id=$1",keep,summary,bot,sensitive,drop);
        exec!(
            self,
            "INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at) SELECT wid,$1,memory_id,added_at FROM app.assistant_topic_evidence WHERE topic_id=$2 ON CONFLICT DO NOTHING",
            keep,
            drop
        );
        exec!(self,"INSERT INTO app.assistant_topic_members(wid,topic_id,kind,ref_id,bot_id,placed_by,added_at)
            SELECT wid,$1,kind,ref_id,bot_id,placed_by,added_at FROM app.assistant_topic_members WHERE topic_id=$2 ON CONFLICT DO NOTHING",keep,drop);
        exec!(
            self,
            "DELETE FROM app.assistant_topic_members WHERE topic_id=$1",
            drop
        );
        exec!(
            self,
            "UPDATE app.assistant_topics SET split_from=$1 WHERE split_from=$2",
            keep,
            drop
        );
        exec!(
            self,
            "UPDATE app.assistant_topics SET overview_stale=1 WHERE topic_id=(SELECT parent_id FROM app.assistant_topics WHERE topic_id=$1)",
            drop
        );
        exec!(
            self,
            "UPDATE app.assistant_topics SET parent_id=NULL WHERE topic_id=$1",
            drop
        );
        self.retire_memories(&[drop.to_owned()]).await?;
        self.drop_refs(&[keep.to_owned()], &[]).await?;
        exec!(
            self,
            "INSERT INTO app.assistant_topic_moves(wid,id,bot_id,topic_id,action,before_json,after_json,actor,created_at) VALUES(app.current_wid(),$1,$2,$3,'merge',$4,$5,'auto',$6)",
            id(),
            bot,
            keep,
            before.to_string(),
            json!({"dedupe":true,"version":a["version"].as_i64().unwrap_or(0)+1}).to_string(),
            ts
        );
        Ok(())
    }
}

pub struct DedupeWindow {
    prev: (i64, i64),
    next: (i64, i64),
    done: bool,
    ids: Vec<String>,
    versions: Vec<i64>,
}
impl DedupeWindow {
    pub(super) fn advanced(&self) -> bool {
        self.prev != self.next
    }
}
fn compatible(a: &Value, b: &Value) -> bool {
    (a["mine"] == true || b["mine"] == true)
        && ["owner", "parent", "permissions", "sensitivity"]
            .iter()
            .all(|k| a[*k] == b[*k])
}
type Leaf = (Value, String, Option<Vec<u8>>);
impl<M: Send> PgTx<M> {
    async fn pair_window(
        &mut self,
        owner: &str,
        bot: &str,
        ids: &[String],
        after: i64,
        limit: i64,
    ) -> Result<Vec<Leaf>> {
        let visible = read::authorized(&read::keys("$4"), read::Access::Bot, "true");
        // The read-only scan never returns body text. On a write, load
        // only the proposed pair including current grants and versions.
        let payload = if ids.is_empty() {
            "'{}'::jsonb"
        } else {
            "jsonb_build_object('content',v.content,'refs',v.extra->'refs','summary',t.summary)"
        };
        let sql = format!(
            r#"WITH RECURSIVE {TOPIC_CTES},visible AS MATERIALIZED ({visible})
            SELECT {payload}||jsonb_build_object('id',v.id,'seq',m.legacy_seq,'title',v.title,'version',v.version,
             'owner',t.owner,'parent',t.parent_id,'sensitivity',CASE WHEN m.sensitivity='restricted' THEN 'restricted' ELSE t.sensitivity END,
             'mine',t.owner='bot' OR t.maintainer=$3 OR a.role='steward',
             'permissions',coalesce((SELECT jsonb_object_agg(u.principal,u.role) FROM app.user_topic_access u WHERE u.wid=t.wid AND u.topic_id=t.topic_id),'{{}}')),
             m.title,x.vector
            FROM visible v
            JOIN LATERAL (SELECT legacy_seq,sensitivity,id,wid,title FROM app.assistant_memories z
                WHERE z.wid=v.wid AND z.id=v.id LIMIT 1) m ON true
            JOIN LATERAL (SELECT * FROM app.assistant_topics z WHERE z.wid=v.wid AND z.topic_id=v.id LIMIT 1) t ON true
            LEFT JOIN topic_access a ON a.wid=v.wid AND a.topic_id=v.id
            JOIN app.assistant_memory_migrations q ON q.wid=m.wid AND q.bot_id=$3 AND q.name='dedupe-v1' AND q.state='running'
            LEFT JOIN app.memory_retrieval_settings c ON c.kind='embedding' AND c.enabled=1
            LEFT JOIN LATERAL (SELECT x.vector FROM app.memory_vectors x WHERE x.wid=v.wid AND x.kind='memory'
             AND x.ref_id=v.id AND x.model=c.model AND x.dims<=8192 AND $7
             AND x.content_hash=encode(sha256(convert_to(v.title||E'\n'||v.content,'UTF8')),'hex') LIMIT 1) x ON true
            WHERE t.role='leaf' AND t.special IS NULL AND m.legacy_seq<=q.snapshot_rowid AND m.legacy_seq>$5
            AND (t.owner='user' OR t.bot_id=$3) AND (cardinality($4::text[])=0 OR v.id=ANY($4))
            ORDER BY m.legacy_seq LIMIT $6"#
        );
        let mut result = Vec::new();
        let mut cursor = after;
        while (result.len() as i64) < limit {
            let page:Vec<(String,i64)>=sqlx::query_as("SELECT m.id,m.legacy_seq FROM app.assistant_memories m
                JOIN LATERAL (SELECT 1 FROM app.assistant_topics t WHERE t.wid=m.wid AND t.topic_id=m.id
                    AND t.role='leaf' AND t.special IS NULL AND (t.owner='user' OR t.bot_id=$1) LIMIT 1) leaf ON true
                WHERE m.wid=app.current_wid() AND m.status='active' AND m.kind='topic' AND m.legacy_seq>$2
                  AND m.legacy_seq<=(SELECT snapshot_rowid FROM app.assistant_memory_migrations
                      WHERE wid=app.current_wid() AND bot_id=$1 AND name='dedupe-v1' AND state='running')
                AND (cardinality($3::text[])=0 OR m.id=ANY($3))
                ORDER BY m.legacy_seq LIMIT $4")
                .bind(bot).bind(cursor).bind(ids).bind(limit).fetch_all(self.connection()).await.map_err(db_error)?;
            let Some((_, last)) = page.last() else { break };
            let keys: Vec<_> = page.iter().map(|(id, _)| id.as_str()).collect();
            let leaves: Vec<Leaf> = sqlx::query_as(&sql)
                .bind(owner)
                .bind(false)
                .bind(bot)
                .bind(&keys)
                .bind(cursor)
                .bind(limit - result.len() as i64)
                .bind(ids.is_empty())
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            result.extend(leaves);
            if (page.len() as i64) < limit || !ids.is_empty() {
                break;
            }
            cursor = *last;
        }
        Ok(result)
    }
}
impl PgRead {
    pub async fn dedupe_window(&mut self, owner: &str, bot: &str) -> Result<Option<DedupeWindow>> {
        self.check_manager(owner)?;
        let current:Option<(i64,i64)>=sqlx::query_as("SELECT triaged_rowid,scan_after FROM app.assistant_memory_migrations WHERE bot_id=$1 AND name='dedupe-v1' AND state='running'
         AND NOT EXISTS(SELECT FROM app.memory_work WHERE bot_id=$1)
         AND EXISTS(SELECT FROM app.assistant_memory_migrations WHERE bot_id=$1 AND name='topics-v1' AND state='done')").bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(prev) = current else { return Ok(None) };
        let mut pair = DedupeWindow {
            prev,
            next: prev,
            ids: vec![],
            versions: vec![],
            done: false,
        };
        let mut right = self
            .pair_window(owner, bot, &[], prev.0.max(prev.1), 128)
            .await?;
        for (_, name, _) in &mut right {
            *name = normalize_topic(name);
        }
        // At the start of a sweep both windows have the same lower bound.
        // Reuse the already authorized prefix, including any skipped pages.
        let mut earlier;
        let left = if prev.1 <= prev.0 {
            &right[..right.len().min(16)]
        } else {
            earlier = self.pair_window(owner, bot, &[], prev.0, 16).await?;
            for (_, name, _) in &mut earlier {
                *name = normalize_topic(name);
            }
            &earlier[..]
        };
        // Query only the bounded Cartesian window, never all judgments for
        // a popular topic. Rows are sorted by legacy_seq in both passes.
        let left_ids: Vec<_> = left.iter().map(|r| string(&r.0, "id")).collect();
        let right_ids: Vec<_> = right.iter().map(|r| string(&r.0, "id")).collect();
        let judged:Vec<(String,String)>=sqlx::query_as("SELECT a,b FROM app.topic_pairs_judged WHERE wid=app.current_wid() AND a=ANY($1) AND b=ANY($2) LIMIT 2048")
            .bind(&left_ids).bind(&right_ids).fetch_all(self.connection()).await.map_err(db_error)?;
        let seen: std::collections::HashSet<_> = judged
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let mut best = 0.82;
        for (a, name, raw) in left {
            let vector = raw.as_deref().map(|b| {
                b.as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect::<Vec<_>>()
            });
            for (b, other, bytes) in &right {
                if a["seq"].as_i64() >= b["seq"].as_i64()
                    || !compatible(a, b)
                    || seen.contains(&(string(a, "id"), string(b, "id")))
                {
                    continue;
                }
                let score = if name.chars().count() >= 2 && name == other {
                    1.
                } else if let (Some(v), Some(x)) = (&vector, bytes) {
                    similarity(v, x).unwrap_or_default()
                } else {
                    0.
                };
                if score >= best && (pair.ids.is_empty() || score > best) {
                    best = score;
                    pair.ids = vec![string(a, "id").to_owned(), string(b, "id").to_owned()];
                    pair.versions = vec![
                        a["version"].as_i64().unwrap_or_default(),
                        b["version"].as_i64().unwrap_or_default(),
                    ];
                }
            }
        }
        if pair.ids.is_empty() {
            if left.is_empty() || (left.len() < 16 && right.len() < 128) {
                pair.done = true;
            } else if right.len() == 128 {
                pair.next = (
                    prev.0,
                    right[127].0["seq"].as_i64().ok_or(CoreError::Internal)?,
                );
            } else {
                pair.next = (left[15].0["seq"].as_i64().ok_or(CoreError::Internal)?, 0);
            }
        }
        Ok(Some(pair))
    }
}
