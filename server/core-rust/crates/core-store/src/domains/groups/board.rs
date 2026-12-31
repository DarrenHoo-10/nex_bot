use super::*;
use core_domain::domains::board::{BoardActor, BoardScope};

pub(super) struct BoardTicket {
    pub root: String,
    pub message: String,
    pub discussion: bool,
    pub notice: bool,
}

pub(super) fn is_work(input: &Value) -> Result<bool> {
    match input.get("scope") {
        None | Some(Value::Null) if input["workId"].is_null() => Ok(false),
        Some(v) if v == "group" && input["workId"].is_null() => Ok(false),
        Some(v) if v == "work" => Ok(true),
        _ => Err(invalid("看板范围无效")),
    }
}

pub(super) fn scope(group: &str, input: &Value, current: Option<&str>) -> Result<BoardScope> {
    if !is_work(input)? {
        return Ok(BoardScope::Group(group.to_owned()));
    }
    let work = if input["workId"].is_null() {
        current.ok_or_else(|| invalid("请选择关联工作"))?
    } else {
        text(&input["workId"], 100)?
    };
    if current.is_some_and(|id| id != work) {
        return Err(CoreError::Forbidden);
    }
    Ok(BoardScope::Work {
        group_id: group.to_owned(),
        work_id: work.to_owned(),
    })
}

impl<M: Send> PgTx<M> {
    async fn owner_board_scope(&mut self, group: &str, input: &Value) -> Result<BoardScope> {
        let scope = scope(group, input, None)?;
        if let BoardScope::Work { work_id, .. } = &scope
            && !self.has_group_work(group, work_id).await?
        {
            return Err(error(404, "本群工作不存在"));
        }
        Ok(scope)
    }

    pub(super) async fn owner_board_list(&mut self, group: &str, input: &Value) -> Result<Value> {
        let scope = self.owner_board_scope(group, input).await?;
        let mut view = self.board_list(&scope, input).await?;
        if matches!(scope, BoardScope::Group(_))
            && (input["afterSeq"].is_null() || view["reset"] == true)
        {
            let works = self.work_recent_pool(group, routing::now_ms()).await?;
            view["works"] = Value::Array(works.iter().map(routing::view).collect());
        }
        Ok(view)
    }
}

impl PgWrite {
    // The authenticated task (native) or a live ticket (imported) is the
    // only source of provenance. Never guess between concurrent deliveries.
    pub(super) async fn board_delivery(
        &mut self,
        room: &Room,
        member: &Member,
        task: Option<&str>,
        input: &Value,
    ) -> Result<BoardTicket> {
        if room.archived() || member.bot.external != task.is_none() {
            return Err(CoreError::Forbidden);
        }
        let delivery = input
            .get("deliveryId")
            .filter(|id| !id.is_null())
            .map(|id| text(id, 100))
            .transpose()?;
        let mut rows: Vec<(String,String,bool,bool)> = sqlx::query_as(
            "SELECT d.root_id AS root,m.id AS message,m.route='discuss' AS discussion,d.stage='board' AS notice
             FROM app.group_deliveries d
             JOIN app.group_roots r ON (r.wid,r.id)=(d.wid,d.root_id)
             JOIN app.group_messages m ON (m.wid,m.group_id,m.root_id,m.id)=(d.wid,d.group_id,d.root_id,d.message_id)
             WHERE d.wid=$1 AND d.group_id=$2 AND d.bot_id=$3 AND d.status='running'
               AND r.stopped=0 AND m.deleted_at IS NULL AND m.seq>$4
               AND (d.task_id=$5 OR ($5::text IS NULL AND d.task_id LIKE 'ext:%'
                 AND substring(d.task_id from '^ext:([0-9]{1,16}):')::bigint >=
                     floor(extract(epoch FROM clock_timestamp())*1000)::bigint-86400000))
               AND ($6::text IS NULL OR d.id=$6)
             LIMIT 2 FOR UPDATE OF d",
        )
        .bind(self.context().wid())
        .bind(&room.group)
        .bind(&member.id)
        .bind(member.joined)
        .bind(task)
        .bind(delivery)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if rows.len() > 1 {
            return Err(error(409, "请指定当前投递的 deliveryId"));
        }
        let (root, message, discussion, notice) = rows.pop().ok_or(CoreError::Forbidden)?;
        Ok(BoardTicket {
            root,
            message,
            discussion,
            notice,
        })
    }

