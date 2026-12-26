use super::*;
use read::permitted_memories;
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
    pub(super) async fn cleanup_batch(
        &mut self,
        owner: &str,
        bot: &str,
        kind: &str,
    ) -> Result<Vec<Value>> {
        let visible = permitted_memories();
        if kind == "classes-v1" {
            let sql=format!("WITH visible AS ({visible})
                SELECT jsonb_build_object('id',m.id,'seq',m.legacy_seq,'version',m.version,'title',m.title,'content',left(m.content,600),'kind',m.kind,
                 'roles',coalesce((SELECT jsonb_agg(coalesce(s.role,'episode') ORDER BY r.ord)
                 FROM jsonb_array_elements(m.refs_json::jsonb) WITH ORDINALITY r(ref,ord)
                 LEFT JOIN app.message s ON s.id=r.ref->>'id'),'[]'))
                FROM app.assistant_memories m JOIN visible v ON v.id=m.id
                JOIN app.assistant_memory_migrations q ON q.bot_id=m.bot_id AND q.name='classes-v1'
                WHERE m.bot_id=$3 AND m.asserted_by IS NULL AND m.kind IN ('fact','experience') AND q.state='running'
                  AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid ORDER BY m.legacy_seq LIMIT 40");
            return Ok(vals!(self, &sql, owner, false, bot));
        }
        // Identical parent and ACL required even for normal topics. A lower
        // confidence vector, a stale hash or a revoked child cannot vote.
        let sql=format!("WITH RECURSIVE {TOPIC_CTES}, visible AS ({visible})
            SELECT jsonb_build_object('id',v.id,'title',v.title,'content',v.content,'version',v.version,'summary',t.summary,
             'refs',v.extra->'refs','owner',t.owner,'parent',t.parent_id,'sensitivity',CASE WHEN v.extra->>'sensitivity'='restricted' THEN 'restricted' ELSE t.sensitivity END,
             'mine',t.owner='bot' OR t.maintainer=$3 OR a.role='steward',
             'permissions',coalesce((SELECT jsonb_object_agg(u.principal,u.role) FROM app.user_topic_access u WHERE u.topic_id=t.topic_id),'{{}}'),
             'judged',coalesce((SELECT jsonb_agg(j.b ORDER BY j.b) FROM app.topic_pairs_judged j WHERE j.a=m.id),'[]')),
             m.title,x.vector
            FROM visible v JOIN app.assistant_topics t ON t.topic_id=v.id JOIN app.assistant_memories m ON m.id=t.topic_id
            LEFT JOIN topic_access a ON a.topic_id=m.id
            JOIN app.assistant_memory_migrations q ON q.bot_id=$3 AND q.name='dedupe-v1'
            LEFT JOIN app.memory_retrieval_settings c ON c.kind='embedding' AND c.enabled=1
            LEFT JOIN app.memory_vectors x ON x.kind='memory' AND x.ref_id=v.id AND x.model=c.model
             AND x.content_hash=encode(sha256(convert_to(v.title||E'\n'||v.content,'UTF8')),'hex')
            WHERE t.role='leaf' AND t.special IS NULL AND m.legacy_seq<=q.snapshot_rowid AND q.state='running'
            AND (t.owner='user' OR t.bot_id=$3) ORDER BY m.legacy_seq");
        let mut rows: Vec<(Value, String, Option<Vec<u8>>)> = sqlx::query_as(&sql)
            .bind(owner)
            .bind(false)
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for (_, name, _) in &mut rows {
            *name = normalize_topic(name);
        }
        let mut best = 0.82;
        let mut pair = vec![];
        for (i, (a, title, raw)) in rows.iter().enumerate() {
            let vector = raw.as_deref().map(|bytes| {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect::<Vec<_>>()
            });
            for (b, name, other) in &rows[i + 1..] {
                if (a["mine"] != true && b["mine"] != true)
                    || ["owner", "sensitivity", "permissions", "parent"]
                        .iter()
                        .any(|k| a[*k] != b[*k])
                    || a["judged"].as_array().is_some_and(|v| v.contains(&b["id"]))
                {
                    continue;
                }
                let score = if title.chars().count() >= 2 && title == name {
                    1.
                } else if let (Some(x), Some(y)) = (&vector, other) {
                    similarity(x, y).unwrap_or_default()
                } else {
                    0.
                };
                if score >= best && (pair.is_empty() || score > best) {
                    best = score;
                    pair = vec![a.clone(), b.clone()];
                }
            }
        }
        for item in &mut pair {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("permissions");
                obj.remove("judged");
            }
        }
        Ok(pair)
    }
    pub(super) async fn cleanup_next(
        &mut self,
        owner: &str,
        bot: &str,
    ) -> Result<Option<(&'static str, Vec<Value>)>> {
        let active:Vec<String>=vals!(self,"SELECT name FROM app.assistant_memory_migrations WHERE bot_id=$1 AND state='running' AND name IN ('classes-v1','dedupe-v1')
            AND EXISTS(SELECT FROM app.assistant_memory_migrations WHERE bot_id=$1 AND name='topics-v1' AND state='done')",bot);
        for name in ["classes-v1", "dedupe-v1"] {
            if !active.iter().any(|x| x == name) {
                continue;
            }
            let batch = self.cleanup_batch(owner, bot, name).await?;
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
            "SELECT coalesce(jsonb_agg(DISTINCT r),'[]') FROM app.assistant_memories m CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) r WHERE m.id IN ($1,$2)",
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
