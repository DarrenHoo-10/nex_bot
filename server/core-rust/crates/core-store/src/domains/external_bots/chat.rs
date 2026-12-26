use super::*;
use core_domain::domains::groups::instruction;
const UNREAD:&str="WITH unseen AS (
 SELECT g.id,g.name,m.seq FROM app.group_members gm JOIN app.native_groups g ON (g.wid,g.id)=(gm.wid,gm.group_id)
 JOIN app.external_bot_group_cursors c ON (c.wid,c.group_id,c.bot_id)=(gm.wid,gm.group_id,gm.bot_id)
 JOIN app.group_messages m ON (m.wid,m.group_id)=(g.wid,g.id)
 WHERE gm.wid=$1 AND gm.bot_id=$2 AND g.archived=0 AND m.deleted_at IS NULL
 AND m.seq>greatest(c.read_seq,c.joined_seq) AND m.sender_id IS DISTINCT FROM gm.bot_id
 UNION ALL
 SELECT g.id,g.name,m.seq FROM app.group_deliveries d JOIN app.group_messages m ON (d.wid,d.message_id,d.group_id)=(m.wid,m.id,m.group_id)
 JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
 JOIN app.group_members gm ON (gm.wid,gm.group_id,gm.bot_id)=(g.wid,g.id,d.bot_id)
 JOIN app.external_bot_group_cursors c ON (c.wid,c.group_id,c.bot_id)=(gm.wid,gm.group_id,gm.bot_id)
 WHERE d.wid=$1 AND d.bot_id=$2 AND d.status='running' AND d.external_unread=1 AND g.archived=0
 AND m.deleted_at IS NULL AND m.seq>c.joined_seq AND (m.seq<=c.read_seq OR m.sender_id=d.bot_id)
 ) SELECT id,name,count(*),max(seq) FROM unseen GROUP BY id,name ORDER BY id";
