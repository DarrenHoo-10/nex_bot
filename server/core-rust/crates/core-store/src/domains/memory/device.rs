use super::*;

impl PgRead {
    pub async fn memory_command_result(
        &mut self,
        receipt: &str,
        session: &str,
        command: &str,
    ) -> Result<Value> {
        let Principal::Device(id) = self.context().principal().clone() else {
            return Err(CoreError::Forbidden);
        };
        let result:Value=opt!(self,"SELECT result FROM app.memory_device_results r WHERE receipt=$1 AND device_id=$2 AND session_digest=$3 AND command=$4
           AND NOT EXISTS (SELECT FROM app.memory_blocked b WHERE b.kind='workspaceMemories' AND b.id=r.result->>'id')",
             receipt,id,hash(session),command).ok_or(CoreError::NotFound)?;
        // For writes that return an active note id, repeat the read ACL.
        // A delete/forget receipt contains only the id and the terminal outcome.
        if matches!(command, "create" | "update") {
            let key = required(&result, "id", 100)?.to_owned();
            if self
                .memory_rows(
                    &Reader::owner("local-owner"),
                    Pool::Note,
                    &Filter {
                        all: true,
                        metadata_only: true,
                        ids: &[key],
                        ..Default::default()
                    },
                    1,
                )
                .await?
                .is_empty()
            {
                return Err(CoreError::NotFound);
            }
        }
        Ok(result)
    }
}
impl PgWrite {
    pub async fn record_memory_command(
        &mut self,
        receipt: &str,
        session: &str,
        command: &str,
        result: &Value,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let Principal::Device(id) = self.context().principal().clone() else {
            return Err(CoreError::Forbidden);
        };
        if receipt.is_empty() || session.is_empty() {
            return Err(CoreError::Invalid);
        }
        let mut safe = json!({});
        for k in [
            "created",
            "deleted",
            "deduplicated",
            "forgotten",
            "count",
            "embedded",
            "pending",
            "embeddingEnabled",
            "version",
        ] {
            if result[k].is_boolean() || result[k].is_number() {
                safe[k] = result[k].clone();
            }
        }
        let item = result.get("item").unwrap_or(result);
        if let Some(key) = item["id"].as_str() {
            validate_content("", key)?;
            safe["id"] = json!(key);
        }
        if item["version"].is_number() {
            safe["version"] = item["version"].clone();
        }
        exec!(self,"INSERT INTO app.memory_device_results(wid,receipt,device_id,session_digest,command,result)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5)",receipt,id,hash(session),command,&safe);
        Ok(safe)
    }
}
