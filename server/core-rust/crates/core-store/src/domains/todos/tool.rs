use super::*;
use core_domain::domains::routines::trusted;

impl PgWrite {
    async fn replay_todo_tool(&mut self, call: &Tool<'_>, today: &str) -> Result<Option<Value>> {
        let wid = self.context().wid();
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT argument_hash,todo_id FROM app.todo_tool_receipts WHERE wid=$1 AND call_id=$2",
        )
        .bind(wid)
        .bind(call.id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((hash, id)) = prior else {
            return Ok(None);
        };
        if hash != call.hash {
            return Err(invalid("待办调用身份冲突"));
        }
        if call.name == "todo.delete" {
            let deleted: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.todos WHERE wid=$1 AND id=$2 AND owner_user_id=$3 AND deleted_at IS NOT NULL)",
            )
            .bind(wid)
            .bind(&id)
            .bind(OWNER)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if !deleted {
                return Err(invalid(MISSING));
            }
            return Ok(Some(json!({"deleted":true,"todoId":id})));
        }
        Ok(Some(
            json!({"saved":true,"item":self.todo_view(&id,today).await?}),
        ))
    }

    /// Called by the authorized tool broker with the immutable tool call. Receipt writes
    /// and native channel provenance commit with the todo, including status-only saves.
    pub async fn todo_tool(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        call: &Tool<'_>,
        args: &Value,
        today: &str,
    ) -> Result<Value> {
        if call.name == "todo.list" {
            return self.todo_list_tool(port, today).await;
        }
        trusted(self.context())?;
        if !matches!(call.name, "todo.save" | "todo.delete") {
            return Err(invalid("未知的待办能力"));
        }
        if let Some(reply) = self.replay_todo_tool(call, today).await? {
            return Ok(reply);
        }
        let wid = self.context().wid();
        for attempt in 0..3 {
            self.begin_item().await?;
            let outcome = async {
                let (id, response) = if call.name == "todo.delete" {
                    let id = text(&args["todoId"], 100)?;
                    self.act_for(
                        port,
                        &json!({"id":id,"version":args["expectedVersion"],"action":"delete"}),
                        today,
                        "desktop-owner",
                    )
                    .await?;
                    (id.to_string(), json!({"deleted":true,"todoId":id}))
                } else {
                    let item = self.tool_save(port, call, args, today).await?;
                    let id = item["id"].as_str().ok_or(CoreError::Internal)?;
                    let ids = item["attachments"]
                        .as_array()
                        .ok_or(CoreError::Internal)?
                        .iter()
                        .filter_map(|a| a["id"].as_str().map(str::to_owned))
                        .collect::<Vec<_>>();
                    port.propagate(self, id, Some(call), &ids).await?;
                    (id.to_owned(), json!({"saved":true,"item":item}))
                };
                sqlx::query("INSERT INTO app.todo_tool_receipts VALUES($1,$2,$3,$4)")
                    .bind(wid)
                    .bind(call.id)
                    .bind(call.hash)
                    .bind(id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                Ok(response)
            }
            .await;
            match self.end_item(outcome).await? {
                Ok(reply) => return Ok(reply),
                Err(err) => {
                    if let Some(reply) = self.replay_todo_tool(call, today).await? {
                        return Ok(reply);
                    }
                    if err == CoreError::Busy && attempt < 2 {
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(CoreError::Busy)
    }

    async fn tool_save(
        &mut self,
        port: &dyn Hooks<PgWrite>,
        call: &Tool<'_>,
        args: &Value,
        today: &str,
    ) -> Result<Value> {
        let old = if let Some(v) = args.get("todoId") {
            self.todo_view(text(v, 100)?, today).await?
        } else {
            Value::Null
        };
        let new = old.is_null();
        let status = args.get("status");
        if new && status.is_some_and(|s| s != "todo") {
            return Err(invalid(
                "标记完成须先 todo.list，再传 todoId、expectedVersion 和 status=done",
            ));
        }
        if status.is_some_and(|s| s != "todo" && s != "done") {
            return Err(invalid("待办状态只能为 todo（重新打开）或 done（完成）"));
        }
        if new && args["title"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid(
                "新建待办须传 title；修改或完成已有待办须先 todo.list，再传 todoId 和 expectedVersion",
            ));
        }
        if !new && old["version"].as_f64() != args["expectedVersion"].as_f64() {
            return Err(conflict("待办已在其他设备更新，请刷新后重试"));
        }
        let status_only = !new
            && status.is_some()
            && ![
                "title",
                "description",
                "owner",
                "date",
                "priority",
                "steps",
                "attachmentIds",
                "attachment_ids",
            ]
            .iter()
            .any(|k| args.get(k).is_some());
        let mut item = if status_only {
            old
        } else {
            let mut data = if new {
                json!({"id":format!("tool:{}",call.id),"version":0,"owner":"me","description":"","priority":"普通","steps":[]})
            } else {
                old
            };
            // The view displays an empty date for undated todos. Omission must preserve an old raw date.
            if let Some(o) = data.as_object_mut() {
                o.remove("date");
            }
            for k in ["title", "description", "owner", "date", "priority", "steps"] {
                if let Some(v) = args.get(k)
                    && (!v.is_null() || k == "date")
                {
                    data[k] = v.clone()
                }
            }
            if let Some(ids) = args
                .get("attachmentIds")
                .or_else(|| args.get("attachment_ids"))
            {
                data["attachmentIds"] = ids.clone()
            } else if new {
                let sources = port.sources(self, call).await?;
                let mut valid = vec![];
                for id in sources.candidates(args["description"].as_str().unwrap_or("")) {
                    match port.authorize(self, &id, call.bot).await {
                        Ok(()) => valid.push(id),
                        Err(
                            CoreError::Forbidden
                            | CoreError::NotFound
                            | CoreError::Legacy {
                                status: 400 | 403 | 404,
                                ..
                            },
                        ) => continue,
                        Err(e) => return Err(e),
                    }
                }
                if !valid.is_empty() {
                    data["attachmentIds"] = json!(valid)
                }
            }
            self.save_for(port, &data, call.bot, today).await?
        };
        if let Some(status) = status
            && *status != item["status"]
        {
            item=self.act_for(port,&json!({"id":item["id"],"version":item["version"],"action":if status=="done"{"complete"}else{"reopen"}}),today,"desktop-owner").await?
        }
        Ok(item)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn todo_list_tool(&mut self, port: &dyn Hooks<Self>, today: &str) -> Result<Value> {
        trusted(self.context())?;
        let mut items = self.todo_views(today, None).await?;
        for item in &mut items {
            let id = item["id"].as_str().ok_or(CoreError::Internal)?;
            if let Some((context, _)) = port.channel(self, id).await? {
                item["sourceChannel"] = context
            }
        }
        Ok(json!({"items":items}))
    }
}
