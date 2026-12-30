use super::*;
mod cli;
mod knowledge;
mod lifecycle;
mod resources;

use crate::domains::identity::protection::ProtectionLog;
use core_domain::domains::{
    attachments,
    external_bots::{self as ext, Op, Response},
    todos,
};
use std::time::SystemTime;

pub trait LiveDevices: Send + Sync {
    fn protection(&self) -> &ProtectionLog;
    fn object_key(&self, id: &str) -> Result<Option<String>>;
    fn status(&self, id: &str, socket: Uuid) -> Result<(bool, Value)>;
}

impl groups::Reader<PgRead> for Workspace {
    fn bot<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, groups::Bot> {
        Box::pin(async move {
            let (name, connection, external) = self.profile_row(tx, id).await?;
            let book = tx.selection_book(Some(id)).await?;
            let ready = book.status(&core_domain::domains::models::Bot {
                id,
                connection: connection.as_deref(),
                external,
            })["ready"]
                == true;
            Ok(groups::Bot {
                name,
                external,
                ready,
            })
        })
    }
    fn joined<'a>(&'a self, tx: &'a mut PgRead, group: &'a str, bot: &'a str) -> Pending<'a, i64> {
        Box::pin(tx.external_joined(group, bot))
    }
}
impl GroupState for Workspace {
    fn membership<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        bot: &'a str,
        joined: Option<i64>,
    ) -> Pending<'a, ()> {
        Box::pin(tx.external_membership(group, bot, joined))
    }
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        op: &'static str,
        info: Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move { tx.team_group_dispatch(group, op, &info).await })
    }
    fn erase<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        deleted: bool,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(tx.erase_group_history(self, group, deleted))
    }
    fn cleanup<'a>(&'a self, tx: &'a mut PgWrite, runtime: &'a str) -> Pending<'a, bool> {
        Box::pin(tx.finish_group_projection(runtime))
    }
    fn public_prose(&self, content: &str) -> String {
        core_domain::domains::teams::summary::public_prose(content)
    }
    fn mime(&self, bytes: &[u8]) -> Result<String> {
        Ok(attachments::mime(bytes).into())
    }
    fn read_file(&self, name: &str, mime: &str, base64: &str) -> Result<Value> {
        let file = ext::file_from_group(&json!({"name":name,"mime":mime,"data":base64}))?;
        if let Some(image) = ext::file_read("", &file) {
            return Ok(image);
        }
        let content = std::str::from_utf8(&file.bytes).map_err(|_| CoreError::Invalid)?;
        Ok(json!({"name":name,"mime":mime,"text":ext::material(name,content)}))
    }
}