    pub(super) async fn group_board(
        &mut self,
        svc: &Services<'_>,
        room: &Room,
        a: &Actor<'_>,
        input: &Value,
        write: bool,
    ) -> Result<Value> {
        let (scope, actor, source, joined) = if let Some(bot) = a.bot {
            let member = room.member(bot).ok_or(CoreError::Forbidden)?;
            // The group snapshot follows group file membership. Work
            // access and all bot writes additionally require a live turn.
            if !write && !is_work(input)? && input["deliveryId"].is_null() {
                return self
                    .board_list(&BoardScope::Group(room.group.clone()), input)
                    .await;
            }
            let ticket = self.board_delivery(room, member, a.task, input).await?;
            if write && ticket.discussion {
                return Err(invalid(DISCUSSION));
            }
            let scope = if is_work(input)? {
                let work = self
                    .work_for_root(&room.group, &ticket.root)
                    .await?
                    .ok_or_else(|| invalid("本轮尚未关联工作，请由负责助手选择或创建工作"))?;
                scope(&room.group, input, Some(&work))?
            } else {
                BoardScope::Group(room.group.clone())
            };
            if !write {
                return self.board_list(&scope, input).await;
            }
            let actor = if room.lead.as_deref() == Some(bot) {
                BoardActor::Lead(bot.to_owned())
            } else {
                BoardActor::Member(bot.to_owned())
            };
            (scope, actor, Some(ticket), member.joined)
        } else {
            if !write {
                return self.owner_board_list(&room.group, input).await;
            }
            (
                self.owner_board_scope(&room.group, input).await?,
                BoardActor::Owner,
                None,
                0,
            )
        };

        let operation = match a.operation {
            Some(id) => id,
            None => text(&input["clientId"], 200)?,
        };
        // Only forward public operation fields. In particular the caller
        // cannot provide an actor or override sourceMessageId.
        let mut data = json!({});
        for key in [
            "action",
            "kind",
            "entryId",
            "summary",
            "expectedVersion",
            "supersedesId",
            "leaseMinutes",
            "status",
            "refs",
        ] {
            if let Some(value) = input.get(key) {
                data[key] = value.clone();
            }
        }
        if let Some(ticket) = &source {
            data["sourceMessageId"] = json!(ticket.message);
        }
        let target = if input["notifyBotId"].is_null() {
            None
        } else {
            let ticket = source.as_ref().ok_or(CoreError::Forbidden)?;
            let to = text(&input["notifyBotId"], 100)?;
            if ticket.notice
                || !matches!(scope, BoardScope::Work { .. })
                || !matches!(
                    input["action"].as_str(),
                    Some("post" | "update" | "resolve")
                )
                || a.bot == Some(to)
            {
                return Err(invalid(
                    "只能在工作板变更时提醒其他成员，收到提醒后不能转发提醒",
                ));
            }
            let recipient = room.member(to).ok_or(CoreError::Forbidden)?;
            // Include the recipient in the replay digest, never in board content.
            data["notifyBotId"] = json!(to);
            Some((ticket, recipient))
        };
        if let Some(summary) = data["summary"].as_str().filter(|s| !s.trim().is_empty()) {
            data["summary"] = json!(if a.bot.is_some() {
                self.public_reply(svc, room, None, summary).await?
            } else {
                self.vault_redact(svc.key, summary).await?
            });
        }
        if let Some(refs) = data.get("refs") {
            self.check_board_refs(room, joined, refs).await?;
        }
        let (mut result, fresh) = self
            .board_write_once(&scope, &actor, operation, &data)
            .await?;
        if fresh
            && let Some((ticket, recipient)) = target
            && let Some(entry) = result["entry"]["id"].as_str()
        {
            let state = self
                .queue_board_notice(&room.group, ticket, recipient, entry)
                .await?;
            if state != "queued" {
                result["notification"] = json!(state);
            }
        }
        Ok(result)
    }

    async fn check_board_refs(&mut self, room: &Room, joined: i64, refs: &Value) -> Result<()> {
        let refs = refs.as_array().ok_or(CoreError::Invalid)?;
        // Bound the SQL input before passing the operation to the board.
        if refs.len() > 5 {
            return Err(CoreError::TooLarge);
        }
        let mut messages = Vec::new();
        for item in refs {
            match item["kind"].as_str() {
                Some("message") => {
                    let id = text(&item["id"], 100)?;
                    if id.contains('\0') {
                        return Err(CoreError::Invalid);
                    }
                    messages.push(id);
                }
                // Board::write validates same-board entry IDs and HTTP(S) URLs.
                Some("entry" | "url") => {}
                _ => return Err(invalid("看板引用无效")),
            }
        }
        if !messages.is_empty() {
            let valid: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS(SELECT FROM unnest($4::text[]) ref(id)
                 WHERE NOT EXISTS(SELECT FROM app.group_messages m WHERE m.wid=$1
                   AND m.group_id=$2 AND m.seq>$3 AND m.id=ref.id AND m.deleted_at IS NULL))",
            )
            .bind(self.context().wid())
            .bind(&room.group)
            .bind(joined)
            .bind(&messages)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if !valid {
                return Err(error(403, "只能引用本群可见消息"));
            }
        }
        Ok(())
    }
}
