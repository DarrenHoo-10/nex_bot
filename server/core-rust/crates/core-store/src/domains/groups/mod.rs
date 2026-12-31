use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::Principal,
    domains::{
        groups::*,
        jobs::{get, legacy_hash, num},
        routines::{failure, integer, trusted},
        todos::{invalid, optional, text},
        vault::VaultKey,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod board;
mod delivery;
mod dispatch;
mod material;
mod membership;
mod messages;
mod notices;
mod registry;
mod routing;
mod scope;
use work::{WorkDecision, WorkInput};
type WorkPlan<'a> = Option<(&'a WorkInput, &'a WorkDecision)>;
pub use scope::ToolPermission;
#[cfg(all(test, feature = "test-support"))]
mod tests;
mod views;
pub use views::{PreparedUpload, SealedFile};
pub struct Services<'a> {
    pub port: &'a Port,
    pub key: &'a VaultKey,
}
const GROUP_MISSING: &str = "群聊不存在";
type Port = dyn Runtime<PgWrite>;
fn decode(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|_| CoreError::Internal)
}
impl PgWrite {
    async fn group_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
impl<M: Send> PgTx<M> {
    async fn group_defaults(&mut self) -> Result<Value> {
        let (raw, version): (String, i64) =
            sqlx::query_as("SELECT rules,version FROM app.group_defaults WHERE wid=$1 AND id=1")
                .bind(self.context().wid())
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .unwrap_or_else(|| ("{}".into(), 1));
        Ok(json!({"rules":rules(Some(&decode(&raw)?),&defaults())?,"version":version}))
    }
    async fn load_room(&mut self, port: &dyn Reader<Self>, id: &str, lock: bool) -> Result<Room> {
        let wid = self.context().wid();
        if lock {
            // Bot retirement takes the bot row before its groups. Wait in the
            // same order so the trigger can transfer the lead before we read it.
            sqlx::query(
                "SELECT FROM app.group_members m JOIN app.bots b ON (b.wid,b.id)=(m.wid,m.bot_id)
                 WHERE m.wid=$1 AND m.group_id=$2 AND b.status='active' AND b.owner_user_id='local-owner'
                 ORDER BY b.id FOR SHARE OF b",
            )
            .bind(wid)
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        let raw: Value = sqlx::query_scalar(if lock {
            "SELECT to_jsonb(g)-'wid' FROM app.native_groups g WHERE wid=$1 AND id=$2 FOR UPDATE"
        } else {
            "SELECT to_jsonb(g)-'wid' FROM app.native_groups g WHERE wid=$1 AND id=$2"
        })
        .bind(wid)
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| error(404, GROUP_MISSING))?;
        // Re-read the roster under the group lock. A newly joined bot may
        // already be retiring, so never wait for it while holding the group.
        let rows:Vec<(String,bool,i64)>=sqlx::query_as(&format!("SELECT m.bot_id,m.manager=1,m.external_join FROM app.group_members m JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
            WHERE m.wid=$1 AND m.group_id=$2 AND b.status='active' AND b.owner_user_id='local-owner' ORDER BY m.position,m.bot_id {}",if lock{"FOR SHARE OF b NOWAIT"}else{""}))
            .bind(wid).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut members = vec![];
        for (member, manager, last) in rows {
            let bot = port.bot(self, &member).await?;
            let joined = if bot.external {
                port.joined(self, id, &member).await?.max(last).max(0)
            } else {
                0
            };
            members.push(Member {
                id: member,
                bot,
                manager,
                joined,
            });
        }
        let rules = rules(
            Some(&decode(get(&raw, "rules")?)?),
            &self.group_defaults().await?["rules"],
        )?;
        let mut room = Room {
            group: id.into(),
            lead: raw["lead_bot_id"].as_str().map(str::to_owned),
            raw,
            rules,
            members,
        };
        room.lead = room.select_lead(None)?;
        Ok(room)
    }
    async fn search_groups(&mut self, input: &Value) -> Result<Value> {
        let wid = self.context().wid();
        let values:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('groupId',m.group_id,'name',g.name,'id',m.id,'seq',m.seq,'content',m.content)
                    FROM app.group_messages m JOIN app.native_groups g ON g.wid=m.wid AND g.id=m.group_id WHERE m.wid=$1 AND m.deleted_at IS NULL
                    AND strpos(lower(m.content COLLATE \"C\"),lower($2 COLLATE \"C\"))>0 ORDER BY m.seq DESC LIMIT 40")
                    .bind(wid).bind(text(&input["query"],200)?).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(Value::Array(values))
    }
}
impl PgRead {
    async fn group_file_room(
        &mut self,
        port: &dyn Reader<Self>,
        group: &str,
    ) -> Result<(Room, i64)> {
        let bot = match self.context().principal() {
            Principal::ExternalBot(bot) => Some(bot.clone()),
            Principal::User(id) if id == "local-owner" => {
                self.context().session().ok_or(CoreError::Unauthorized)?;
                None
            }
            _ => return Err(error(403, "群聊不属于此账号")),
        };
        let group = text(&json!(group), 100)?.to_owned();
        let room = match self.load_room(port, &group, false).await {
            Err(e) if bot.is_some() && e == error(404, GROUP_MISSING) => {
                return Err(CoreError::Forbidden);
            }
            result => result?,
        };
        let joined = match bot {
            Some(bot) => {
                room.member(&bot)
                    .filter(|m| m.bot.external)
                    .ok_or(CoreError::Forbidden)?
                    .joined
            }
            None => 0,
        };
        Ok((room, joined))
    }
    pub(in crate::domains) async fn check_group_upload(
        &mut self,
        port: &dyn Reader<Self>,
        group: &str,
    ) -> Result<()> {
        let (room, _) = self.group_file_room(port, group).await?;
        if room.archived() {
            return Err(error(409, "群已归档"));
        }
        Ok(())
    }
    pub async fn group_file_snapshot(
        &mut self,
        port: &dyn Reader<Self>,
        group: &str,
        file: &str,
    ) -> Result<SealedFile> {
        let (room, joined) = self.group_file_room(port, group).await?;
        let file = text(&json!(file), 100)?.to_string();
        self.sealed_group_file(&room, &file, joined).await
    }
    pub async fn read_group(
        &mut self,
        port: &dyn Reader<Self>,
        svc: &Services<'_>,
        op: &str,
        input: &Value,
    ) -> Result<Value> {
        self.group_query(port, Some(svc), op, input).await
    }
    /// HTTP files are opened separately from a sealed snapshot.
    pub async fn group_query(
        &mut self,
        port: &dyn Reader<Self>,
        svc: Option<&Services<'_>>,
        op: &str,
        input: &Value,
    ) -> Result<Value> {
        let session = match self.context().principal() {
            Principal::User(id) if id == "local-owner" => self
                .context()
                .session()
                .map(|s| s.id.clone())
                .ok_or(CoreError::Unauthorized)?,
            _ => return Err(error(403, "群聊不属于此账号")),
        };
        let a = Actor {
            session: &session,
            bot: None,
            task: None,
            operation: None,
        };
        match op {
            "defaults" => self.group_defaults().await,
            "list" => self.group_list(port, &a, false).await,
            "search" => self.search_groups(input).await,
            "board/list" => {
                // Owner only (verified above). Avoid rebuilding the roster
                // and waiting for each bot directory on every incremental read.
                let id = text(&input["groupId"], 100)?;
                if !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT FROM app.native_groups WHERE wid=$1 AND id=$2)",
                )
                .bind(self.context().wid())
                .bind(id)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?
                {
                    return Err(error(404, GROUP_MISSING));
                }
                self.owner_board_list(id, input).await
            }
            "get" | "history" | "file" => {
                let room = self
                    .load_room(port, text(&input["groupId"], 100)?, false)
                    .await?;
                let joined = room.access(&a, false)?;
                match op {
                    "get" => self.group_view(&room, joined).await,
                    "file" => {
                        self.group_file(
                            svc.ok_or(CoreError::MissingService)?,
                            &room,
                            &a,
                            input,
                            joined,
                        )
                        .await
                    }
                    _ => self.group_history(&room, input, joined, true).await,
                }
            }
            _ => Err(CoreError::Forbidden),
        }
    }
}
impl PgWrite {
    async fn room(&mut self, port: &Port, id: &str) -> Result<Room> {
        self.load_room(port, id, true).await
    }
    pub async fn group_command(
        &mut self,
        svc: &Services<'_>,
        op: &str,
        input: &Value,
    ) -> Result<Value> {
        self.group_command_planned(svc, op, input, None).await
    }

