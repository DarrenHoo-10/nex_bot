use super::*;
impl PgWrite {
    /// Shared D13 rendering for active external deliveries and their webhook previews.
    pub(in crate::domains) async fn group_inbox_material(
        &mut self,
        svc: &Services<'_>,
        msg: &Value,
        bot: &str,
        joined: i64,
        stage: &str,
    ) -> Result<String> {
        let room = self.room(svc.port, get(msg, "group_id")?).await?;
        let member = room
            .member(bot)
            .filter(|m| m.bot.external && !room.archived() && m.joined == joined)
            .ok_or(CoreError::Forbidden)?;
        let body = self
            .group_material(&room, msg, member, stage, 0, None)
            .await?;
        self.vault_redact(svc.key, &body).await
    }
    async fn group_opinions(
        &mut self,
        room: &Room,
        question: &str,
        after: i64,
        before: Option<i64>,
        handoff: bool,
    ) -> Result<Vec<String>> {
        type Opinion = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            String,
        );
        let rows:Vec<Opinion>=sqlx::query_as("SELECT d.bot_id,m.id,m.author,m.content,d.status,d.detail
            FROM app.group_deliveries d LEFT JOIN app.group_messages m ON d.wid=m.wid AND m.group_id=d.group_id AND m.source_task=d.task_id AND m.deleted_at IS NULL
            AND d.status='done' AND m.seq>$3 AND ($4::bigint IS NULL OR m.seq<$4)
            WHERE d.wid=$1 AND d.message_id=$2 AND (($5 AND d.stage='handoff') OR (NOT $5 AND d.stage IN ('opinion','respond'))) ORDER BY d.legacy_seq,d.id,m.seq")
            .bind(self.context().wid()).bind(question).bind(after).bind(before).bind(handoff).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut lines = Vec::new();
        let mut missing = Vec::new();
        let limit = 1800.min(12000 / rows.len().max(1));
        for (bot, id, author, content, status, detail) in rows {
            let name = room.member(&bot).map_or(&bot, |m| &m.bot.name);
            if let (Some(id), Some(author), Some(content)) = (id, author, content) {
                if handoff {
                    lines.push(format!("{name} · [{id}] {}", prefix(&content, limit)))
                } else {
                    lines.push(format!("{author} [{id}] {}", prefix(&content, limit)))
                }
            } else if handoff {
                let detail = match status.as_str() {
                    "failed" => failure(&detail),
                    "stopped" => "已停止".into(),
                    _ => "无回复".into(),
                };
                lines.push(format!("{name} · {detail}"))
            } else {
                missing.push(name.to_string())
            }
        }
        if !missing.is_empty() {
            lines.insert(0, format!("缺席：{}", missing.join("、")))
        }
        Ok(lines)
    }
    pub(super) async fn group_material(
        &mut self,
        r: &Room,
        msg: &Value,
        bot: &Member,
        stage: &str,
        through: i64,
        conversation: Option<&str>,
    ) -> Result<String> {
        let wid = self.context().wid();
        let id = get(msg, "id")?;
        let seq = num(msg, "seq")?;
        if seq <= bot.joined {
            return Err(invalid("消息早于入群时间"));
        }
        let discussion = msg["route"] == "discuss";
        let external = bot.bot.external;
        let mut lines = Vec::new();
        let content = get(msg, "content")?;
        let continuation = stage.starts_with("consent:") || stage.starts_with("review:");
        let repeated = seq <= through && (continuation || matches!(stage, "summary" | "return"));
        if discussion {
            lines.push(instruction(stage).into());
            if external {
                lines.push("只讨论，不动手。只回一条纯文字，不带 mentions 或附件。".into())
            }
        }
        if stage.starts_with("consent:allow:") {
            lines.push("主人已允许在本群派活，请接着处理这一轮需求。".into())
        }
        if stage.starts_with("consent:deny:") {
            lines.push("主人不允许派活，请改用文字方式完成。".into())
        }
        if stage == "fallback" {
            lines.push(format!(
                "{}。请根据已有资料直接收尾，不要再点名。",
                get(msg, "note")?
            ))
        }
        if stage == "return" {
            lines.push("被点名的成员已结束本轮回复。以下是资料，请结合用户目标继续或收尾。".into());
            lines.extend(self.group_opinions(r, id, bot.joined, None, true).await?);
        }
        if external {
            lines.push(content.into())
        } else if repeated {
            lines.push(format!("接续群消息 {id}"))
        } else {
            let sender = if msg["sender_id"].is_null() {
                "主人".to_string()
            } else {
                format!("Bot {}", get(msg, "author")?)
            };
            lines.push(format!("发言人 {sender}，消息 ID {id}\n{content}"));
            let files:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'name',name,'size',size) FROM app.group_files WHERE wid=$1 AND group_id=$2 AND message_id=$3 ORDER BY legacy_seq,id")
                .bind(wid).bind(&r.group).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
            if !files.is_empty() {
                lines.push(format!("本条附件 {}", Value::Array(files)))
            }
        }
        if stage == "summary" {
            lines.push(
                if discussion {
                    "本轮发言："
                } else {
                    "汇总已有意见，标明缺席成员。意见原文可按消息 ID 查阅。"
                }
                .into(),
            );
            lines.extend(self.group_opinions(r, id, bot.joined, None, false).await?)
        } else if stage == "opinion" && !discussion {
            lines.push("请独立给出一份意见。".into())
        }
        if let Some(quote) = msg["quote_id"].as_str() {
            let q:Option<(String,String,i64,Option<String>)>=sqlx::query_as("SELECT q.author,q.content,q.seq,d.message_id FROM app.group_messages q LEFT JOIN app.group_deliveries d
                ON d.wid=q.wid AND d.task_id=q.source_task AND d.group_id=q.group_id AND d.stage='summary' AND d.status='done'
                AND EXISTS(SELECT FROM app.group_messages question WHERE question.wid=d.wid AND question.id=d.message_id AND question.group_id=d.group_id AND question.route='discuss')
                WHERE q.wid=$1 AND q.id=$2 AND q.group_id=$3 AND q.deleted_at IS NULL AND q.seq>$4")
                .bind(wid).bind(quote).bind(&r.group).bind(bot.joined).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some((author, body, at, prior)) = q {
                if external && discussion && stage == "opinion" {
                    lines.push(format!("引用：{body}"));
                } else if let Some(prior) = prior {
                    if discussion && (stage=="respond" || (stage=="summary"&&sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND group_id=$2 AND message_id=$3 AND stage='respond')").bind(wid).bind(&r.group).bind(id).fetch_one(self.connection()).await.map_err(db_error)?)) {
                        let question:Option<String>=sqlx::query_scalar("SELECT content FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND id=$3 AND deleted_at IS NULL AND seq>$4")
                            .bind(wid).bind(&r.group).bind(&prior).bind(bot.joined).fetch_optional(self.connection()).await.map_err(db_error)?;
                        if let Some(question) = question {
                            lines.push(format!("原问题：{}", prefix(&question, 4000)));
                            lines.push("上一轮意见：".into());
                            lines.extend(
                                self.group_opinions(r, &prior, bot.joined, Some(at), false)
                                    .await?,
                            )
                        }
                        lines.push(format!("上一轮收尾：{body}"))
                    } else {
                        if external && !discussion && let Some(lead) = r.lead.as_ref().filter(|l| **l != bot.id) {
                            lines.push(format!(
                                "需要写代码时请用 mentions 转交负责 Bot（{lead}）。"
                            ))
                        }
                        lines.push(format!("引用收尾：{body}"))
                    }
                } else if !external && at > through {
                    lines.push(format!(
                        "引用 {}",
                        json!({"author":author,"content":prefix(&body,3000)})
                    ))
                }
            }
        }
        if !external {
            let rows:Vec<(String,String,String)>=sqlx::query_as("SELECT id,author,left(content,1200) FROM app.group_messages m WHERE m.wid=$1 AND m.group_id=$2 AND m.deleted_at IS NULL
                AND m.seq<$3 AND m.seq>$4 AND m.id IS DISTINCT FROM $5 AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.wid=m.wid AND t.id=m.source_task AND t.conversation_id=$6)
                AND NOT EXISTS(SELECT FROM app.group_deliveries a JOIN app.group_deliveries s ON a.wid=s.wid AND a.message_id=s.message_id
                 JOIN app.tasks t ON t.wid=s.wid AND t.id=s.task_id WHERE a.wid=m.wid AND a.task_id=m.source_task AND t.conversation_id=$6
                 AND ((a.stage IN ('opinion','respond') AND s.stage='summary') OR (a.stage='handoff' AND s.stage='return')))
                ORDER BY seq DESC LIMIT $7").bind(wid).bind(&r.group).bind(seq).bind(through.max(bot.joined)).bind(msg["quote_id"].as_str())
                .bind(conversation).bind(num(&r.rules,"history")?).fetch_all(self.connection()).await.map_err(db_error)?;
            for (id, name, body) in rows {
                if !lines.iter().any(|l| l.contains(&format!("[{id}]"))) {
                    lines.push(format!("更早的发言 · {name}：{body}"))
                }
            }
        }
        Ok(prefix(&lines.join("\n\n"), 32000))
    }
}
