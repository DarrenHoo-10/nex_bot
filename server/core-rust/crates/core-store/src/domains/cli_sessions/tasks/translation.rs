use super::*;

impl<M> PgTx<M> {
    /// Match the compact-first source selection. A following abort suppresses
    /// all preceding replies of that turn, even after a later successful turn.
    pub async fn cli_translatable(
        &mut self,
        key: &str,
        item: &str,
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        for table in ["cli_current_conversation", "cli_agent_items"] {
            let sql=format!("SELECT a.body,(s.state='running') FROM app.{table} a JOIN app.cli_agent_sessions s
              ON s.wid=a.wid AND s.key=a.session_key WHERE a.wid=app.current_wid() AND a.session_key=$1
              AND (a.seq,a.ts,a.legacy_seq)>=(SELECT seq,ts,legacy_seq FROM app.{table} WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2)
              ORDER BY a.seq,a.ts,a.legacy_seq LIMIT 401");
            let rows: Vec<(String, bool)> = sqlx::query_as(&sql)
                .bind(key)
                .bind(item)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            let Some((first, running)) = rows.first() else {
                continue;
            };
            let current: Value = c.decrypt_json(first)?;
            for (body, _) in rows.iter().skip(1) {
                let v: Value = c.decrypt_json(body)?;
                if v["kind"] == "turn" {
                    return Ok(v["phase"] != "aborted");
                }
                if v["kind"] == "user" {
                    return Ok(true);
                }
            }
            return Ok(rows.len() <= 400
                && (!running
                    || rows.len() > 1
                    || matches!(
                        current["replyPhase"].as_str(),
                        Some("final" | "commentary" | "artifact")
                    )));
        }
        Ok(false)
    }
    pub async fn cli_verdict(
        &mut self,
        key: &str,
        item: &str,
        digest: &str,
    ) -> Result<Option<Value>> {
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('policyVersion',policy_version,'sourceHash',source_hash,
        'decision',CASE WHEN verdict='chinese' THEN 'skip' ELSE 'translate' END,'verdict',verdict,'offerManual',offer_manual=1,
        'decidedBy',decided_by,'confidence',confidence,'retryAt',retry_at,'selected',selected_parts))
        FROM app.cli_agent_translation_verdicts WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 AND source_hash=$3
        AND policy_version=2 AND (retry_at IS NULL OR retry_at>$4)")
          .bind(key).bind(item).bind(digest).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(mut tag) = row else { return Ok(None) };
        let Ok(list) = serde_json::from_str::<Vec<usize>>(field(&tag, "selected")?) else {
            return Ok(None);
        };
        let decision = if list.is_empty() {
            "chinese"
        } else {
            "non_chinese"
        };
        if list.windows(2).any(|pair| pair[0] >= pair[1])
            || tag["verdict"] != decision
            || tag["decidedBy"]
                != if tag["confidence"].is_number() {
                    "jev"
                } else {
                    "rule"
                }
        {
            return Ok(None);
        }
        tag["selected"] = json!(list);
        Ok(Some(tag))
    }
    pub async fn cli_cached_translation(
        &mut self,
        key: &str,
        item: &str,
        cache: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<Value>> {
        let row:Option<Option<String>>=sqlx::query_scalar("SELECT ciphertext FROM app.cli_agent_translations WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 AND cache_key=$3")
            .bind(key).bind(item).bind(cache).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(match row {
            Some(Some(data)) => c.decrypt(&data).ok().map(|s| json!(s.as_str())),
            Some(None) => Some(Value::Null),
            None => None,
        })
    }
}
impl PgWrite {
    pub async fn cli_save_verdict(&mut self, key: &str, item: &str, tag: &Value) -> Result<()> {
        let digest = field(tag, "sourceHash")?;
        sqlx::query("DELETE FROM app.cli_agent_translation_verdicts WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 AND source_hash<>$3")
            .bind(key).bind(item).bind(digest).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_agent_translation_verdicts AS old(wid,session_key,item_id,source_hash,verdict,offer_manual,decided_by,updated_at,policy_version,confidence,retry_at,selected_parts)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,2,$8,$9,$10)
            ON CONFLICT(wid,session_key,item_id,source_hash) DO UPDATE SET verdict=$4,offer_manual=$5,decided_by=$6,updated_at=$7,policy_version=2,confidence=$8,retry_at=$9,selected_parts=$10
            WHERE old.policy_version<2 OR (old.policy_version=2 AND (old.retry_at IS NOT NULL OR excluded.retry_at IS NULL))")
            .bind(key).bind(item).bind(digest).bind(field(tag,"verdict")?).bind(i64::from(tag["offerManual"]==true)).bind(field(tag,"decidedBy")?).bind(now_ms()).bind(tag["confidence"].as_f64()).bind(tag["retryAt"].as_i64()).bind(tag["selected"].to_string()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub async fn cli_resume_translation(&mut self, source: &str) -> Result<()> {
        let changed = sqlx::query("UPDATE app.cli_tasks SET state='pending',due_at=$2,result=NULL,updated_at=$2
          WHERE wid=app.current_wid() AND kind='translation' AND source_key=$1 AND state IN ('done','failed')")
            .bind(source).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() > 0 {
            self.wake_cli_task("translation");
        }
        Ok(())
    }

    /// The stable key identifies the exact content, model version and shard.
    /// A running row can only be reconciled, even by a new manual request.
    pub async fn cli_translation_part(
        &mut self,
        t: &Task,
        key: &str,
        previous: Option<&str>,
        c: &WorkspaceCipher,
    ) -> Result<TranslationPart> {
        let row: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT state,request_id,result FROM app.cli_translation_parts
            WHERE wid=app.current_wid() AND session_key=$1 AND part_key=$2 FOR UPDATE",
        )
        .bind(&t.key)
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((state, id, result)) = row {
            if state == "done" {
                return Ok(TranslationPart::Done(
                    c.decrypt_json(&result.ok_or(CoreError::Internal)?)?,
                ));
            }
            if state == "running" {
                return Ok(TranslationPart::Lookup(id));
            }
            if t.reconcile {
                return Err(CoreError::Conflict);
            }
        }
        if t.reconcile {
            // Only continue a live claim after an earlier shard was confirmed.
            // Manual and automatic translations can share a completed shard
            // even though their task sources differ. A legacy task with no
            // per-part evidence must keep using its original receipt key.
            let input: Option<String> = sqlx::query_scalar(
                "SELECT input FROM app.cli_tasks WHERE wid=app.current_wid()
                 AND kind='translation' AND session_key=$1 AND source_key=$2
                 AND attempts=$3 AND state='running' FOR UPDATE",
            )
            .bind(&t.key)
            .bind(&t.source)
            .bind(t.attempt)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let Some(input) = input else {
                return Err(CoreError::NotFound);
            };
            if c.decrypt_json::<Value>(&input)? != t.input {
                return Err(CoreError::Conflict);
            }
            let ready: bool = sqlx::query_scalar(
                "SELECT coalesce(bool_or(state='done') AND NOT bool_or(state='running'),false)
                 FROM app.cli_translation_parts WHERE wid=app.current_wid() AND session_key=$1
                 AND (starts_with(request_id,$2 || ':') OR part_key=$3)",
            )
            .bind(&t.key)
            .bind(&t.source)
            .bind(previous)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if !ready {
                return Err(CoreError::NotFound);
            }
        }
        let id = format!("{}:{}", t.source, Uuid::new_v4());
        sqlx::query(
            "INSERT INTO app.cli_translation_parts(wid,session_key,part_key,request_id,state)
            VALUES(app.current_wid(),$1,$2,$3,'running') ON CONFLICT(wid,session_key,part_key)
            DO UPDATE SET request_id=$3,state='running',result=NULL",
        )
        .bind(&t.key)
        .bind(key)
        .bind(&id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(TranslationPart::Send(id))
    }

    pub async fn cli_translation_result(
        &mut self,
        t: &Task,
        key: &str,
        id: &str,
        answer: Option<&Value>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let changed=sqlx::query("UPDATE app.cli_translation_parts SET state=$4,result=$5 WHERE wid=app.current_wid() AND session_key=$1 AND part_key=$2 AND request_id=$3 AND state='running'")
            .bind(&t.key).bind(key).bind(id).bind(if answer.is_some(){"done"}else{"failed"})
            .bind(answer.map(|v|c.encrypt_json(v)).transpose()?).execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum TranslationPart {
    Send(String),
    Lookup(String),
    Done(Value),
}
