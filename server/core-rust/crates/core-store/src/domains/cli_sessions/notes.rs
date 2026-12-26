use super::*;
fn context(v: &Value) -> Option<Value> {
    let get = |k: &str| v[k].as_str().filter(|s| s.encode_utf16().count() <= 32);
    Some(json!({"prefix":get("prefix")?,"suffix":get("suffix")?}))
}
fn content(stored: &str, c: &WorkspaceCipher) -> Value {
    let raw: Value = c.decrypt_json(stored).unwrap_or(Value::Null);
    let mut out = json!({"quote":raw["quote"].as_str().unwrap_or_default(),"body":raw["body"].as_str().unwrap_or_default()});
    if let Some(ctx) = context(&raw["context"]) {
        out["context"] = ctx
    }
    out
}
fn note(row: &Value, c: &WorkspaceCipher) -> Result<Value> {
    let mut v = content(field(row, "content")?, c);
    for (k, col) in [
        ("id", "id"),
        ("sessionKey", "session_key"),
        ("message", "message_id"),
        ("num", "num"),
        ("start", "sel_start"),
        ("end", "sel_end"),
        ("version", "version"),
        ("createdAt", "created_at"),
        ("updatedAt", "updated_at"),
    ] {
        v[k] = row[col].clone()
    }
    Ok(v)
}
fn checked<'a>(b: &'a Value, k: &str, n: usize) -> Result<&'a str> {
    let s = field(b, k)?;
    if s.trim().is_empty() {
        return Err(CoreError::Invalid);
    }
    if s.encode_utf16().count() > n {
        return Err(CoreError::TooLarge);
    }
    Ok(s)
}
impl<M> PgTx<M> {
    pub async fn cli_notes(&mut self, key: &str, c: &WorkspaceCipher) -> Result<Value> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(n)||jsonb_build_object('session_key',w.session_key) FROM app.cli_agent_notes n JOIN app.cli_agent_workbench w ON n.wid=w.wid AND n.workbench_id=w.id WHERE w.wid=app.current_wid() AND (w.id=$1 OR w.session_key=$1) AND w.deleted_at IS NULL ORDER BY n.created_at,n.id LIMIT 500")
 .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(json!({"notes":rows.iter().map(|r|note(r,c)).collect::<Result<Vec<_>>>()?}))
    }
    pub async fn cli_board_ref(&mut self, key: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(w) FROM app.cli_agent_workbench w WHERE wid=app.current_wid() AND (session_key=$1 OR id=$1) AND deleted_at IS NULL ORDER BY updated_at DESC,legacy_seq DESC LIMIT 1")
 .bind(key).fetch_optional(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn cli_note(&mut self, path: &str, b: &Value, c: &WorkspaceCipher) -> Result<Value> {
        let now = now_ms();
        let new_id = Uuid::new_v4().to_string();
        let id = if path == "notes" && b.get("id").is_none() {
            &new_id
        } else {
            checked(b, "id", 128)?
        };
        if path == "notes" {
            let message = checked(b, "message", 200)?;
            let mut content =
                json!({"quote":checked(b,"quote",8000)?,"body":checked(b,"body",4000)?});
            if let Some(ctx) = b.get("context") {
                content["context"] = context(ctx).ok_or(CoreError::Invalid)?
            }
            let start = b.get("start").map(counter).transpose()?;
            let end = b.get("end").map(counter).transpose()?;
            if !matches!((start, end), (None, None))
                && !matches!((start,end),(Some(a),Some(z)) if a<z&&z<=10000000)
            {
                return Err(CoreError::Invalid);
            }
            let wb = if let Some(key) = b["key"].as_str() {
                self.cli_board_id(key).await?
            } else {
                let wb = checked(b, "workbenchId", 128)?;
                sqlx::query_scalar("SELECT id FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL FOR UPDATE").bind(wb).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?
            };
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_notes WHERE wid=app.current_wid() AND workbench_id=$1").bind(&wb).fetch_one(self.connection()).await.map_err(db_error)?;
            let num = b.get("num").map(counter).transpose()?.unwrap_or(count + 1);
            if !(1..=100000).contains(&num) {
                return Err(CoreError::Invalid);
            }
            let prior:Option<String>=sqlx::query_scalar("SELECT workbench_id FROM app.cli_agent_notes WHERE wid=app.current_wid() AND id=$1").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(existing) = prior {
                if existing != wb {
                    return Err(CoreError::Conflict);
                }
            } else {
                if count >= 500 {
                    return Err(CoreError::TooLarge);
                }
                sqlx::query("INSERT INTO app.cli_agent_notes(wid,id,workbench_id,message_id,num,sel_start,sel_end,content,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$8)")
 .bind(id).bind(wb).bind(message).bind(num).bind(start).bind(end).bind(c.encrypt_json(&content)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
            }
        } else {
            let version = counter(&b["expectedVersion"])?;
            let (stored,ver):(String,i64)=sqlx::query_as("SELECT content,version FROM app.cli_agent_notes WHERE wid=app.current_wid() AND id=$1 FOR UPDATE").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
            if version != ver {
                return Err(CoreError::Conflict);
            }
            if path == "notes/delete" {
                sqlx::query(
                    "DELETE FROM app.cli_agent_notes WHERE wid=app.current_wid() AND id=$1",
                )
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                return Ok(json!({"ok":true}));
            }
            let mut content: Value = c.decrypt_json(&stored)?;
            if !content["quote"].is_string() || !content["body"].is_string() {
                return Err(CoreError::Invalid);
            }
            content["body"] = json!(checked(b, "body", 4000)?);
            sqlx::query("UPDATE app.cli_agent_notes SET content=$2,version=version+1,updated_at=$3 WHERE wid=app.current_wid() AND id=$1").bind(id).bind(c.encrypt_json(&content)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(n)||jsonb_build_object('session_key',w.session_key) FROM app.cli_agent_notes n JOIN app.cli_agent_workbench w ON n.wid=w.wid AND n.workbench_id=w.id WHERE n.wid=app.current_wid() AND n.id=$1")
 .bind(id).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(json!({"note":note(&row,c)?}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn note_context_and_damaged_cache() {
        let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        assert_eq!(content("invalid", &cipher), json!({"quote":"","body":""}));
        let ctx = json!({"prefix":"🌐".repeat(16),"suffix":"","extra":true});
        assert!(context(&ctx).unwrap().get("extra").is_none());
        assert!(context(&json!({"prefix":"🌐".repeat(17),"suffix":""})).is_none());
        assert!(context(&json!({"prefix":"a"})).is_none());
    }
    #[test]
    fn utf16_limits() {
        let v = json!({"body":"🌐".repeat(2001)});
        assert_eq!(checked(&v, "body", 4000), Err(CoreError::TooLarge));
    }
}
