use super::*;
// The array caps the DELETE at 64 primary-key lookups. An IN subquery
// can otherwise produce a hash join scanning all images in the workspace.
const SWEEP:&str="WITH gone AS (
 DELETE FROM app.cli_agent_images WHERE wid=app.current_wid() AND id=ANY(ARRAY(
   SELECT i.id FROM app.cli_agent_images i WHERE i.wid=app.current_wid() AND i.published=0
   AND i.created_at<$1::bigint-86400000 AND NOT EXISTS(
     SELECT FROM app.cli_history_images h WHERE h.wid=app.current_wid() AND h.file_id=i.id)
   ORDER BY i.created_at,i.id LIMIT 64 FOR UPDATE OF i SKIP LOCKED))
 RETURNING object_key),
 queued AS (INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
   SELECT app.current_wid(),object_key,$1 FROM gone WHERE object_key IS NOT NULL ON CONFLICT DO NOTHING)
 SELECT count(*) FROM gone";
const RECENT: &str = "SELECT key,last_activity_at FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=ANY($1)";
const HISTORY: &str = "SELECT session_key,item_id,locator,file_id FROM app.cli_history_images WHERE wid=app.current_wid() AND id=$1";

pub struct Image {
    pub id: String,
    pub device: String,
    pub origin: String,
    pub mime: String,
    pub size: i64,
    pub ciphertext: String,
    pub object: Option<String>,
    pub digest: Option<String>,
}
impl<M> PgTx<M> {
    pub async fn cli_bytes(&mut self) -> Result<i64> {
        // A workspace without its sync head is not an empty image store.
        sqlx::query_scalar("SELECT (SELECT coalesce(sum(size),0)::bigint FROM app.cli_agent_images i WHERE i.wid=h.wid)
            FROM app.sync_head h WHERE h.wid=app.current_wid()")
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)
    }
    pub async fn cli_upload_ready(&mut self, object: &str, expires: i64) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.pending_attachment_deletions WHERE wid=app.current_wid() AND object_key=$1 AND attempts=0 AND next_retry_at=$2)")
            .bind(object).bind(expires+300000).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_object(&mut self, key: &str) -> Result<bool> {
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_agent_images i WHERE i.wid=h.wid AND object_key=$1)
            FROM app.sync_head h WHERE h.wid=app.current_wid()",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)
    }
    pub async fn cli_image(&mut self, id: &str) -> Result<Image> {
        use sqlx::Row;
        let row=sqlx::query("SELECT * FROM app.cli_agent_images WHERE wid=app.current_wid() AND id=$1 AND published=1").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        Ok(Image {
            id: id.into(),
            device: row.try_get("device_id").map_err(db_error)?,
            origin: row.try_get("origin").map_err(db_error)?,
            mime: row.try_get("mime").map_err(db_error)?,
            size: row.try_get("size").map_err(db_error)?,
            ciphertext: row.try_get("ciphertext").map_err(db_error)?,
            object: row.try_get("object_key").map_err(db_error)?,
            digest: row.try_get("ciphertext_hash").map_err(db_error)?,
        })
    }
}
impl PgWrite {
    pub async fn cli_media_quota(&mut self, size: i64) -> Result<()> {
        self.lock_workflow().await?;
        self.cli_clean_images().await?;
        let used:i64=sqlx::query_scalar("SELECT ((SELECT coalesce(sum(size),0) FROM app.chat_attachments WHERE wid=app.current_wid())+(SELECT coalesce(sum(size),0) FROM app.archive_upload WHERE wid=app.current_wid() AND NOT complete))::bigint").fetch_one(self.connection()).await.map_err(db_error)?;
        if size <= 0
            || used
                .saturating_add(self.cli_bytes().await?)
                .saturating_add(size)
                > 200 * 1024 * 1024
        {
            return Err(CoreError::TooLarge);
        }
        Ok(())
    }
    pub async fn cli_save_image(&mut self, i: &Image) -> Result<()> {
        self.cli_media_quota(i.size).await?;
        sqlx::query("INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,object_key,ciphertext_hash,created_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9)")
 .bind(&i.id).bind(&i.device).bind(&i.origin).bind(&i.mime).bind(i.size).bind(&i.ciphertext).bind(&i.object).bind(&i.digest).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_publish_image(&mut self, id: &str, device: &str) -> Result<String> {
        sqlx::query_scalar("UPDATE app.cli_agent_images SET published=1 WHERE wid=app.current_wid() AND id=$1 AND device_id=$2 RETURNING origin").bind(id).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Invalid)
    }
    pub async fn cli_stage_upload(&mut self, key: &str, expires: i64) -> Result<()> {
        self.lock_workflow().await?;
        let now = now_ms();
        let n=sqlx::query("INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at,attempts,next_retry_at)
 SELECT app.current_wid(),$1,$2,0,$3 WHERE (SELECT count(*) FROM app.pending_attachment_deletions WHERE wid=app.current_wid() AND attempts=0 AND next_retry_at>$2)<64")
 .bind(key).bind(now).bind(expires+300000).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    pub async fn cli_claim_upload(&mut self, key: &str, expires: i64, image: bool) -> Result<()> {
        self.lock_workflow().await?;
        if expires <= now_ms() {
            return Err(CoreError::Invalid);
        }
        let sql = if image {
            "DELETE FROM app.pending_attachment_deletions WHERE wid=app.current_wid() AND object_key=$1 AND attempts=0 AND next_retry_at=$2"
        } else {
            "UPDATE app.pending_attachment_deletions SET next_retry_at=next_retry_at-240000 WHERE wid=app.current_wid() AND object_key=$1 AND attempts=0 AND next_retry_at=$2"
        };
        if sqlx::query(sql)
            .bind(key)
            .bind(expires + 300000)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
            != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn cli_clean_images(&mut self) -> Result<bool> {
        self.lock_workflow().await?;
        let n: i64 = sqlx::query_scalar(SWEEP)
            .bind(now_ms())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        Ok(n == 64)
    }
}

impl<M> PgTx<M> {
    pub async fn cli_history_image(
        &mut self,
        id: &str,
    ) -> Result<Option<(String, String, String, Option<String>)>> {
        sqlx::query_as(HISTORY)
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn cli_bind_image(&mut self, id: &str, file: &str) -> Result<()> {
        if sqlx::query("UPDATE app.cli_history_images SET file_id=$2 WHERE wid=app.current_wid() AND id=$1 AND file_id IS NULL").bind(id).bind(file).execute(self.connection()).await.map_err(db_error)?.rows_affected()!=1{return Err(CoreError::Conflict)}
        Ok(())
    }
}
impl<M> PgTx<M> {
    pub async fn cli_existing_locators(
        &mut self,
        key: &str,
        entries: &[(String, String)],
    ) -> Result<Vec<(String, String, String)>> {
        if entries.is_empty() || entries.len() > 200 {
            return Err(CoreError::Invalid);
        }
        let values = entries
            .iter()
            .map(|(item, locator)| json!({"item":item,"locator":locator}))
            .collect::<Vec<_>>();
        sqlx::query_as(LOCATORS)
            .bind(key)
            .bind(Value::Array(values))
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn cli_search_times(&mut self, keys: &[&str]) -> Result<Vec<(String, i64)>> {
        if keys.len() > 100 {
            return Err(CoreError::Invalid);
        }
        sqlx::query_as(RECENT)
            .bind(keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}

impl PgWrite {
    /// One ordered, bounded batch per frame fragment, including duplicate locators.
    pub async fn cli_locators(
        &mut self,
        key: &str,
        entries: &[(String, String)],
    ) -> Result<Vec<(String, String, String)>> {
        if entries.is_empty() || entries.len() > 200 {
            return Err(CoreError::Invalid);
        }
        let values=entries.iter().map(|(item,locator)|json!({"item":item,"locator":locator,"id":Uuid::new_v4().to_string()})).collect::<Vec<_>>();
        let values = Value::Array(values);
        sqlx::query("INSERT INTO app.cli_history_images(wid,id,session_key,item_id,locator)
          SELECT app.current_wid(),v.id,$1,v.item,v.locator FROM jsonb_to_recordset($2) v(id text,item text,locator text)
          ORDER BY item,locator ON CONFLICT(wid,session_key,item_id,locator) DO NOTHING")
            .bind(key).bind(&values).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query_as(LOCATORS)
            .bind(key)
            .bind(values)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}
const LOCATORS:&str="SELECT h.item_id,h.locator,h.id FROM jsonb_to_recordset($2) v(item text,locator text)
    JOIN app.cli_history_images h ON h.wid=app.current_wid() AND h.session_key=$1 AND h.item_id=v.item AND h.locator=v.locator";
#[cfg(all(test, feature = "test-support"))]
mod plans;
