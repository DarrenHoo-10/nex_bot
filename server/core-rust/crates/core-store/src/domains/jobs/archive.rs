use super::*;
impl PgWrite {
    pub async fn change_archive(
        &mut self,
        port: &dyn Reader<Self>,
        action: &str,
        args: &Value,
        source: &str,
        message: Option<&str>,
    ) -> Result<Value> {
        let now = self.job_lock().await?;
        let wid = self.context().wid();
        let bot = text(&args["botId"], 100)?;
        let client = text(&args["clientId"], 100)?;
        let key = legacy_hash(&json!([bot, source, client]));
        let signature = legacy_hash(&json!([action, args["targets"], args["batchId"]]));
        let prior:Option<(String,Value)>=sqlx::query_as("SELECT argument_hash,result_json::jsonb FROM app.job_archive_batches WHERE wid=$1 AND request_key=$2")
            .bind(wid).bind(&key).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((hash, result)) = prior {
            if signature != hash {
                return Err(invalid("任务操作标识冲突"));
            }
            return Ok(result);
        }
        let undo = !args["batchId"].is_null();
        let input = if undo {
            if action != "restore" || !args["targets"].is_null() {
                return Err(invalid("撤销时请只指定归档批次"));
            }
            sqlx::query_scalar("SELECT result_json::jsonb->'changed' FROM app.job_archive_batches WHERE wid=$1 AND bot_id=$2 AND id=$3 AND action='archive'")
                .bind(wid).bind(bot).bind(text(&args["batchId"],100)?).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("找不到归档批次"))?
        } else {
            args["targets"].clone()
        };
        let mut changed = vec![];
        let mut skipped = vec![];
        let batch = Uuid::new_v4().to_string();
        let archive = action == "archive";
        if !archive && action != "restore" {
            return Err(CoreError::Invalid);
        }
        let targets = targets(&input)?;
        let current = self.jobs(port, Some(bot), None, None).await?;
        for mut t in targets {
            let Some(j) = current
                .iter()
                .find(|j| j.view["id"] == t["id"] && j.raw["hidden"] != true)
            else {
                if !undo {
                    return Err(invalid("后台任务不存在或无权操作"));
                }
                skipped.push(json!({"id":t["id"],"reason":"任务已移除"}));
                continue;
            };
            let v = &j.view;
            let stale = t["taskId"] != v["taskId"]
                || t["version"] != v["version"]
                || (undo && args["batchId"] != v["archiveBatchId"]);
            let permitted = v[if archive { "canArchive" } else { "canRestore" }] == true;
            if stale
                || !permitted
                || source == "auto" && v["archiveAt"].as_i64().is_none_or(|at| at > now)
            {
                skipped.push(
                    json!({"id":t["id"],"reason":if stale{"任务已变化"}else{"当前状态不允许"}}),
                );
                continue;
            }
            let version = num(v, "version")? + 1;
            sqlx::query("INSERT INTO app.job_archive_state VALUES($1,$2,$3,$4,$5,$6,$7,$8)
                ON CONFLICT(wid,job_id) DO UPDATE SET task_id=$3,version=$4,archived_at=$5,restored_at=$6,source=$7,batch_id=$8")
                .bind(wid).bind(get(&t,"id")?).bind(get(&t,"taskId")?).bind(version).bind(archive.then_some(now)).bind((!archive).then_some(now))
                .bind(source).bind(&batch).execute(self.connection()).await.map_err(db_error)?;
            t["version"] = json!(version);
            changed.push(t)
        }
        let result = json!({"batchId":batch,"changed":changed,"skipped":skipped});
        sqlx::query("INSERT INTO app.job_archive_batches(wid,id,bot_id,request_key,argument_hash,source,message_id,action,result_json,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(wid).bind(batch).bind(bot).bind(key).bind(signature).bind(source).bind(message).bind(action).bind(result.to_string()).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(result)
    }
    pub async fn sweep_jobs(&mut self, port: &dyn Reader<Self>) -> Result<()> {
        let now = self.job_lock().await?;
        let mut by_bot = std::collections::BTreeMap::<String, Vec<Value>>::new();
        for j in self.jobs(port, None, None, None).await? {
            if j.history || j.view["archiveAt"].as_i64().is_none_or(|t| t > now) {
                continue;
            }
            let v = j.view;
            by_bot
                .entry(get(&v, "botId")?.to_owned())
                .or_default()
                .push(json!({"id":v["id"],"taskId":v["taskId"],"version":v["version"]}));
        }
        for (bot, list) in by_bot {
            for batch in list.chunks(100) {
                self.change_archive(
                    port,
                    "archive",
                    &json!({"botId":bot,"targets":batch,"clientId":Uuid::new_v4()}),
                    "auto",
                    None,
                )
                .await?;
            }
        }
        Ok(())
    }
}
