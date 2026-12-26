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
        if let Some(previous) = result["supersededId"].as_str() {
            validate_content("", previous)?;
            safe["supersededId"] = json!(previous);
        }
        if item["version"].is_number() {
            safe["version"] = item["version"].clone();
        }
        exec!(self,"INSERT INTO app.memory_device_results(wid,receipt,device_id,session_digest,command,result)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5)",receipt,id,hash(session),command,&safe);
        if let Some(key) = safe["id"].as_str() {
            self.memory_audit(
                &format!("memory.{command}"),
                &format!("cli-session:{session}"),
                key,
                safe["version"].as_i64().unwrap_or_default(),
                now(),
            )
            .await?;
        }
        Ok(safe)
    }
}

impl PgRead {
    /// The command surface only returns bounded summaries. Show deleted
    /// entries as tombstones, never as a path back to a withdrawn body.
    pub async fn device_memory_list(
        &mut self,
        filter: &Filter<'_>,
        status: &str,
        limit: i64,
    ) -> Result<(Vec<Value>, i64)> {
        if !matches!(self.context().principal(), Principal::Device(_)) {
            return Err(CoreError::Forbidden);
        }
        if filter.project_only && filter.project.is_none() {
            return Ok((vec![], 0));
        }
        let status = match status {
            "superseded" | "deleted" | "all" => status,
            _ => "active",
        };
        let sql=format!("SELECT jsonb_build_object('id',n.id,'scope',n.scope,'projectKey',n.project_key,'kind',n.kind,
                'title',CASE WHEN n.status='deleted' THEN '[已删除]' ELSE n.title END,
                'content',CASE WHEN n.status='deleted' THEN '' ELSE n.content END,
                'tags',CASE WHEN n.status='deleted' THEN '[]'::jsonb ELSE n.tags_json::jsonb END,
                'sourceKind',n.source_kind,'status',n.status,'version',n.version,'updatedAt',n.updated_at),count(*) OVER()
            FROM app.workspace_memories n
            WHERE n.wid=app.current_wid() AND n.workspace_id='personal' AND n.owner_user_id=$1
              AND (n.scope='workspace' AND NOT $3 OR n.scope='project' AND (n.project_key=$4 OR $5))
              AND ($6='all' OR n.status=$6) AND ($7::text IS NULL OR n.kind=$7)
              AND NOT (n.status='deleted' AND (n.source_ref LIKE 'forgotten:%' OR n.content=''))
              AND n.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')
              AND (n.source_ref NOT LIKE 'doc:%' OR EXISTS(SELECT FROM app.memory_documents d
                WHERE (n.source_ref='doc:'||d.id OR starts_with(n.source_ref,'doc:'||d.id||':')) AND {DOCUMENT_VISIBLE}))
            ORDER BY n.updated_at DESC,n.id DESC LIMIT $8");
        let rows: Vec<(Value, i64)> = sqlx::query_as(&sql)
            .bind("local-owner")
            .bind(false)
            .bind(filter.project_only)
            .bind(filter.project)
            .bind(filter.all)
            .bind(status)
            .bind(filter.kind)
            .bind(limit.clamp(1, 200))
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let total = rows.first().map_or(0, |r| r.1);
        Ok((rows.into_iter().map(|r| r.0).collect(), total))
    }

    pub async fn device_project(&mut self, key: &str) -> Result<(String, bool)> {
        if !matches!(self.context().principal(), Principal::Device(_)) {
            return Err(CoreError::Forbidden);
        }
        sqlx::query_as("WITH target AS (SELECT coalesce((SELECT target FROM app.matter_aliases WHERE project_key=$1),$1) AS name)
            SELECT name,EXISTS(SELECT FROM app.kb_books k WHERE k.owner_user_id='local-owner' AND k.workspace_id='personal' AND k.scope='workspace'
              AND k.project_key=name AND k.status='active' AND k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind IN ('matchedKbBooks','kbBooks'))) FROM target")
            .bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
}