impl Workspace {
    async fn external_devices<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        filter: Option<&str>,
    ) -> Result<Vec<Value>> {
        let live = self.devices.get().ok_or(CoreError::MissingService)?;
        let rows:Vec<(String,String,String,Option<Uuid>,bool)>=rows!(tx,"SELECT d.id,d.name,d.platform,d.connection,
            EXISTS(SELECT FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id)
            WHERE e.wid=d.wid AND e.linked_device_id=d.id AND b.status='active' AND e.wake_status='active' AND e.wake_url<>'')
            FROM app.devices d WHERE d.wid=app.current_wid() AND status='bound' AND workspace_id='personal'
              AND owner_user_id='local-owner' AND ($1::text IS NULL OR d.id=$1) ORDER BY created_at,id",filter);
        rows.into_iter().map(|(id,name,platform,socket,wakeable)|{
            let (online,engines)=match socket{Some(s)=>live.status(&id,s)?,None=>(false,json!([]))};
            Ok(json!({"id":id,"name":name,"platform":platform,"online":online,"status":if online {"online"} else if wakeable {"sleeping"} else {"offline"},"wakeable":wakeable,"engines":engines}))
        }).collect()
    }
}
impl Workspace {
    async fn external_device_info<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        id: &str,
    ) -> Result<Option<ext::Device>> {
        let Some(device) = self.external_devices(tx, Some(id)).await?.pop() else {
            return Ok(None);
        };
        let (sessions, running, calls): (i64, i64, i64) = get!(
            tx,
            "SELECT count(*),count(*) FILTER(WHERE state IN ('running','waiting')),
                (SELECT count(*) FROM app.device_calls WHERE device_id=$1 AND status IN ('delivered','running'))
                FROM app.cli_agent_sessions WHERE device_id=$1 AND hidden=0",
            id
        )
        .ok_or(CoreError::Internal)?;
        Ok(Some(ext::Device {
            online: device["online"] == true,
            sessions,
            running,
            calls,
        }))
    }
    async fn external_resource_read<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        r: ext::Resource<'_>,
    ) -> Result<Response> {
        if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==&r.actor.id) {
            return Err(CoreError::Forbidden);
        }
        let v = r.input;
        let result = match r.operation {
            Op::Todos | Op::Todo => {
                let single = r.operation == Op::Todo;
                let today = todos::today(SystemTime::now())?;
                let mut items = tx.todo_views(&today, single.then_some(r.object)).await?;
                if single {
                    items
                        .pop()
                        .ok_or_else(|| todos::invalid("待办不存在或已删除"))?
                } else {
                    let status = v["status"]
                        .as_str()
                        .unwrap_or("open")
                        .trim()
                        .to_ascii_lowercase();
                    items.retain(|t| match status.as_str() {
                        "all" => true,
                        "open" | "" => t["status"] != "done",
                        x => t["status"] == x,
                    });
                    let names: Vec<(String, String)> = rows!(
                        tx,
                        "SELECT id,name FROM app.bots WHERE wid=app.current_wid() AND owner_user_id='local-owner'"
                    );
                    let names: HashMap<_, _> = names.into_iter().collect();
                    for t in &mut items {
                        let who = t["owner"].as_str().ok_or(CoreError::Internal)?;
                        t["ownerName"] = json!(if who == "me" {
                            "我"
                        } else {
                            names.get(who).map_or(who, String::as_str)
                        });
                    }
                    json!({"todos":items})
                }
            }
            Op::Secrets => {
                let mut list = tx
                    .vault_list(v["query"].as_str().unwrap_or_default())
                    .await?;
                json!({"items":list["items"].take()})
            }
            Op::Rename | Op::DeleteSecret | Op::RequestSecret | Op::Reveal => {
                return Err(CoreError::Forbidden);
            }
            Op::Devices => json!({"devices":self.external_devices(tx,None).await?}),
            Op::Sessions | Op::Session => {
                let device = v["deviceId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|x| !x.is_empty());
                let devices = self.external_devices(tx, device).await?;
                let single = r.operation == Op::Session;
                let mut entries:Vec<(Value,i64)>=rows!(tx,"SELECT jsonb_build_object('key',s.key,'deviceId',s.device_id,'deviceName',coalesce(d.name,s.device_id),
                   'engine',s.engine,'title',left(s.title,120),'cwd',s.cwd,'state',s.state,'lastActivityAt',s.last_activity_at),count(*) OVER()
                   FROM app.cli_agent_sessions s JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id)
                   WHERE s.wid=app.current_wid() AND s.hidden=0 AND NOT(s.key=ANY($1)) AND ($2::text IS NULL OR s.device_id=$2)
                   AND ($3::text IS NULL OR s.key=$3) AND d.status='bound' AND d.owner_user_id='local-owner'
                   ORDER BY s.last_activity_at DESC,s.key LIMIT 40",r.excluded_sessions,device,single.then_some(r.object));
                if single {
                    if entries.is_empty() {
                        return Err(ext::error(404, "NexAgent 会话不存在"));
                    }
                    // D22 rechecks group and worker exclusions after the read.
                    // This is a session page, not a cross-session library batch.
                    let before = v["before"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let page = tx.cli_page(r.object, before, false, &self.cipher).await?;
                    let safe = tx.vault_masks(&self.vault).await?.mask_deep(&page).0;
                    return Ok(Response::Json(session_page(&safe)?));
                }
                let total = entries.first().map_or(0, |r| r.1);
                for (s, _) in &mut entries {
                    s["online"] = json!(
                        devices
                            .iter()
                            .any(|d| d["id"] == s["deviceId"] && d["online"] == true)
                    )
                }
                json!({"sessions":entries.into_iter().map(|(v,_)|v).collect::<Vec<_>>(),"total":total,"devices":devices})
            }
            Op::Download | Op::ReadFile => {
                // D14 reads both Local and Remote outside SQL. The completion
                // path resolves the descriptor and rechecks the live grant.
                let row = tx.external_attachment_record(&r.actor.id, r.object).await?;
                return Ok(Response::Pending(row.file.id));
            }
            Op::Find if v["open"].as_str().is_some_and(|s| !s.trim().is_empty()) => {
                self.memory_read(tx, &r).await?
            }
            Op::Recall | Op::Search | Op::Find => return self.search_request(tx, &r).await,
            Op::Memory | Op::Memories => self.memory_read(tx, &r).await?,
            Op::Books | Op::Toc | Op::Page => self.library_read(tx, &r).await?,
            _ => return Err(CoreError::Forbidden),
        };
        Ok(Response::Json(
            tx.vault_masks(&self.vault).await?.mask_deep(&result).0,
        ))
    }
}

