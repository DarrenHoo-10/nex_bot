use super::*;

const HISTORY_BATCH: usize = 200;

/// Validate and encrypt the entire assembled frame before the first batch
/// changes the transcript. A retried SQL write reuses the same ciphertext.
pub struct PreparedHistory {
    frame: Value,
    batches: Vec<Value>,
    generation: Uuid,
}

impl PreparedHistory {
    pub fn prepare(frame: Value, cipher: &WorkspaceCipher) -> Result<Self> {
        let compact = frame["view"] == "conversation";
        let items = list(&frame, "items", if compact { 20000 } else { 200 })?;
        let mut batch = Vec::with_capacity(items.len());
        let mut ids = std::collections::HashSet::new();
        for item in items {
            let id = field(item, "id")?;
            if !ids.insert(id)
                || id.is_empty()
                || id.encode_utf16().count() > 200
                || !item["kind"].is_string()
            {
                return Err(CoreError::Invalid);
            }
            let turn = item["turnId"].as_str();
            if compact && turn.is_none() {
                continue;
            }
            batch.push(json!({"id":id,"ts":counter(&item["ts"])?,"seq":item.get("seq").map(counter).transpose()?.unwrap_or_default(),"turn":turn,"body":cipher.encrypt_json(item)?}));
        }

        let mut batches = Vec::new();
        let mut rows = batch.into_iter().peekable();
        while rows.peek().is_some() {
            batches.push(Value::Array(rows.by_ref().take(HISTORY_BATCH).collect()));
        }
        Ok(Self {
            frame,
            batches,
            generation: Uuid::new_v4(),
        })
    }

    pub fn batch_count(&self) -> usize {
        self.batches.len().max(1)
    }

    pub fn into_frame(self) -> Value {
        self.frame
    }
}

