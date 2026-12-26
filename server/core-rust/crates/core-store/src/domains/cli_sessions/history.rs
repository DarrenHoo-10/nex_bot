use super::*;

const HISTORY_BATCH: usize = 200;

/// Validate and encrypt the entire assembled frame before the first batch
/// changes the transcript. A retried SQL write reuses the same ciphertext.
pub struct PreparedHistory {
    frame: Value,
    batches: Vec<Value>,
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
        Ok(Self { frame, batches })
    }

    pub fn batch_count(&self) -> usize {
        self.batches.len().max(1)
    }

    pub fn into_frame(self) -> Value {
        self.frame
    }
}

impl PgWrite {
    /// Recheck the epoch and the session under a row lock on every short
    /// write. Only the first batch resets a range and only the last prunes.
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
        if sqlx::query("SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.is_none(){return Ok(None)}
        let old:i64=sqlx::query_scalar("SELECT greatest(coalesce((SELECT max(epoch) FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1),0),coalesce((SELECT max(epoch) FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1),0))").bind(key).fetch_one(self.connection()).await.map_err(db_error)?;

        let epoch = v
            .get("epoch")
            .map(counter)
            .transpose()?
            .unwrap_or(old.max(1));
        if epoch < old || epoch == 0 || prior_epoch.is_some_and(|e| e != old || e != epoch) {
            return Ok(None);
        }
        let compact = v["view"] == "conversation";
        if index == 0 {
            let items = list(v, "items", if compact { 20000 } else { 200 })?;
            let reset = v["reset"] == true;
            if epoch > old && old > 0 || reset && compact && v["more"] != true {
                sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1").bind(key).execute(self.connection()).await.map_err(db_error)?;
            } else if reset && compact {
                let turns = items
                    .iter()
                    .filter(|s| s.get("turnInfo").is_some())
                    .filter_map(|s| s["turnId"].as_str())
                    .collect::<Vec<_>>();
                sqlx::query("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND turn_id=ANY($2)").bind(key).bind(turns).execute(self.connection()).await.map_err(db_error)?;
            }
            if epoch > old && old > 0 || reset && !compact && (old == 0 || v.get("epoch").is_none())
            {
                sqlx::query(
                "DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1",
            )
            .bind(key)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            } else if reset && !compact {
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
                let ids = list(v, "removeIds", 200)?
                    .iter()
                    .map(|v| v.as_str().ok_or(CoreError::Invalid))
                    .collect::<Result<Vec<_>>>()?;
                sqlx::query(if compact{"DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND item_id=ANY($2)"}else{"DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=ANY($2)"}).bind(key).bind(ids).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        if let Some(part) = prepared.batches.get(index) {
            sqlx::query(if compact{
 "INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,seq,ts,epoch,body,turn_id)
 SELECT app.current_wid(),$1,id,seq,ts,$2,body,turn FROM jsonb_to_recordset($3) AS x(id text,seq bigint,ts bigint,body text,turn text)
 ON CONFLICT(wid,session_key,item_id) DO UPDATE SET seq=excluded.seq,ts=excluded.ts,epoch=excluded.epoch,body=excluded.body,turn_id=excluded.turn_id"
 }else{
 "INSERT INTO app.cli_agent_items AS old(wid,session_key,item_id,seq,ts,epoch,body)
 SELECT app.current_wid(),$1,id,seq,ts,$2,body FROM jsonb_to_recordset($3) AS x(id text,seq bigint,ts bigint,body text)
 ON CONFLICT(wid,session_key,item_id) DO UPDATE SET seq=coalesce(nullif(excluded.seq,0),old.seq),ts=excluded.ts,epoch=excluded.epoch,body=excluded.body"
 }).bind(key).bind(epoch).bind(part).execute(self.connection()).await.map_err(db_error)?;
        }

        if index + 1 == prepared.batch_count() {
            sqlx::query(if compact{
 "DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 AND turn_id IN
 (SELECT turn_id FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND session_key=$1 GROUP BY turn_id ORDER BY max(seq) DESC,max(ts) DESC,max(legacy_seq) DESC OFFSET 100)"
 }else{
 "DELETE FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND legacy_seq IN
 (SELECT legacy_seq FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC OFFSET 300)"
 }).bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(Some(epoch))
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