impl MailQueries<PgRead> for Workspace {
    fn device<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, Option<ext::Device>> {
        Box::pin(self.external_device_info(tx, id))
    }
    fn resource<'a>(&'a self, tx: &'a mut PgRead, r: ext::Resource<'a>) -> Pending<'a, Response> {
        Box::pin(self.external_resource_read(tx, r))
    }
    fn result<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a ext::Bot,
        ticket: &'a str,
    ) -> Pending<'a, Response> {
        Box::pin(self.cli_result(tx, bot, ticket))
    }
}

impl MailQueries<PgWrite> for Workspace {
    fn device<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, Option<ext::Device>> {
        Box::pin(self.external_device_info(tx, id))
    }
    fn resource<'a>(&'a self, tx: &'a mut PgWrite, r: ext::Resource<'a>) -> Pending<'a, Response> {
        Box::pin(async move {
            if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==&r.actor.id) {
                return Err(CoreError::Forbidden);
            }
            let bot = r.actor.id.as_str();
            let actor = format!("bot:{bot}");
            let v = r.input;
            match r.operation {
                Op::Upload => self.upload(tx, &r).await.map(Response::Json),
                Op::Start | Op::SendCli | Op::Interrupt => self.reserve_cli(tx, &r).await,
                Op::NewTodo
                | Op::EditTodo
                | Op::NewBook
                | Op::NewPage
                | Op::EditPage
                | Op::NewMemory
                | Op::EditMemory
                | Op::SaveMemory => {
                    let masks = tx.vault_masks(&self.vault).await?;
                    let data = masks.mask_deep(v).0;
                    let scoped = ext::Resource { input: &data, ..r };
                    let value = match scoped.operation {
                        Op::NewTodo | Op::EditTodo => self.todo_write(tx, &scoped).await?,
                        Op::NewBook | Op::NewPage | Op::EditPage => {
                            self.library_write(tx, &scoped).await?
                        }
                        _ => self.memory_write(tx, &scoped).await?,
                    };
                    Ok(Response::Json(masks.mask_deep(&value).0))
                }
                Op::RequestSecret => {
                    tx.lock_workflow().await?;
                    let lock = tx.lock_for_delivery(bot, true).await?;
                    let conv = tx.main_locked(&lock).await?;
                    let mut payload = json!({"conversationId": conv});
                    if let Some(id) = v
                        .get("secretId")
                        .filter(|x| !x.is_null())
                        .or_else(|| v.get("itemId").filter(|x| !x.is_null()))
                    {
                        payload["itemId"] = id.clone();
                    }
                    if let Some(scene) = v.get("scene") {
                        payload["scene"] = scene.clone();
                    }
                    if let Some(fields) = v.get("fields").filter(|x| !x.is_null()) {
                        payload["form"] = json!({"fields": fields});
                    } else if let Some(form) = v.get("form") {
                        payload["form"] = form.clone();
                    }
                    if let Some(ver) = v.get("expectedVersion").filter(|x| !x.is_null()) {
                        payload["expectedVersion"] = ver.clone();
                    }
                    let created = tx.vault_issue(&actor, false, &payload).await?;
                    let rid = created["requestId"]
                        .as_str()
                        .ok_or(CoreError::Internal)?
                        .to_owned();
                    let scene = created["card"]["scene"]
                        .as_str()
                        .ok_or(CoreError::Internal)?
                        .to_owned();
                    let update = created["card"]["update"].clone();
                    let content = format!("请填写「{scene}」");
                    let source = format!("secret:{rid}");
                    let message_id = tx
                        .publish_locked(
                            &lock,
                            crate::domains::conversations::Publication {
                                bot,
                                role: "assistant",
                                kind: "message",
                                source: &source,
                                content: &content,
                                sender: Some(bot),
                                task: None,
                                conversation: Some(&conv),
                            },
                        )
                        .await?;
                    tx.vault_attach(&rid, Some(&message_id), None).await?;
                    Ok(Response::Json(json!({
                        "requestId": rid,
                        "status": "pending",
                        "scene": scene,
                        "update": update,
                    })))
                }
                Op::Reveal => {
                    tx.lock_workflow().await?;
                    let lock = tx.lock_for_delivery(bot, true).await?;
                    let conv = tx.main_locked(&lock).await?;
                    let created = tx
                        .vault_issue(
                            &actor,
                            true,
                            &json!({"itemId": r.object, "conversationId": conv}),
                        )
                        .await?;
                    let rid = created["requestId"]
                        .as_str()
                        .ok_or(CoreError::Internal)?
                        .to_owned();
                    let scene = created["card"]["scene"]
                        .as_str()
                        .ok_or(CoreError::Internal)?
                        .to_owned();
                    let content = format!("查看「{scene}」");
                    let source = format!("secret:{rid}");
                    let message_id = tx
                        .publish_locked(
                            &lock,
                            crate::domains::conversations::Publication {
                                bot,
                                role: "assistant",
                                kind: "message",
                                source: &source,
                                content: &content,
                                sender: Some(bot),
                                task: None,
                                conversation: Some(&conv),
                            },
                        )
                        .await?;
                    tx.vault_attach(&rid, Some(&message_id), None).await?;
                    Ok(Response::Json(json!({
                        "requestId": rid,
                        "status": "pending",
                        "scene": scene,
                    })))
                }
                Op::Rename => {
                    let item = tx
                        .vault_edit(
                            &self.vault,
                            r.object,
                            crate::domains::vault::Edit::Rename,
                            v,
                            &crate::domains::vault::Audit::app(&actor, None),
                        )
                        .await?;
                    Ok(Response::Json(json!({
                        "id": item["id"],
                        "scene": item["scene"],
                        "version": item["version"],
                    })))
                }
                Op::DeleteSecret => {
                    let item = tx
                        .vault_edit(
                            &self.vault,
                            r.object,
                            crate::domains::vault::Edit::Delete,
                            v,
                            &crate::domains::vault::Audit::app(&actor, None),
                        )
                        .await?;
                    Ok(Response::Json(json!({
                        "deleted": true,
                        "id": item["id"],
                        "version": item["version"],
                    })))
                }
                _ => self.external_resource_read(tx, r).await,
            }
        })
    }
    fn result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a ext::Bot,
        ticket: &'a str,
    ) -> Pending<'a, Response> {
        Box::pin(self.cli_result(tx, bot, ticket))
    }
}