impl PgWrite {
    /// D13 uses this boundary even when its local marker predates the imported membership.
    pub async fn external_joined(&mut self, group: &str, bot: &str) -> Result<i64> {
        sqlx::query_scalar("SELECT joined_seq FROM app.external_bot_group_cursors WHERE wid=$1 AND group_id=$2 AND bot_id=$3")
 .bind(self.context().wid()).bind(group).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)
    }
    pub async fn external_membership(
        &mut self,
        group: &str,
        bot: &str,
        joined: Option<i64>,
    ) -> Result<()> {
        // The membership triggers install and remove both cursor columns, including for direct DML.
        let cursor:Option<i64>=sqlx::query_scalar("SELECT joined_seq FROM app.external_bot_group_cursors WHERE wid=$1 AND group_id=$2 AND bot_id=$3")
 .bind(self.context().wid()).bind(group).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        if cursor != joined {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn external_signal(
        &mut self,
        svc: &Services<'_>,
        hash: &str,
        again: bool,
    ) -> Result<Value> {
        let row = self.credentials(hash, true, again).await?;
        self.external_inbox(svc, &row, true).await
    }
    pub(super) async fn external_inbox(
        &mut self,
        svc: &Services<'_>,
        row: &Value,
        signal: bool,
    ) -> Result<Value> {
        let bot = get(row, "bot_id")?;
        let dm = svc
            .port
            .mail(
                self,
                bot,
                Mail::Unread {
                    after: num(row, "inbox_read_seq")?,
                },
            )
            .await?;
        let mut total = num(&dm, "count")?;
        let dm_seq = num(&dm, "seq")?;
        let mut group_seq = 0;
        let mut chats = vec![];
        if total > 0 {
            chats.push(json!({"chatId":"dm","kind":"dm","name":"主人私聊","unread":total}))
        }
        let groups: Vec<(String, String, i64, i64)> = sqlx::query_as(UNREAD)
            .bind(self.context().wid())
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for (id, name, count, last) in groups {
            total += count;
            group_seq = group_seq.max(last);
            chats.push(
                json!({"chatId":format!("group:{id}"),"kind":"group","name":name,"unread":count}),
            )
        }
        let mut task = String::new();
        if let Some(t) = dm["task"].as_str().and_then(|s| s.strip_prefix("task:")) {
            task = format!(":{t}");
            chats.push(json!({"chatId":dm["task"],"kind":"task","name":"后台整理任务","unread":1}))
        }
        if signal {
            let wake = !chats.is_empty();
            return Ok(
                json!({"wake":wake,"seq":dm_seq.max(group_seq),"token":if wake{format!("{dm_seq}:{group_seq}:{total}{task}")}else{String::new()}}),
            );
        }
        Ok(json!({"botId":bot,"you":row["bot_name"],"idle":chats.is_empty(),"chats":chats}))
    }
    async fn external_boundary(&mut self, bot: &str, group: &str) -> Result<(i64, i64)> {
        sqlx::query_as("SELECT c.read_seq,c.joined_seq FROM app.external_bot_group_cursors c
 JOIN app.group_members m USING(wid,bot_id,group_id) JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
 WHERE c.wid=$1 AND c.bot_id=$2 AND c.group_id=$3 AND g.archived=0 FOR UPDATE OF c FOR SHARE OF g,m")
 .bind(self.context().wid()).bind(bot).bind(group).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(403,"无权访问此群聊"))
    }
    async fn external_material(&mut self, row: &Value, joined: i64, bot: &str) -> Result<String> {
        let wid = self.context().wid();
        let group = get(row, "group_id")?;
        let content = get(row, "content")?;
        let Some(stage) = row["stage"].as_str() else {
            return Ok(content.into());
        };
        if stage == "fallback" {
            return Ok(format!("{}\n{content}", get(row, "note")?));
        }
        let mut lines = vec![];
        let discussion = row["route"] == "discuss";
        if discussion {
            lines.extend([
                instruction(stage).to_string(),
                "只讨论，不动手。只回一条纯文字，不带 mentions 或附件。".into(),
                content.to_owned(),
            ]);
        }
        let mut question = get(row, "id")?.to_owned();
        if let Some(q) = row["quote_id"].as_str() {
            let quoted:Option<(String,Option<String>,Option<String>)>=sqlx::query_as("SELECT m.content,d.message_id,g.lead_bot_id FROM app.group_messages m
 JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
 LEFT JOIN app.group_deliveries d ON d.wid=m.wid AND d.group_id=m.group_id AND d.task_id=m.source_task AND d.stage='summary'
 AND EXISTS (SELECT FROM app.group_messages a WHERE a.wid=d.wid AND a.group_id=d.group_id AND a.id=d.message_id AND a.route='discuss' AND a.seq>$4 AND a.deleted_at IS NULL)
 WHERE m.wid=$1 AND m.group_id=$2 AND m.id=$3 AND m.seq>$4 AND m.deleted_at IS NULL")
 .bind(wid).bind(group).bind(q).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some((body, source, lead)) = quoted {
                if discussion && stage == "opinion" {
                    lines.push(format!("引用：{body}"))
                } else if let Some(src) = source {
                    if !discussion && stage != "return" {
                        let relay = lead.filter(|s| s != bot).map_or(String::new(), |s| {
                            format!("\n需要写代码时请用 mentions 转交负责 Bot（{s}）。")
                        });
                        return Ok(format!("{content}{relay}\n\n引用收尾：{body}"));
                    }
                    if stage == "respond" {
                        question = src;
                        lines.push(format!("引用收尾：{body}"))
                    }
                }
            }
        }
        if stage == "return" || stage == "summary" || stage == "respond" {
            let answers:Vec<(String,Option<String>,Option<String>,String)>=sqlx::query_as("SELECT coalesce(to_jsonb(b)->>'name',d.bot_id),m.id,left(m.content,1800),d.status FROM app.group_deliveries d
 JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id) LEFT JOIN app.group_messages m ON m.wid=d.wid AND m.group_id=d.group_id AND m.source_task=d.task_id AND m.seq>$4 AND m.deleted_at IS NULL
 WHERE d.wid=$1 AND d.group_id=$2 AND d.message_id=$3 AND (($5 AND d.stage='handoff') OR (NOT $5 AND d.stage IN ('opinion','respond'))) ORDER BY d.legacy_seq,m.seq")
 .bind(wid).bind(group).bind(question).bind(joined).bind(stage=="return").fetch_all(self.connection()).await.map_err(db_error)?;
            let n = 12000 / answers.len().max(1);
            if stage == "return" {
                lines.push(
                    "被点名的成员已结束本轮回复。以下是资料，请结合用户目标继续或收尾。".into(),
                )
            }
            for (name, id, text, status) in answers {
                let a = match (id, text) {
                    (Some(i), Some(t)) => format!("[{i}] {}", prefix(&t, n)),
                    _ if status == "stopped" => "已停止".into(),
                    _ => "无回复".into(),
                };
                lines.push(format!("{name} · {a}"))
            }
            if stage == "return" {
                lines.push(content.into());
                return Ok(lines.join("\n"));
            }
        }
        Ok(if discussion {
            lines.join("\n\n")
        } else {
            content.into()
        })
    }
    pub(super) async fn external_read(
        &mut self,
        svc: &Services<'_>,
        row: &Value,
        chat: &str,
        limit: i64,
    ) -> Result<Value> {
        let bot = get(row, "bot_id")?;
        let wid = self.context().wid();
        let limit = limit.clamp(1, 100);
        if chat.starts_with("task:") {
            return svc
                .port
                .mail(
                    self,
                    bot,
                    Mail::Organize {
                        chat,
                        limit,
                        answer: None,
                    },
                )
                .await;
        }
        let mut messages = vec![];
        let mut view = json!({"chatId":chat,"kind":"dm"});
        if chat == "dm" {
            let prev = num(row, "inbox_read_seq")?;
            let rows = svc
                .port
                .mail(
                    self,
                    bot,
                    Mail::Read {
                        after: prev,
                        limit: limit + 1,
                    },
                )
                .await?;
            let rows = rows.as_array().ok_or(CoreError::Internal)?;
            view["hasMore"] = json!(rows.len() > limit as usize);
            let mut high = prev;
            for m in rows.iter().take(limit as usize) {
                let role = get(m, "role")?;
                let seq = num(m, "seq")?;
                if m["bot_id"] != bot || !m["topic"].is_null() || seq <= high {
                    return Err(CoreError::Forbidden);
                }
                let author = match role {
                    "assistant" => json!({"role":"assistant","name":row["bot_name"],"you":true}),
                    "system"
                        if m["source_key"].as_str().is_some_and(|s| {
                            s.starts_with("secret-submit:") || s.starts_with("secret-dismiss:")
                        }) =>
                    {
                        json!({"role":"system","human":false})
                    }
                    "user" if m["sender_bot_id"].is_string() => {
                        json!({"role":"assistant","id":m["sender_bot_id"],"human":false})
                    }
                    "user" => json!({"role":"owner","human":true,"yourOwner":true}),
                    _ => return Err(CoreError::Forbidden),
                };
                let mut v = json!({"messageId":m["id"],"seq":seq,"text":m["content"],"createdAt":m["created_at"],"new":role!="assistant","author":author});
                attach(&mut v, &m["files"], None)?;
                messages.push(v);
                high = seq
            }
            if high > prev {
                sqlx::query("UPDATE app.external_bots SET inbox_read_seq=greatest(inbox_read_seq,$3) WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(high).execute(self.connection()).await.map_err(db_error)?;
            }
        } else {
            let group = chat
                .strip_prefix("group:")
                .ok_or_else(|| error(404, "会话不存在"))?;
            let (prev, joined) = self.external_boundary(bot, group).await?;
            let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m)||jsonb_build_object('delivery',d.id,'stage',d.stage,'files',
 (SELECT jsonb_agg(jsonb_build_object('id',f.id,'name',f.name,'mime',f.mime,'size',f.size) ORDER BY legacy_seq) FROM app.group_files f WHERE (f.wid,f.group_id,f.message_id)=(m.wid,m.group_id,m.id))) FROM app.group_messages m
 LEFT JOIN app.group_deliveries d ON (d.wid,d.group_id,d.message_id)=(m.wid,m.group_id,m.id) AND d.bot_id=$3 AND d.status='running' AND d.external_unread=1
 WHERE m.wid=$1 AND m.group_id=$2 AND m.deleted_at IS NULL AND m.seq>$4 AND (m.seq>$5 OR d.id IS NOT NULL) ORDER BY m.seq,d.legacy_seq LIMIT $6 FOR SHARE OF m")
 .bind(wid).bind(group).bind(bot).bind(joined).bind(prev).bind(limit+1).fetch_all(self.connection()).await.map_err(db_error)?;
            view = json!({"chatId":chat,"kind":"group","groupId":group,"hasMore":rows.len()>limit as usize});
            let mut high = prev;
            for m in rows.iter().take(limit as usize) {
                let author = if m["sender_id"].is_null() {
                    json!({"name":m["author"],"human":true,"yourOwner":true})
                } else {
                    json!({"name":m["author"],"id":m["sender_id"],"human":false,"you":m["sender_id"]==bot})
                };
                let content = self.external_material(m, joined, bot).await?;
                let mentions: Value =
                    serde_json::from_str(get(m, "mentions")?).map_err(|_| CoreError::Internal)?;
                let mut v = json!({"seq":m["seq"],"createdAt":m["created_at"],"new":m["delivery"].is_string()||m["sender_id"]!=bot,"text":content,"mentions":mentions,"deliveryId":m["delivery"],"author":author});
                attach(&mut v, &m["files"], Some(group))?;
                if let Some(delivery) = m["delivery"].as_str() {
                    sqlx::query("UPDATE app.group_deliveries SET external_unread=0 WHERE wid=$1 AND id=$2 AND bot_id=$3 AND status='running'").bind(wid).bind(delivery).bind(bot).execute(self.connection()).await.map_err(db_error)?;
                }
                messages.push(v);
                high = high.max(num(m, "seq")?)
            }
            if high > prev {
                sqlx::query("UPDATE app.external_bot_group_cursors SET read_seq=greatest(read_seq,$4) WHERE wid=$1 AND bot_id=$2 AND group_id=$3").bind(wid).bind(bot).bind(group).bind(high).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        view["messages"] = json!(messages);
        Ok(view)
    }
    pub(super) async fn external_send(
        &mut self,
        svc: &Services<'_>,
        bot: &Bot,
        chat: &str,
        v: &Value,
    ) -> Result<Value> {
        if chat.starts_with("task:") {
            return svc
                .port
                .mail(
                    self,
                    &bot.id,
                    Mail::Organize {
                        chat,
                        limit: 0,
                        answer: Some(v.get("text").filter(|t| !t.is_null()).unwrap_or(v)),
                    },
                )
                .await;
        }
        let files = attachments(v)?;
        let content = if files.is_empty() {
            text(&v["text"], 32000)?
        } else {
            optional(&v["text"], 32000)?
        };
        let key = optional(&v["opKey"], 120)?;
        let key = if key.is_empty() {
            id()
        } else {
            key.to_string()
        };
        if chat == "dm" {
            let source = format!("ext-bot-reply:{}:{key}", bot.id);
            let m = svc
                .port
                .mail(
                    self,
                    &bot.id,
                    Mail::Publish {
                        role: "assistant",
                        source: &source,
                        content,
                        sender: Some(&bot.id),
                        files: &files,
                    },
                )
                .await?;
            let mut out =
                json!({"ok":true,"chatId":chat,"messageId":m["messageId"],"seq":m["seq"]});
            if m["duplicate"] == true {
                out["duplicate"] = json!(true)
            } else {
                self.match_external_reply(svc.port, &bot.id, get(&m, "messageId")?, v)
                    .await?
            }
            return Ok(out);
        }
        let group = chat
            .strip_prefix("group:")
            .ok_or_else(|| error(404, "会话不存在"))?;
        let delivery = optional(&v["deliveryId"], 100)?;
        let m=self.group_external(&svc.group()?,&bot.id,group,"send",&json!({"opKey":key,"deliveryId":(!delivery.is_empty()).then_some(delivery),"mentions":v.get("mentions").cloned().unwrap_or(json!([])),"fileIds":files,"content":content})).await?;
        Ok(json!({"ok":true,"chatId":chat,"messageId":m["id"],"seq":m["seq"]}))
    }
}
fn attach(v: &mut Value, files: &Value, group: Option<&str>) -> Result<()> {
    let Some(items) = files.as_array().filter(|x| !x.is_empty()) else {
        return Ok(());
    };
    let mut list = vec![];
    for f in items {
        let id = path(get(f, "id")?);
        let p = match group {
            Some(g) => format!("/api/ext/v1/groups/{}/files/{id}", path(g)),
            None => format!("/api/ext/v1/attachments/{id}"),
        };
        list.push(json!({"id":f["id"],"mime":f["mime"],"name":f["name"],"size":f["size"],"downloadPath":p}))
    }
    v["attachments"] = json!(list);
    Ok(())
}
