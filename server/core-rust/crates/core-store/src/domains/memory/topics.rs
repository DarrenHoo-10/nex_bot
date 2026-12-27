use super::*;
use read::{SOURCES, VERIFIED};

fn topic_items(answer: &Value) -> Option<&Vec<Value>> {
    answer["topics"]
        .as_array()
        .or_else(|| answer["items"].as_array())
}
fn topic_body(item: &Value) -> &str {
    let body = string(item, "body");
    if body.is_empty() {
        string(item, "content")
    } else {
        body
    }
}
pub(super) fn oversized_topic(answer: &Value) -> bool {
    topic_items(answer)
        .into_iter()
        .flatten()
        .any(|item| tokens(topic_body(item)) > 400)
}

/// Only granted, source-verified rows may leave the workspace. A migration
/// snapshot never absorbs facts written by a newer extraction pass.
impl PgWrite {
    pub(super) async fn migration_start(&mut self, bot: &str) -> Result<()> {
        let inserted = exec!(self,"INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at,completed_at)
         SELECT app.current_wid(),$1,'topics-v1',CASE WHEN n=0 THEN 'done' ELSE 'running' END,n,$2,CASE WHEN n=0 THEN $2::bigint END
         FROM (SELECT coalesce(max(legacy_seq),0) n FROM app.assistant_memories WHERE bot_id=$1 AND kind IN ('fact','experience','observation')) s
         ON CONFLICT DO NOTHING",bot,now());
        if inserted > 0 {
            let old: Vec<String> = vals!(
                self,
                "SELECT id FROM app.assistant_memories WHERE bot_id=$1 AND kind='understanding' AND status='active'",
                bot
            );
            self.retire_memories(&old).await?;
        }
        Ok(())
    }
    pub(super) async fn topic_batch(
        &mut self,
        owner: &str,
        bot: &str,
        kind: &str,
    ) -> Result<Vec<Value>> {
        let triage = kind == "migrate";
        let query=format!("WITH RECURSIVE {TOPIC_CTES},{SOURCES}
           SELECT jsonb_build_object('id',m.id,'kind',m.kind,'title',m.title,'seq',m.legacy_seq,
           'content',CASE WHEN $4 THEN left(m.content,600) ELSE m.content END,'refs',m.refs_json::jsonb,
           'version',m.version,'sensitivity',m.sensitivity,'protected',m.asserted_by='user','target',m.kind='topic')
           FROM app.assistant_memories m LEFT JOIN app.assistant_topics t ON t.topic_id=m.id
           JOIN app.assistant_memory_migrations q ON q.bot_id=m.bot_id AND q.name='topics-v1'
           WHERE m.bot_id=$3 AND m.status='active' AND {TOPIC_VISIBLE} AND {VERIFIED}
           AND ((m.kind IN ('fact','experience','observation') AND
           CASE WHEN $4 THEN q.state='running' AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid
           ELSE (q.state='done' OR m.legacy_seq<=q.snapshot_rowid)
           AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN app.assistant_memories p ON p.id=e.topic_id AND p.status='active' WHERE e.memory_id=m.id) END)
           OR (NOT $4 AND m.kind='topic' AND t.role='leaf' AND t.owner='bot' AND t.special IS NULL
              AND NOT EXISTS(SELECT FROM app.assistant_topic_evidence e JOIN memory_rights r ON r.id=e.memory_id WHERE e.topic_id=m.id AND NOT r.readable)))
           ORDER BY (m.kind='topic'),m.legacy_seq LIMIT CASE WHEN $4 THEN 40 ELSE 24 END");
        let mut rows: Vec<Value> = vals!(self, &query, owner, false, bot, triage);
        if !triage && rows.iter().all(|v| v["target"] == true) {
            rows.clear();
        }
        Ok(rows)
    }
    pub(super) async fn next_topics(
        &mut self,
        owner: &str,
        bot: &str,
    ) -> Result<(&'static str, Vec<Value>)> {
        let running: bool = val!(
            self,
            "SELECT state='running' AND triaged_rowid<snapshot_rowid FROM app.assistant_memory_migrations WHERE bot_id=$1 AND name='topics-v1'",
            bot
        );
        if running {
            // Invalid originals are retired locally. Never mistake a pending
            // deletion review or an in-flight erasure for a missing source.
            let orphan_sql=format!("WITH RECURSIVE {TOPIC_CTES},{SOURCES}
              SELECT m.id FROM app.assistant_memories m LEFT JOIN app.assistant_topics t ON t.topic_id=m.id
              JOIN app.assistant_memory_migrations q ON q.bot_id=m.bot_id AND q.name='topics-v1'
              WHERE m.bot_id=$3 AND m.kind IN ('fact','experience','observation') AND m.status='active'
              AND m.legacy_seq>q.triaged_rowid AND m.legacy_seq<=q.snapshot_rowid AND {TOPIC_VISIBLE}
              AND NOT EXISTS(SELECT FROM app.message_deletion_jobs j CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) ref WHERE j.completed_at IS NULL AND j.message_ids::jsonb ? (ref->>'id'))
              AND NOT {VERIFIED} ORDER BY m.legacy_seq LIMIT 40");
            let orphans: Vec<String> = vals!(self, &orphan_sql, owner, false, bot);
            if !orphans.is_empty() {
                self.retire_memories(&orphans).await?;
                exec!(
                    self,
                    "UPDATE app.assistant_memory_migrations SET retired=retired+$2 WHERE bot_id=$1 AND name='topics-v1'",
                    bot,
                    orphans.len() as i64
                );
                if orphans.len() == 40 {
                    return Ok(("migrate", vec![]));
                }
            }
            let rows = self.topic_batch(owner, bot, "migrate").await?;
            if !rows.is_empty() {
                return Ok(("migrate", rows));
            }
            exec!(
                self,
                "UPDATE app.assistant_memory_migrations SET triaged_rowid=snapshot_rowid WHERE bot_id=$1 AND name='topics-v1'",
                bot
            );
        }
        let mut rows = self.topic_batch(owner, bot, "topic").await?;
        if rows.is_empty()
            && exec!(
                self,
                "UPDATE app.assistant_memory_migrations SET state='done',completed_at=$2 WHERE bot_id=$1 AND name='topics-v1' AND state='running'",
                bot,
                now()
            ) > 0
        {
            rows = self.topic_batch(owner, bot, "topic").await?;
        }
        Ok(("topic", rows))
    }
    pub(super) async fn triage(
        &mut self,
        bot: &str,
        sources: &[Value],
        output: &Value,
    ) -> Result<()> {
        let mut keys = Vec::new();
        for value in output["retire"]
            .as_array()
            .ok_or_else(|| error("筛选格式无效"))?
        {
            let key = value.as_str().unwrap_or_else(|| string(value, "id"));
            if !sources
                .iter()
                .any(|v| v["id"] == key && v["protected"] != true)
            {
                return Err(error("筛选引用了未知记忆"));
            }
            keys.push(key.to_owned());
        }
        keys.sort();
        keys.dedup();
        self.retire_memories(&keys).await?;
        exec!(
            self,
            "UPDATE app.assistant_memory_migrations SET triaged_rowid=$2,retired=retired+$3 WHERE bot_id=$1 AND name='topics-v1' AND state='running'",
            bot,
            sources.last().and_then(|v| v["seq"].as_i64()),
            keys.len() as i64
        );
        Ok(())
    }
}

impl PgWrite {
    pub(super) async fn version_memory(&mut self, key: &str) -> Result<()> {
        exec!(self,"INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at)
          SELECT wid,id,version,content,refs_json,updated_at FROM app.assistant_memories WHERE id=$1",key);
        Ok(())
    }
    pub(super) async fn merge_topics(
        &mut self,
        bot: &str,
        rows: &[Value],
        out: &Value,
    ) -> Result<()> {
        let items = topic_items(out)
            .filter(|x| !x.is_empty() && x.len() <= 3)
            .ok_or_else(|| error("主题格式无效"))?;
        let mut used = std::collections::HashSet::new();
        let mut observations = Vec::new();
        let mut used_targets = std::collections::HashSet::new();
        for target in items
            .iter()
            .map(|v| string(v, "id"))
            .filter(|id| !id.is_empty())
        {
            if !used_targets.insert(target) {
                return Err(error("主题目标重复"));
            }
        }
        for item in items {
            let title = required(item, "title", 160)?;
            let content = topic_body(item);
            if content.is_empty() || content.contains('\0') {
                return Err(error("主题缺少正文"));
            }
            let summary = string(item, "summary");
            let summary = clip(if summary.is_empty() { content } else { summary }, 60);
            validate_content(title, content)?;
            validate_content("", &summary)?;
            if permission_memory(&format!("{title}\n{content}\n{summary}")) {
                return Err(error("不能把授权记录整理为记忆"));
            }
            let body = limit_tokens(content, 400);
            let mut evidence = Vec::new();
            let mut refs = Vec::new();
            let mut sensitive = restricted(title) || restricted(content) || restricted(&summary);
            let mut key = string(item, "id").to_owned();
            let target = if key.is_empty() {
                key = id();
                None
            } else {
                let row = rows
                    .iter()
                    .find(|r| r["target"] == true && r["id"] == key)
                    .ok_or(CoreError::Forbidden)?;
                refs.extend_from_slice(row["refs"].as_array().ok_or(CoreError::Internal)?);
                sensitive |= row["sensitivity"] == "restricted";
                Some(row)
            };
            let facts = item["facts"]
                .as_array()
                .or_else(|| item["sources"].as_array())
                .filter(|f| !f.is_empty())
                .ok_or_else(|| error("主题缺少依据"))?;
            for fact in facts {
                let row = rows
                    .iter()
                    .find(|r| r["target"] == false && r["id"] == *fact)
                    .ok_or_else(|| error("主题引用了未知记忆"))?;
                let k = string(row, "id");
                if !used.insert(k) {
                    return Err(error("主题依据重复"));
                }
                sensitive |= row["sensitivity"] == "restricted";
                if row["kind"] == "observation" {
                    observations.push(k.to_owned());
                } else {
                    evidence.push(k);
                }
                for reference in row["refs"].as_array().ok_or(CoreError::Internal)? {
                    if !refs.contains(reference) {
                        refs.push(reference.clone());
                    }
                }
            }
            let sensitivity = if sensitive { "restricted" } else { "normal" };
            let ts = now();
            if let Some(old) = target {
                if exec!(self,"UPDATE app.assistant_memories SET version=version+1,title=$3,content=$4,refs_json=$5,sensitivity=$6,updated_at=$7
                  WHERE id=$1 AND version=$2 AND status='active' AND bot_id=$8",&key,old["version"].as_i64(),title,&body,json!(refs).to_string(),sensitivity,ts,bot)!=1{return Err(CoreError::Conflict);}
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET summary=$2,sensitivity=$3,indexed_at=NULL WHERE topic_id=$1",
                    &key,
                    &summary,
                    sensitivity
                );
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET overview_stale=1 WHERE topic_id=(SELECT parent_id FROM app.assistant_topics WHERE topic_id=$1)",
                    &key
                );
                self.drop_refs(std::slice::from_ref(&key), &[]).await?;
            } else {
                exec!(self,"INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,sensitivity)
                    VALUES(app.current_wid(),$1,$2,'topic',$3,$4,$5,$6,$6,$7)",&key,bot,title,body,json!(refs).to_string(),ts,sensitivity);
                exec!(
                    self,
                    "INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,sensitivity) VALUES(app.current_wid(),$1,$2,$3,$4)",
                    &key,
                    bot,
                    summary,
                    sensitivity
                );
            }
            self.version_memory(&key).await?;
            exec!(
                self,
                "INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at) SELECT app.current_wid(),$1,unnest($2::text[]),$3 ON CONFLICT DO NOTHING",
                &key,
                evidence,
                ts
            );
        }
        self.retire_memories(&observations).await?;
        Ok(())
    }
}
