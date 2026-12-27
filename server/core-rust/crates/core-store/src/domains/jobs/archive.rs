use super::*;
pub(super) const SWEEP_PAGE: &str = "SELECT id,legacy_seq FROM app.agent_jobs WHERE wid=$1 AND ($2::bigint IS NULL OR legacy_seq>$2) ORDER BY legacy_seq LIMIT 100";
pub(super) fn sweep_query() -> String {
    selection(
        "AND j.id=ANY($2)",
        "SELECT to_jsonb(q)-'wid' FROM jobs q WHERE NOT hidden AND NOT history AND archived_at IS NULL AND round_end IS NOT NULL AND state IN ('failed','blocked','question') AND reported_task=task_id AND message_id IS NOT NULL AND activity<=$3 ORDER BY legacy_seq",
    )
}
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
        let ids = targets
            .iter()
            .map(|v| get(v, "id"))
            .collect::<Result<Vec<_>>>()?;
        let rows = sqlx::query_scalar(&selection(
            "AND j.bot_id=$2 AND j.id=ANY($3)",
            "SELECT to_jsonb(f)-'wid' FROM facts f WHERE NOT hidden",
        ))
        .bind(wid)
        .bind(bot)
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let current = self.project_jobs(port, rows).await?;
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
    pub async fn sweep_jobs(&mut self, port: &dyn Reader<Self>) -> Result<bool> {
        let now = self.job_lock().await?;
        if self.batch_full() {
            return Ok(true);
        }
        let mut scan = self.workflow_page("jobs.archive").await?;
        let cursor = scan.after.as_i64();
        let page: Vec<(String, i64)> = sqlx::query_as(SWEEP_PAGE)
            .bind(self.context().wid())
            .bind(cursor)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let full = page.len() == 100;
        if page.is_empty() {
            return scan.finish(self, false).await;
        }
        let ids: Vec<&str> = page.iter().map(|p| p.0.as_str()).collect();
        let rows: Vec<Value> = sqlx::query_scalar(&sweep_query())
            .bind(self.context().wid())
            .bind(ids)
            .bind(now - 24 * HOUR)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        // Auto-archive in scan order. A blocked bot must not roll back or
        // skip a different target, including another job of the same bot.
        for row in rows {
            if self.batch_full() {
                break;
            }
            let seq = row["legacy_seq"].clone();
            let id = get(&row, "id")?.to_owned();
            self.begin_item().await?;
            let outcome = async {
                let job = self
                    .project_jobs(port, vec![row])
                    .await?
                    .pop()
                    .ok_or(CoreError::Internal)?;
                if !job.history && job.view["archiveAt"].as_i64().is_some_and(|at| at <= now) {
                    let v = job.view;
                    let request = json!({
                        "botId":v["botId"], "clientId":Uuid::new_v4(),
                        "targets":[{"id":v["id"], "taskId":v["taskId"], "version":v["version"]}]
                    });
                    self.change_archive(port, "archive", &request, "auto", None)
                        .await?;
                }
                Ok(())
            }
            .await;
            let item = self.finish_workflow_item(outcome).await?;
            scan.advance(seq, &item);
            if item.failed() {
                self.record_job_issue("archive", &id, now).await?;
            }
        }
        if !self.batch_full() {
            scan.after = json!(page.last().map(|p| p.1));
        }
        scan.finish(self, full).await
    }
}

impl PgWrite {
    pub(crate) async fn stop_archived_jobs(&mut self, bot: &str, now: i64) -> Result<()> {
        let statement = selection(
            "AND j.bot_id=$2",
            "UPDATE app.agent_jobs SET stopped_at=$3 WHERE wid=$1 AND bot_id=$2 AND stopped_at IS NULL AND id IN (SELECT id FROM jobs WHERE NOT history)",
        );
        sqlx::query(&statement)
            .bind(self.context().wid())
            .bind(bot)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}