impl ExternalWake for Workspace {
    fn external<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        row: &'a Value,
    ) -> Pending<'a, core_domain::domains::vault::Delivery> {
        use core_domain::domains::vault::Delivery;
        Box::pin(async move {
            let kind = row["target_kind"].as_str().ok_or(CoreError::Internal)?;
            let target = row["target_id"].as_str().ok_or(CoreError::Internal)?;
            let content = row["content"].as_str().ok_or(CoreError::Internal)?;
            let source = row["source_key"].as_str().ok_or(CoreError::Internal)?;
            match kind {
                "bot" => {
                    let bridge = self.bridge();
                    let svc = crate::domains::external_bots::Services {
                        port: &bridge,
                        key: &self.vault,
                        origin: &self.origin,
                        groups: Some(&bridge),
                    };
                    match tx.external_notice(&svc, target, content, source).await {
                        Ok(_) => Ok(Delivery::Accepted),
                        Err(CoreError::Legacy { status: 404, .. } | CoreError::NotFound) => {
                            Ok(Delivery::Dead)
                        }
                        Err(e) => Err(e),
                    }
                }
                "cli" => {
                    if core_domain::domains::cli_environment::parse_key(target).is_err() {
                        return Ok(Delivery::Dead);
                    }
                    let rid = row["request_id"].as_str().unwrap_or("");
                    let body = json!({
                        "actor": format!("secret:{rid}"),
                        "text": content,
                        "delivery": "queue",
                        "clientMessageId": source,
                        "requestId": source,
                    });
                    match tx.cli_submit(target, &body, &self.cipher).await {
                        Ok(_) => Ok(Delivery::Accepted),
                        Err(CoreError::NotFound | CoreError::Invalid) => Ok(Delivery::Dead),
                        Err(CoreError::Busy | CoreError::Cli { .. }) => Ok(Delivery::Busy),
                        Err(e) => Err(e),
                    }
                }
                _ => Ok(Delivery::Dead),
            }
        })
    }
}
impl MailServices for Workspace {
    fn directory<'a>(&'a self, tx: &'a mut PgWrite, change: ext::Directory<'a>) -> Pending<'a, ()> {
        Box::pin(lifecycle::directory(tx, change))
    }
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: ext::Lifecycle<'a>,
    ) -> Pending<'a, Option<ext::Created>> {
        Box::pin(self.lifecycle_change(tx, change))
    }
    fn machine<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        digest: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        Box::pin(async move {
            sqlx::query_as("SELECT id,name FROM app.devices WHERE wid=app.current_wid() AND status='bound' AND owner_user_id='local-owner' AND machine_id=$1").bind(digest).fetch_optional(tx.connection()).await.map_err(db_error)
        })
    }
    fn organizer(
        &self,
        _: ext::organizer::Domain,
    ) -> Option<&dyn ext::organizer::Sources<PgWrite>> {
        None
    }
}

