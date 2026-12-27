use super::*;
impl PgWrite {
    pub async fn job_tool(
        &mut self,
        port: &dyn Runtime<Self>,
        key: &VaultKey,
        call: &Value,
        args: &Value,
    ) -> Result<Value> {
        if call["tool_name"] == "job.list" {
            return self.job_list_tool(port, call, args).await;
        }
        let now = self.job_lock().await?;
        let id = get(call, "id")?;
        let action = get(call, "tool_name")?;
        let task = get(call, "task_id")?;
        let ctx = port.context(self, task).await?;
        use core_domain::domains::runtime::catalog::Origin;
        if !ctx.source.permits(
            if ctx.job {
                Origin::Job
            } else {
                Origin::Delegated
            },
            action,
        ) {
            return Err(CoreError::Forbidden);
        }
        let hash = get(call, "argument_hash")?;
        let receipt:Option<(String,Value)>=sqlx::query_as("SELECT argument_hash,result_json::jsonb FROM app.job_tool_receipts WHERE wid=$1 AND call_id=$2")
            .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((prior, result)) = receipt {
            if prior != hash {
                return Err(invalid("后台任务调用身份冲突"));
            }
            return Ok(result);
        }
        let bot = get(call, "bot_id")?;
        let result = match action {
            "job.split" => {
                if !ctx.private {
                    return Err(invalid("请在助手私聊中拆开任务；这里改用 job.start"));
                }
                let split = self
                    .split_jobs(port, bot, task, &format!("job-split:{id}"), args)
                    .await?;
                let jobs = split["parts"]
                    .as_array()
                    .ok_or(CoreError::Internal)?
                    .iter()
                    .map(|v| json!({"jobId":v["id"],"title":v["title"],"stage":v["stage"]}))
                    .collect::<Vec<_>>();
                json!({"splitId":split["id"],"jobs":jobs,"next":"用一句话告诉用户你怎么拆的，然后结束本轮。全部做完后系统会叫你合成一份答复，不要等待或轮询。"})
            }
            "job.start" => {
                let mut draft = json!({"botId":bot,"originTaskId":task,"sourceKey":format!("job-start:{id}"),"title":args["title"],
                    "note":args["note"],"done":args["done"],"deviceId":args["deviceId"]});
                if let Some(refs) = args.get("sources") {
                    draft["sources"] = refs.clone()
                }
                let row = self.start_job(port, &draft).await?;
                let job = self.job(port, get(&row, "jobId")?).await?;
                json!({"jobId":row["jobId"],"stage":job.view["stage"]})
            }
            "job.archive" | "job.restore" => {
                if !ctx.private {
                    return Err(invalid("请在助手私聊中管理后台任务"));
                }
                let sources = self.job_sources(port, task, &json!({}), None).await?;
                let trigger = sources
                    .messages
                    .iter()
                    .find(|m| m.trigger)
                    .ok_or_else(|| invalid("需要用户当前指令"))?;
                self.change_archive(port,&action[4..],&json!({"botId":bot,"clientId":id,"targets":args["targets"],"batchId":args["batchId"]}),"agent",Some(&trigger.id)).await?
            }
            "job.keep" => {
                if !ctx.private {
                    return Err(invalid("请在助手私聊中留下帮手"));
                }
                self.keep_job(port, args, Some(bot)).await?
            }
            "job.message" | "job.stop" => {
                let job_id = text(&args["jobId"], 100)?;
                let job = self.job(port, job_id).await?;
                let v = job.view;
                if v["botId"] != bot
                    || (ctx.from_external_bot && !job.facts.from_external_bot)
                    || job.raw["hidden"] == true
                    || (!ctx.private
                        && (!v["archivedAt"].is_null()
                            || ctx.topic.is_some() && ctx.topic != job.facts.topic
                            || ctx.topic.is_none() && ctx.external))
                {
                    return Err(invalid(MISSING));
                }
                if !args["taskId"].is_null()
                    && (args["taskId"] != v["taskId"] || args["version"] != v["version"])
                {
                    return Err(invalid("后台任务已变化，请重新查询"));
                }
                if action == "job.stop" {
                    if v["canStop"] != true {
                        return Err(invalid("当前状态不能停止"));
                    }
                    self.stop_job(port, args, "用户停止了后台任务").await?
                } else {
                    if (v["stage"] == "failed" || !v["archivedAt"].is_null())
                        && args["taskId"].is_null()
                    {
                        return Err(invalid(
                            "请先 job.list 核对要继续的任务，传入 taskId 和 version",
                        ));
                    }
                    let sources = self.job_sources(port, task, args, Some(job_id)).await?;
                    let refs = sources
                        .messages
                        .iter()
                        .map(|m| format!("message:{}", m.id))
                        .collect::<Vec<_>>()
                        .join("、");
                    let note = optional(&args["text"], 2000)?;
                    let mut body = format!("用户在主对话中说（{refs}）：");
                    if !sources.messages.is_empty() {
                        body.push('\n');
                        body.push_str(
                            &sources
                                .messages
                                .iter()
                                .map(|m| m.content.as_str())
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        )
                    }
                    if !note.is_empty() {
                        body.push_str(&format!("\n主对话备注：{note}"))
                    }
                    self.job_input(
                        port,
                        &json!({"jobId":job_id,"text":body,"clientId":format!("job-msg:{id}")}),
                        "owner",
                        Some(&ctx.session),
                        false,
                    )
                    .await?;
                    json!({"jobId":job_id,"stage":self.job(port,job_id).await?.view["stage"]})
                }
            }
            _ => {
                if !ctx.job {
                    return Err(invalid("只有后台任务自己可以回报或记录进度"));
                }
                let jid:String=sqlx::query_scalar("SELECT j.id FROM app.agent_jobs j JOIN app.tasks t ON j.wid=t.wid AND j.conversation_id=t.conversation_id
                    WHERE j.wid=$1 AND j.bot_id=$2 AND t.id=$3 AND j.stopped_at IS NULL AND t.ended_at IS NULL")
                    .bind(self.context().wid()).bind(bot).bind(task).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(MISSING))?;
                if action == "job.progress" {
                    let progress = self.vault_redact(key, text(&args["text"], 200)?).await?;
                    sqlx::query("UPDATE app.agent_jobs SET progress=$3,progress_at=$4 WHERE wid=$1 AND id=$2")
                        .bind(self.context().wid()).bind(jid).bind(progress).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    json!({"saved":true})
                } else if action == "job.report" {
                    let state = args["state"].as_str().unwrap_or("");
                    if !matches!(
                        state,
                        "ready" | "question" | "blocked" | "failed" | "dropped"
                    ) {
                        return Err(invalid(
                            "state 须为 ready、question、blocked、failed 或 dropped",
                        ));
                    }
                    let masks = self.vault_masks(key).await?;
                    let summary = masks.redact(text(&args["summary"], 600)?);
                    let question = if state == "question" {
                        Some(masks.redact(text(&args["question"], 300)?))
                    } else {
                        if args.get("question").is_some() {
                            return Err(invalid("只有 state=question 时才能附问题"));
                        }
                        None
                    };
                    let waiting = args.get("waitingFor").map(|v| text(v, 200)).transpose()?;
                    if let Some(w) = waiting {
                        let fields = w.split(':').collect::<Vec<_>>();
                        if state != "blocked"
                            || fields.len() != 3
                            || fields[0] != "resource"
                            || fields[1..].iter().any(|s| {
                                s.is_empty()
                                    || !s.bytes().all(|b| {
                                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
                                    })
                            })
                        {
                            return Err(invalid(
                                "waitingFor 只用于 blocked，取值为工具返回的 resource:<设备>:<资源>",
                            ));
                        }
                    }
                    let detail = if args["detail"].is_null() {
                        ""
                    } else {
                        args["detail"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| s.encode_utf16().count() <= 6000)
                            .ok_or_else(|| invalid("detail 须为不超过 6000 字的文本"))?
                    };
                    if detail.is_empty()
                        && matches!(state, "ready" | "blocked" | "failed")
                        && self.job(port, &jid).await?.facts.used_tool
                    {
                        return Err(invalid(
                            "本轮调用过工具且状态为 ready、blocked 或 failed，必须填写 detail（不超过 6000 字），写给主对话看：包括做过的操作和结果、失败的操作和原因、关键编号/路径/版本/数字，以及原文位置（entry:、message: 或文件路径）。",
                        ));
                    }
                    let detail = if detail.is_empty() {
                        None
                    } else {
                        Some(masks.redact(detail))
                    };
                    self.record_job_report(&jid,task,&json!({"state":state,"summary":summary,"question":question,"waitingFor":waiting,"detail":detail}),false,now).await?;
                    json!({"recorded":true})
                } else {
                    return Err(invalid("未知的后台任务能力"));
                }
            }
        };
        sqlx::query("INSERT INTO app.job_tool_receipts VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(self.context().wid())
            .bind(id)
            .bind(hash)
            .bind(result.to_string())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(result)
    }
}

impl PgWrite {
    /// D27 calls within the same locked transaction as the forget plan.
    pub async fn redact_job_receipts(&mut self, task_ids: &[String]) -> Result<()> {
        trusted(self.context())?;
        if task_ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        sqlx::query(
            r#"UPDATE app.job_tool_receipts SET result_json='{"forgotten":true}'
          WHERE wid=$1 AND result_json<>'{"forgotten":true}' AND call_id IN (
            SELECT id FROM app.tool_calls WHERE wid=$1 AND task_id=ANY($2)
          )"#,
        )
        .bind(self.context().wid())
        .bind(task_ids)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    pub async fn job_list_tool(
        &mut self,
        port: &dyn Reader<Self>,
        call: &Value,
        args: &Value,
    ) -> Result<Value> {
        trusted(self.context())?;
        if call["tool_name"] != "job.list" {
            return Err(CoreError::Forbidden);
        }
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT argument_hash FROM app.job_tool_receipts WHERE wid=$1 AND call_id=$2",
        )
        .bind(self.context().wid())
        .bind(get(call, "id")?)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if previous.is_some_and(|old| call["argument_hash"] != old) {
            return Err(invalid("后台任务调用身份冲突"));
        }
        let bot = get(call, "bot_id")?;
        let ctx = port.context(self, get(call, "task_id")?).await?;
        if !ctx.source.allows("job.list") {
            return Err(CoreError::Forbidden);
        }
        if !ctx.private && !args["scope"].is_null() && args["scope"] != "active" {
            return Err(invalid("请在助手私聊中查看后台任务历史"));
        }
        if !ctx.private && ctx.external && ctx.topic.is_none() {
            return Ok(json!({"jobs":[],"nextOffset":null}));
        }
        let mut page = self
            .job_page(
                port,
                bot,
                args,
                if ctx.private {
                    None
                } else {
                    ctx.topic.as_deref()
                },
            )
            .await?;
        if ctx.private {
            let batch:Option<String>=sqlx::query_scalar("SELECT id FROM app.job_archive_batches WHERE wid=$1 AND bot_id=$2 AND source='agent' AND action='archive' ORDER BY created_at DESC,legacy_seq DESC LIMIT 1")
                        .bind(self.context().wid()).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
            page["latestAgentBatchId"] = json!(batch)
        } else {
            for item in page["jobs"].as_array_mut().ok_or(CoreError::Internal)? {
                item.as_object_mut()
                    .ok_or(CoreError::Internal)?
                    .retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "id" | "title" | "stage" | "progress" | "taskId" | "version"
                        )
                    })
            }
        }
        Ok(page)
    }
}