impl<M> PgTx<M> {
    /// A device restarts with epoch one. Both visible views constrain what
    /// we can accept, but an interrupted staging generation must not do so.
    pub async fn cli_history_epoch(&mut self, key: &str) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT nullif(greatest(
            coalesce((SELECT max(epoch) FROM app.cli_agent_items
                      WHERE wid=app.current_wid() AND session_key=$1),0),
            coalesce((SELECT max(epoch) FROM app.cli_current_conversation
                      WHERE wid=app.current_wid() AND session_key=$1),0)),0)",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// Every transaction checks the socket (caller), session and visible epoch.
    /// A large snapshot is private until its last batch and the generation
    /// pointer commit together. Readers always see one complete generation.
    pub async fn cli_history_batch(
        &mut self,
        key: &str,
        prepared: &PreparedHistory,
        index: usize,
        prior_epoch: Option<i64>,
    ) -> Result<Option<i64>> {
        if index >= prepared.batch_count() || (index == 0) != prior_epoch.is_none() {
            return Err(CoreError::Invalid);
        }
        let v = &prepared.frame;
        let Some(active) = sqlx::query_scalar::<_, Uuid>(
            "SELECT conversation_generation FROM app.cli_agent_sessions
             WHERE wid=app.current_wid() AND key=$1 FOR UPDATE",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        else {
            return Ok(None);
        };
        let compact = v["view"] == "conversation";
        let staged = prepared.batch_count() > 1;
        if staged && active == prepared.generation {
            // A retry after the last COMMIT lost its acknowledgement.
            return Ok(prior_epoch);
        }
        let (raw, conversation): (i64, i64) = sqlx::query_as(
            "SELECT coalesce((SELECT max(epoch) FROM app.cli_agent_items
                 WHERE wid=app.current_wid() AND session_key=$1),0),
                    coalesce((SELECT max(epoch) FROM app.cli_agent_conversation
                 WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2),0)",
        )
        .bind(key)
        .bind(active)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let old = raw.max(conversation);
        let epoch = v
            .get("epoch")
            .map(counter)
            .transpose()?
            .unwrap_or(old.max(1));
        if epoch < old || epoch == 0 || prior_epoch.is_some_and(|e| e != epoch) {
            return Ok(None);
        }
        if compact {
            let generation = if staged { prepared.generation } else { active };
            if index == 0 && (staged || v["reset"] == true) {
                // Reclaim any abandoned generation from a disconnect or restart.
                sqlx::query(
                    "DELETE FROM app.cli_agent_conversation
                    WHERE wid=app.current_wid() AND session_key=$1 AND generation<>$2",
                )
                .bind(key)
                .bind(active)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            if !staged {
                self.cli_trim_conversation(key, active, v, epoch > conversation)
                    .await?;
            }
            if let Some(part) = prepared.batches.get(index) {
                sqlx::query("INSERT INTO app.cli_agent_conversation(wid,session_key,generation,item_id,seq,ts,epoch,body,turn_id)
                    SELECT app.current_wid(),$1,$2,id,seq,ts,$3,body,turn FROM jsonb_to_recordset($4) AS x(id text,seq bigint,ts bigint,body text,turn text)
                    ON CONFLICT(wid,session_key,generation,item_id) DO UPDATE SET seq=excluded.seq,ts=excluded.ts,epoch=excluded.epoch,body=excluded.body,turn_id=excluded.turn_id")
                    .bind(key).bind(generation).bind(epoch).bind(part).execute(self.connection()).await.map_err(db_error)?;
            }
            if index + 1 < prepared.batch_count() {
                return Ok(Some(epoch));
            }
            if staged {
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM app.cli_agent_conversation
                    WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2",
                )
                .bind(key)
                .bind(generation)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                let expected: usize = prepared
                    .batches
                    .iter()
                    .filter_map(Value::as_array)
                    .map(Vec::len)
                    .sum();
                if count as usize != expected {
                    return Err(CoreError::Conflict);
                }
                self.cli_trim_conversation(key, active, v, epoch > conversation)
                    .await?;
                // A paged reset may leave older turns in the previous generation.
                sqlx::query("DELETE FROM app.cli_agent_conversation a USING app.cli_agent_conversation b
                    WHERE a.wid=app.current_wid() AND a.session_key=$1 AND a.generation=$2
                      AND b.wid=a.wid AND b.session_key=a.session_key AND b.generation=$3 AND b.item_id=a.item_id")
                    .bind(key).bind(active).bind(generation).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query(
                    "UPDATE app.cli_agent_conversation SET generation=$3
                    WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2",
                )
                .bind(key)
                .bind(active)
                .bind(generation)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query(
                    "UPDATE app.cli_agent_sessions SET conversation_generation=$2
                    WHERE wid=app.current_wid() AND key=$1",
                )
                .bind(key)
                .bind(generation)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            if epoch > raw && raw > 0 {
                sqlx::query("DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1")
                    .bind(key).execute(self.connection()).await.map_err(db_error)?;
            }
            sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2 AND turn_id IN
                (SELECT turn_id FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2 GROUP BY turn_id ORDER BY max(seq) DESC,max(ts) DESC,max(legacy_seq) DESC OFFSET 100)")
                .bind(key).bind(generation).execute(self.connection()).await.map_err(db_error)?;
        } else {
            // The raw reset normally arrives before the conversation snapshot.
            // It must not invalidate the still-visible conversation.
            let items = list(v, "items", 200)?;
            let reset = v["reset"] == true;
            if epoch > raw && raw > 0 || reset && (old == 0 || v.get("epoch").is_none()) {
                sqlx::query("DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1")
                    .bind(key).execute(self.connection()).await.map_err(db_error)?;
            } else if reset {
                let seq = items
                    .iter()
                    .filter_map(|s| s["seq"].as_i64())
                    .filter(|n| *n > 0);
                if let (Some(min), Some(max)) = (seq.clone().min(), seq.max()) {
                    let (first,last):(Option<i64>,Option<i64>)=sqlx::query_as("SELECT min(seq),max(seq) FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND seq>0").bind(key).fetch_one(self.connection()).await.map_err(db_error)?;
                    if first.is_some_and(|n| max < n) {
                        return Ok(None);
                    }
                    sqlx::query("DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND ($2 OR seq=0 OR seq BETWEEN $3 AND $4)").bind(key).bind(last.is_some_and(|n|min>n)).bind(min).bind(max).execute(self.connection()).await.map_err(db_error)?;
                }
            }
            if v.get("removeIds").is_some() {
                sqlx::query("DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=ANY($2)")
                    .bind(key).bind(removed_ids(v)?).execute(self.connection()).await.map_err(db_error)?;
            }
            if let Some(part) = prepared.batches.first() {
                sqlx::query("INSERT INTO app.cli_agent_items AS old(wid,session_key,item_id,seq,ts,epoch,body)
                    SELECT app.current_wid(),$1,id,seq,ts,$2,body FROM jsonb_to_recordset($3) AS x(id text,seq bigint,ts bigint,body text)
                    ON CONFLICT(wid,session_key,item_id) DO UPDATE SET seq=coalesce(nullif(excluded.seq,0),old.seq),ts=excluded.ts,epoch=excluded.epoch,body=excluded.body")
                    .bind(key).bind(epoch).bind(part).execute(self.connection()).await.map_err(db_error)?;
            }
            sqlx::query("DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND legacy_seq IN
                (SELECT legacy_seq FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC OFFSET 300)")
                .bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(Some(epoch))
    }

    async fn cli_trim_conversation(
        &mut self,
        key: &str,
        active: Uuid,
        v: &Value,
        new_epoch: bool,
    ) -> Result<()> {
        if new_epoch || v["reset"] == true && v["more"] != true {
            sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2")
                .bind(key).bind(active).execute(self.connection()).await.map_err(db_error)?;
        } else if v["reset"] == true {
            let turns = list(v, "items", 20000)?
                .iter()
                .filter(|s| s.get("turnInfo").is_some())
                .filter_map(|s| s["turnId"].as_str())
                .collect::<Vec<_>>();
            sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2 AND turn_id=ANY($3)")
                .bind(key).bind(active).bind(turns).execute(self.connection()).await.map_err(db_error)?;
        }
        if v.get("removeIds").is_some() {
            sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND generation=$2 AND item_id=ANY($3)")
                .bind(key).bind(active).bind(removed_ids(v)?).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn cli_history(
        &mut self,
        key: &str,
        frame: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<bool> {
        let prepared = PreparedHistory::prepare(frame.clone(), cipher)?;
        let mut epoch = None;
        for index in 0..prepared.batch_count() {
            epoch = self.cli_history_batch(key, &prepared, index, epoch).await?;
            if epoch.is_none() {
                return Ok(false);
            }
        }
        self.cli_confirm_items(key, list(frame, "items", 20000)?, cipher)
            .await?;
        Ok(true)
    }
}

fn removed_ids(frame: &Value) -> Result<Vec<&str>> {
    list(frame, "removeIds", 200)?
        .iter()
        .map(|v| v.as_str().ok_or(CoreError::Invalid))
        .collect()
}