// Match the model-facing CLI page. Filter before serialization, retain the
// newest items within the shared budget, and never include private reasoning.
fn session_page(page: &Value) -> Result<Value> {
    use core_domain::domains::conversations::prefix;
    let entries = page["items"].as_array().ok_or(CoreError::Internal)?;
    let mut items = Vec::new();
    let mut remaining = 24_000;
    let mut dropped = false;
    for row in entries.iter().rev() {
        let Some(kind) = row["kind"].as_str() else {
            continue;
        };
        if kind == "thinking" {
            continue;
        }
        let mut item = json!({"id":row["id"],"kind":kind});
        let mut text = |key: &str, max: usize| {
            let s = row[key].as_str().unwrap_or_default();
            let shown = prefix(s, max);
            if shown.len() < s.len() {
                item["truncated"] = json!(true)
            }
            item[key] = json!(shown);
        };
        match kind {
            "turn" => item["phase"] = row["phase"].clone(),
            "tool" => {
                text("input", 400);
                if row["output"].as_str().is_some_and(|s| !s.is_empty()) {
                    text("output", 400)
                }
                item["name"] = row["name"].clone();
                item["status"] = row["status"].clone();
            }
            "user" | "assistant" | "notice" => {
                text("text", 2000);
                if kind == "notice" {
                    item["level"] = row["level"].clone()
                }
            }
            _ => continue,
        }
        let size = item.to_string().encode_utf16().count();
        if size > remaining {
            dropped = true;
            break;
        }
        remaining -= size;
        items.push(item);
    }
    items.reverse();
    let more = dropped || page["more"] == true;
    let mut result = json!({"more":more});
    if more && let Some(first) = items.first().or_else(|| entries.first()) {
        result["before"] = first["id"].clone()
    }
    if dropped {
        result["truncated"] = json!(true)
    }
    result["items"] = Value::Array(items);
    Ok(result)
}

#[cfg(test)]
#[test]
fn external_page_drops_reasoning_and_private_fields_before_returning_a_cursor() {
    let page = json!({"items":[{"kind":"thinking","id":"t","text":"hidden"},{"kind":"tool","id":"k","input":"x".repeat(420),"raw":"hidden"}],"more":true});
    let result = session_page(&page).unwrap();
    assert_eq!(result["before"], "k");
    assert_eq!(result["items"][0]["truncated"], true);
    assert!(!result.to_string().contains("hidden"));
}
