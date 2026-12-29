use super::*;

impl Workspace {
    pub(super) async fn upload(&self, tx: &mut PgWrite, r: &ext::Resource<'_>) -> Result<Value> {
        let bot = &r.actor.id;
        let name = tx
            .vault_redact(&self.vault, todos::text(&r.input["name"], 200)?)
            .await?;
        let data = json!({"botId":bot,"name":name,"data":r.input["data"]});
        let upload = attachments::upload(&data, &self.cipher)?;
        let file = &upload.file;
        let key = self
            .devices
            .get()
            .map(|p| p.object_key(&file.id))
            .transpose()?
            .flatten();
        let url = format!("/api/attachments/{}", file.id);
        let link = format!("[{}]({url})", file.name.replace(['[', ']', '\\'], "_"));
        let reply = json!({"id":file.id,"botId":bot,"name":file.name,"mime":file.mime,"size":file.size,
          "url":url,"downloadPath":format!("/api/ext/v1/attachments/{}",file.id),"markdown":link});
        let cli = tx.cli_bytes().await?;
        tx.save_attachment(upload, &format!("ext-bot:{bot}"), cli, key.as_deref())
            .await?;
        Ok(reply)
    }

    pub(super) async fn todo_write(
        &self,
        tx: &mut PgWrite,
        r: &ext::Resource<'_>,
    ) -> Result<Value> {
        let today = todos::today(SystemTime::now())?;
        let bot = &r.actor.id;
        let v = r.input;
        let bridge = self.bridge();
        let edit = r.operation == Op::EditTodo;
        let mut item = if edit {
            let key = core_domain::domains::conversations::text(r.object, 100)?;
            let mut current = tx
                .todo_views(&today, Some(key))
                .await?
                .pop()
                .ok_or_else(|| todos::invalid("待办不存在或已删除"))?;
            if let Some(version) = v.get("version") {
                current["version"] = json!(ext::clamp(version, 0, 1, 1_000_000));
            }
            let action = v["action"].as_str().unwrap_or("").trim();
            if !action.is_empty() {
                if !matches!(action, "complete" | "reopen") {
                    return Err(CoreError::Forbidden);
                }
                let command = json!({"id":key,"version":current["version"],"action":action});
                return tx
                    .act_for(&bridge, &command, &today, &format!("ext-bot:{bot}"))
                    .await;
            }
            current
        } else {
            let key = todos::optional(&v["id"], 100)?;
            json!({"id":if key.is_empty(){id()}else{key.to_owned()},"version":0,
                "owner":"me","priority":"普通","description":"","date":null,"steps":[]})
        };
        for key in ["title", "description", "owner", "priority", "date"] {
            if let Some(value) = v.get(key) {
                if !edit
                    && matches!(key, "owner" | "priority")
                    && todos::optional(value, 100)?.is_empty()
                {
                    continue;
                }
                item[key] = if key == "date" && value == "" {
                    Value::Null
                } else {
                    value.clone()
                };
            }
        }
        if let Some(steps) = v.get("steps") {
            let steps = steps
                .as_array()
                .filter(|s| s.len() <= 50)
                .ok_or_else(|| todos::invalid("待办步骤列表无效"))?;
            item["steps"] = Value::Array(
                steps
                    .iter()
                    .map(|s| {
                        if s.is_string() {
                            json!({"text":s,"done":false})
                        } else {
                            json!({"text":s["text"],"done":s["done"]==true})
                        }
                    })
                    .collect(),
            );
        }
        // Omitted attachments stay bound. A caller cannot enlist another
        // session's upload through the owner-only attachmentIds field.
        item.as_object_mut()
            .ok_or(CoreError::Internal)?
            .remove("attachmentIds");
        tx.save_for(&bridge, &item, Some(bot), &today).await
    }
}
