use super::*;

impl<M: Send> PgTx<M> {
    /// None means never committed. A withdrawn result is a consumed key
    /// and is deliberately distinguishable from a miss.
    pub async fn library_command_result(
        &mut self,
        receipt: &str,
        request: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Value>> {
        let row=sqlx::query_as::<_,(String,Option<String>)>(
            "SELECT k.request_hash,r.ciphertext FROM app.library_command_receipts k
             LEFT JOIN app.library_command_results r USING(wid,receipt) WHERE k.wid=$1 AND k.receipt=$2")
            .bind(self.context().wid()).bind(receipt).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((expected, data)) = row else {
            return Ok(None);
        };
        if expected != request {
            return Err(CoreError::InputMismatch);
        }
        let payload: Value = cipher.decrypt_json(&data.ok_or(CoreError::Forbidden)?)?;
        if payload["request"] != request || payload["receipt"] != receipt {
            return Err(CoreError::Forbidden);
        }
        Ok(Some(payload))
    }
}
pub(super) const LOCK_DELETE_BOOK: &str = "SELECT scope FROM app.kb_books
     WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' AND status='active'
     FOR UPDATE";

impl PgWrite {
    /// Acquire the parent before D27 locks the member rows. Membership
    /// changes must serialize with this lock until the transaction ends.
    pub async fn library_lock_delete_book(&mut self, id: &str) -> Result<()> {
        let book = sqlx::query_scalar::<_, String>(LOCK_DELETE_BOOK)
            .bind(self.context().wid())
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        match book.as_deref() {
            Some("workspace") => Ok(()),
            Some(_) => Err(error(
                403,
                "当前入口仅允许删除工作区共享知识库（scope=workspace）",
            )),
            None => Err(error(
                409,
                "审批期间知识库已发生变化，已中止删除，请重新发起确认",
            )),
        }
    }

    /// Called under library_lock, in the exact transaction which performed
    /// the mutation. A deletion never caches its title or the removed body.
    pub async fn library_command_save(
        &mut self,
        receipt: &str,
        request: &str,
        payload: Option<&Value>,
        cipher: &WorkspaceCipher,
        at: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query("INSERT INTO app.library_command_receipts(wid,receipt,request_hash,created_at) VALUES($1,$2,$3,$4)")
            .bind(wid).bind(receipt).bind(request).bind(at).execute(self.connection()).await.map_err(db_error)?;
        let Some(value) = payload else { return Ok(()) };
        if value["request"] != request || value["receipt"] != receipt || !value["refs"].is_array() {
            return Err(CoreError::Invalid);
        }
        sqlx::query(
            "INSERT INTO app.library_command_results(wid,receipt,ciphertext) VALUES($1,$2,$3)",
        )
        .bind(wid)
        .bind(receipt)
        .bind(cipher.encrypt_json(value)?)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        for refs in array(&value["refs"]).chunks(256) {
            sqlx::query(
                "INSERT INTO app.library_command_refs(wid,receipt,book_id,document_id)
                SELECT $1,$2,book,doc FROM jsonb_to_recordset($3) AS d(book text,doc text)",
            )
            .bind(wid)
            .bind(receipt)
            .bind(json!(refs))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(())
    }
}