    /// The optional routing judgment comes from the service, never the
    /// request body. It is deliberately outside the request receipt digest.
    pub async fn group_command_planned(
        &mut self,
        svc: &Services<'_>,
        op: &str,
        input: &Value,
        plan: WorkPlan<'_>,
    ) -> Result<Value> {
        let session = match self.context().principal() {
            Principal::User(id) if id == "local-owner" => self
                .context()
                .session()
                .map(|s| s.id.clone())
                .ok_or(CoreError::Unauthorized)?,
            _ => return Err(error(403, "群聊不属于此账号")),
        };
        self.handle_group_planned(
            svc,
            op,
            input,
            &Actor {
                session: &session,
                bot: None,
                task: None,
                operation: None,
            },
            plan,
        )
        .await
    }
    pub async fn group_tool(
        &mut self,
        svc: &Services<'_>,
        call: &Value,
        input: &Value,
        session: &str,
    ) -> Result<Value> {
        trusted(self.context())?;
        let task = get(call, "task_id")?;
        let bot = get(call, "bot_id")?;
        let name = get(call, "tool_name")?;
        if !self.tool_caller(task).await?.source.allows(name) {
            return Err(CoreError::Forbidden);
        }
        let op = match name.strip_prefix("group.") {
            Some("work.search") => "work/search",
            Some("work.create") => "work/create",
            Some("work.attach") => "work/attach",
            Some("work.update") => "work/update",
            Some("board.read") => "board/list",
            Some("board.write") => "board/write",
            Some(
                op
                @ ("create" | "list" | "get" | "history" | "update" | "delete" | "send" | "file"),
            ) => op,
            _ => return Err(CoreError::Forbidden),
        };
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND id=$2 AND bot_id=$3 AND ended_at IS NULL)")
            .bind(self.context().wid()).bind(task).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if !active {
            return Err(invalid("群操作所属任务已结束"));
        }
        if let ToolPermission::ConsentRequired(msg) =
            self.check_group_tool(svc.port, task, name, input).await?
        {
            return Err(invalid(msg));
        }
        self.handle_group(
            svc,
            op,
            input,
            &Actor {
                session,
                bot: Some(bot),
                task: Some(task),
                operation: Some(get(call, "id")?),
            },
        )
        .await
    }
    async fn handle_group(
        &mut self,
        svc: &Services<'_>,
        op: &str,
        input: &Value,
        a: &Actor<'_>,
    ) -> Result<Value> {
        self.handle_group_planned(svc, op, input, a, None).await
    }
    async fn handle_group_planned(
        &mut self,
        svc: &Services<'_>,
        op: &str,
        input: &Value,
        a: &Actor<'_>,
        plan: WorkPlan<'_>,
    ) -> Result<Value> {
        let now = self.group_now().await?;
        let wid = self.context().wid();
        let port = svc.port;
        if let Some(bot) = a.bot {
            let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' AND owner_user_id='local-owner')")
                .bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
            if !active {
                return Err(error(403, "助手不可用"));
            }
        }
        match op {
            "defaults" if a.bot.is_none() => return self.group_defaults().await,
            "list" => return self.group_list(port, a, true).await,
            "search" if a.bot.is_none() => return self.search_groups(input).await,
            _ => {}
        }
        let group = if matches!(op, "create" | "update-defaults") {
            ""
        } else {
            text(&input["groupId"], 100)?
        };
        let room = if group.is_empty() || op == "delete" {
            None
        } else {
            Some(self.room(port, group).await?)
        };
        if let Some(r) = &room {
            let joined = r.access(a, false)?;
            match op {
                "get" => return self.group_view(r, joined).await,
                "history" => return self.group_history(r, input, joined, a.bot.is_none()).await,
                // Board operations use the board's bounded replay cache, never group_receipts.
                "board/list" => return self.group_board(svc, r, a, input, false).await,
                "read" if a.bot.is_none() => {
                    if let Some(seq) = integer(&input["seq"]) {
                        sqlx::query("UPDATE app.native_groups SET read_seq=$3 WHERE wid=$1 AND id=$2 AND read_seq<$3 AND EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND seq=$3)")
                            .bind(wid).bind(group).bind(seq).execute(self.connection()).await.map_err(db_error)?;
                    }
                    return Ok(json!({"ok":true}));
                }
                "file" | "external-file" => return self.group_file(svc, r, a, input, joined).await,
                "update" => {}
                _ if r.archived() => return Err(error(409, "群已归档")),
                "work/search" | "work/create" | "work/attach" | "work/update" => {
                    return self.agent_work(svc, r, a, op, input, now).await;
                }
                "board/write" => return self.group_board(svc, r, a, input, true).await,
                "upload" if a.bot.is_none() || a.task.is_none() => {
                    return self.upload_group(svc, group, a.session, input, now).await;
                }
                "dispatch-consent" if a.bot.is_some() => {
                    return Err(error(403, "仅主人能决定群派活权限"));
                }
                "dispatch-consent" if !input["allow"].is_boolean() => {
                    return Err(invalid("派活权限值无效"));
                }
                _ => {}
            }
        }
        let receipt = if op == "dispatch-consent"
            && input["clientId"].as_str().is_none_or(str::is_empty)
        {
            None
        } else {
            let key = if let Some(key) = a.operation {
                text(&json!(key), 200)?.to_string()
            } else {
                text(&input["clientId"], 200)?.to_string()
            };
            let digest = legacy_hash(&json!([op, input]));
            let old:Option<(String,String)>=sqlx::query_as("SELECT digest,result FROM app.group_receipts WHERE wid=$1 AND actor=$2 AND operation_id=$3")
                .bind(wid).bind(a.who()).bind(&key).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some((hash, body)) = old {
                if hash != digest {
                    return Err(error(409, "操作编号已用于其他请求"));
                }
                return decode(&body);
            }
            Some((key, digest))
        };
        let result = match op {
            "create" | "update" | "delete" | "update-defaults" | "dispatch-consent" => {
                self.manage_group(port, op, input, a, room, now).await?
            }
            _ => {
                let r = room.ok_or(CoreError::Internal)?;
                match op {
                    "send" | "external-send" => {
                        self.group_send(svc, &r, input, a, now, plan).await?
                    }
                    "work" if a.bot.is_none() => self.owner_work(&r, input, now).await?,
                    _ if a.bot.is_none() => self.control_group(port, &r, op, input).await?,
                    _ => return Err(invalid("不支持的群操作")),
                }
            }
        };
        if let Some((key, digest)) = receipt {
            sqlx::query("INSERT INTO app.group_receipts VALUES($1,$2,$3,$4,$5)")
                .bind(wid)
                .bind(a.who())
                .bind(key)
                .bind(digest)
                .bind(result.to_string())
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        self.notify_on_commit(DRAIN);
        Ok(result)
    }
}
