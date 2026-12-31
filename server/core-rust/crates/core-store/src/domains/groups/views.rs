use super::*;
impl<M: Send> PgTx<M> {
    pub(super) async fn group_view(&mut self, r: &Room, joined: i64) -> Result<Value> {
        let wid = self.context().wid();
        let last:Option<(String,String)>=sqlx::query_as("SELECT author,content FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND seq>$3 AND deleted_at IS NULL ORDER BY seq DESC LIMIT 1")
            .bind(wid).bind(&r.group).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?;
        let unread:i64=sqlx::query_scalar("SELECT count(*) FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND seq>$3 AND deleted_at IS NULL AND sender_id IS NOT NULL")
            .bind(wid).bind(&r.group).bind(joined.max(num(&r.raw,"read_seq")?)).fetch_one(self.connection()).await.map_err(db_error)?;
        let preview = last
            .map(|(a, c)| format!("{a} · {}", prefix(&c, 100)))
            .unwrap_or_default();
        r.view(joined, preview, unread)
    }
    pub(super) async fn group_list(
        &mut self,
        port: &dyn Reader<Self>,
        a: &Actor<'_>,
        lock: bool,
    ) -> Result<Value> {
        let ids:Vec<String>=sqlx::query_scalar("SELECT g.id FROM app.native_groups g WHERE wid=$1 AND ($2::text IS NULL OR EXISTS(
            SELECT FROM app.group_members m WHERE m.wid=g.wid AND m.group_id=g.id AND m.bot_id=$2)) ORDER BY updated_at DESC,id")
            .bind(self.context().wid()).bind(a.bot).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut groups = Vec::new();
        let mut manual = true;
        for id in ids {
            let room = self.load_room(port, &id, lock).await?;
            let joined = room.access(a, false)?;
            manual &= room.members.is_empty();
            groups.push(self.group_view(&room, joined).await?)
        }
        Ok(json!({"groups":groups,"manualOnly":manual}))
    }
    pub(super) async fn group_history(
        &mut self,
        r: &Room,
        input: &Value,
        joined: i64,
        owner: bool,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let bad = || invalid("分页参数无效");
        let (boundary, inclusive) = if let Some(anchor) = input.get("through") {
            (sqlx::query_scalar::<_,i64>("SELECT seq FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND id=$3 AND seq>$4 AND deleted_at IS NULL")
                .bind(wid).bind(&r.group).bind(text(anchor,100)?).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"引用消息不存在"))?, true)
        } else if input["before"].is_null() {
            (9_007_199_254_740_991, false)
        } else {
            (integer(&input["before"]).ok_or_else(bad)?, false)
        };
        let limit = if input["limit"].is_null() {
            80
        } else {
            integer(&input["limit"])
                .filter(|n| (1..=200).contains(n))
                .ok_or_else(bad)?
        };
        let mut messages:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',m.id,'seq',m.seq,'rootId',m.root_id,'senderId',m.sender_id,
            'author',m.author,'content',m.content,'quoteId',CASE WHEN $3=0 OR q.seq>$3 THEN m.quote_id END,'createdAt',m.created_at,
            'mentions',m.mentions::jsonb,'route',m.route,'note',m.note,'files',coalesce((SELECT jsonb_agg(jsonb_build_object('id',f.id,'name',f.name,'size',f.size)
            ORDER BY f.legacy_seq,f.id) FROM app.group_files f WHERE f.wid=m.wid AND f.message_id=m.id),'[]'::jsonb))
            ||jsonb_strip_nulls(jsonb_build_object('workId',w.work_id,'discuss',CASE WHEN m.route='discuss' THEN (SELECT d.stage FROM app.group_deliveries d
            WHERE d.wid=m.wid AND d.message_id=m.id AND d.stage IN ('opinion','respond') LIMIT 1) END,
            'part',CASE WHEN question.route='discuss' AND answer.stage IN ('opinion','respond','summary') THEN answer.stage END))
            FROM app.group_messages m LEFT JOIN app.group_messages q ON q.wid=m.wid AND q.id=m.quote_id AND q.group_id=m.group_id AND q.deleted_at IS NULL
            LEFT JOIN app.group_work_roots w ON (w.wid,w.group_id,w.root_id)=(m.wid,m.group_id,m.root_id)
            LEFT JOIN app.group_deliveries answer ON answer.wid=m.wid AND answer.task_id=m.source_task AND answer.group_id=m.group_id
            LEFT JOIN app.group_messages question ON question.wid=m.wid AND question.id=answer.message_id
            WHERE m.wid=$1 AND m.group_id=$2 AND m.deleted_at IS NULL AND m.seq>$3 AND (m.seq<$4 OR ($6 AND m.seq=$4)) ORDER BY m.seq DESC LIMIT $5")
            .bind(wid).bind(&r.group).bind(joined).bind(boundary).bind(limit+1).bind(inclusive).fetch_all(self.connection()).await.map_err(db_error)?;
        let more = messages.len() > limit as usize;
        messages.truncate(limit as usize);
        messages.reverse();
        let roots = messages
            .iter()
            .map(|v| get(v, "rootId"))
            .collect::<Result<Vec<_>>>()?;
        let mut deliveries:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',d.id,'rootId',d.root_id,'messageId',d.message_id,'botId',d.bot_id,
            'stage',CASE WHEN d.dispatch_id IS NOT NULL OR d.stage LIKE 'consent:%' OR d.stage='board' THEN 'reply' ELSE d.stage END,
            'status',CASE WHEN d.status='running' AND t.status IN ('queued','paused','needs_reconciliation','awaiting_approval') THEN t.status ELSE d.status END,'detail',d.detail)
            FROM app.group_deliveries d LEFT JOIN app.tasks t ON t.wid=d.wid AND t.id=d.task_id JOIN app.group_messages m ON m.wid=d.wid AND m.id=d.message_id
            WHERE d.wid=$1 AND d.group_id=$2 AND d.root_id=ANY($3) AND ($4 OR (d.dispatch_id IS NULL AND d.stage NOT LIKE 'consent:%'))
            AND m.deleted_at IS NULL AND m.seq>$5 ORDER BY d.legacy_seq,d.id")
            .bind(wid).bind(&r.group).bind(roots).bind(owner).bind(joined).fetch_all(self.connection()).await.map_err(db_error)?;
        for d in &mut deliveries {
            if d["status"] == "failed"
                && let Some(raw) = d["detail"].as_str().filter(|v| !v.is_empty())
            {
                d["detail"] = json!(failure(raw))
            }
        }
        let mut view = json!({"group":self.group_view(r,joined).await?,"messages":messages,"deliveries":deliveries,"canDiscuss":r.check_discuss().is_ok(),"manualOnly":r.members.is_empty(),"hasMore":more});
        if owner
            && r.raw["dispatch_consent"].is_null()
            && r.lead.is_some()
            && !r.outsiders().is_empty()
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM app.group_dispatch_waits WHERE wid=$1 AND group_id=$2)",
            )
            .bind(wid)
            .bind(&r.group)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            view["dispatchConsent"] = json!({"botId":r.lead,"externalIds":r.outsiders()})
        }
        Ok(view)
    }
}
/// Validate, decode and encrypt before opening the workflow transaction.
pub struct PreparedUpload {
    name: String,
    mime: String,
    size: i64,
    ciphertext: String,
}
impl PreparedUpload {
    pub(in crate::domains) fn forwarded(
        name: String,
        mime: String,
        size: i64,
        ciphertext: String,
    ) -> Self {
        Self {
            name,
            mime,
            size,
            ciphertext,
        }
    }
    pub fn prepare(svc: &Services<'_>, data: &Value) -> Result<Self> {
        let file = upload(data, |b| svc.port.mime(b))?;
        Ok(Self {
            name: file.name,
            mime: file.mime,
            size: file.size,
            ciphertext: svc.key.encrypt(file.encoded)?,
        })
    }
}
#[derive(PartialEq, Eq)]
pub struct SealedFile {
    id: String,
    message: String,
    name: String,
    mime: String,
    size: i64,
    cipher: String,
    object: Option<String>,
    digest: Option<String>,
}
impl SealedFile {
    pub fn remote(&self) -> Result<Option<(String, &str, &str, usize)>> {
        use crate::domains::attachments::ObjectOwner;
        match (&self.object, &self.digest) {
            (None, None) if !self.cipher.is_empty() => Ok(None),
            (Some(key), Some(digest)) if self.cipher.is_empty() => {
                let size = usize::try_from(self.size)
                    .ok()
                    .filter(|n| (1..=core_domain::domains::attachments::MAX_ARCHIVE).contains(n))
                    .ok_or(CoreError::TooLarge)?;
                Ok(Some((
                    ObjectOwner::Group.object_id(&self.id),
                    key,
                    digest,
                    size,
                )))
            }
            _ => Err(CoreError::Conflict),
        }
    }

    pub fn open(self, key: &VaultKey, downloaded: Option<String>) -> Result<Value> {
        if self.object.is_some() != downloaded.is_some() {
            return Err(CoreError::Conflict);
        }
        let raw = key.decrypt(&downloaded.unwrap_or(self.cipher))?;
        Ok(json!({"name":self.name,"mime":self.mime,"data":raw.as_str()}))
    }
}
impl PgWrite {
    /// Same membership, task scope and join boundary on both sides of OSS I/O.
    pub async fn group_tool_file(
        &mut self,
        port: &Port,
        task: &str,
        input: &Value,
    ) -> Result<SealedFile> {
        trusted(self.context())?;
        if !self.tool_caller(task).await?.source.allows("group.file") {
            return Err(CoreError::Forbidden);
        }
        if let ToolPermission::ConsentRequired(msg) = self
            .check_group_tool(port, task, "group.file", input)
            .await?
        {
            return Err(invalid(msg));
        }
        let bot:String=sqlx::query_scalar("SELECT t.bot_id FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
            WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NULL AND b.status='active' AND b.owner_user_id='local-owner'
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))")
            .bind(task).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        let room = self
            .load_room(port, text(&input["groupId"], 100)?, false)
            .await?;
        let joined = room.member(&bot).ok_or(CoreError::Forbidden)?.joined;
        self.sealed_group_file(&room, text(&input["attachmentId"], 100)?, joined)
            .await
    }
}
impl PgWrite {
    pub async fn store_group_upload(
        &mut self,
        svc: &Services<'_>,
        group: &str,
        file: PreparedUpload,
    ) -> Result<Value> {
        let now = self.group_now().await?;
        let group = text(&json!(group), 100)?.to_owned();
        let session = match self.context().principal() {
            Principal::User(id) if id == "local-owner" => self
                .context()
                .session()
                .ok_or(CoreError::Unauthorized)?
                .id
                .clone(),
            Principal::ExternalBot(bot) => format!("ext-bot:{bot}"),
            _ => return Err(CoreError::Forbidden),
        };
        let room = self.room(svc.port, &group).await?;
        if let Principal::ExternalBot(bot) = self.context().principal()
            && !room.member(bot).is_some_and(|m| m.bot.external)
        {
            return Err(CoreError::Forbidden);
        }
        if room.archived() {
            return Err(error(409, "群已归档"));
        }
        self.insert_group_file(&group, &session, file, now).await
    }
    pub(super) async fn upload_group(
        &mut self,
        svc: &Services<'_>,
        group: &str,
        session: &str,
        data: &Value,
        now: i64,
    ) -> Result<Value> {
        self.insert_group_file(group, session, PreparedUpload::prepare(svc, data)?, now)
            .await
    }
    pub(in crate::domains) async fn insert_group_file(
        &mut self,
        group: &str,
        session: &str,
        file: PreparedUpload,
        now: i64,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(wid).bind(&id).bind(group).bind(session).bind(&file.name).bind(file.size).bind(file.mime).bind(file.ciphertext).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("attachments.archive");
        Ok(json!({"id":id,"name":file.name,"size":file.size}))
    }
}
impl<M: Send> PgTx<M> {
    pub(super) async fn sealed_group_file(
        &mut self,
        r: &Room,
        id: &str,
        joined: i64,
    ) -> Result<SealedFile> {
        use sqlx::Row;
        let row=sqlx::query("SELECT f.message_id,f.name,f.mime,f.size,f.ciphertext,f.object_key,f.ciphertext_hash FROM app.group_files f JOIN app.group_messages m
            ON f.wid=m.wid AND f.group_id=m.group_id AND f.message_id=m.id WHERE f.wid=$1 AND f.group_id=$2 AND f.id=$3 AND m.deleted_at IS NULL AND m.seq>$4")
            .bind(self.context().wid()).bind(&r.group).bind(id).bind(joined).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("群文件不可用"))?;
        Ok(SealedFile {
            id: id.into(),
            message: row.try_get("message_id").map_err(db_error)?,
            name: row.try_get("name").map_err(db_error)?,
            mime: row.try_get("mime").map_err(db_error)?,
            size: row.try_get("size").map_err(db_error)?,
            cipher: row.try_get("ciphertext").map_err(db_error)?,
            object: row.try_get("object_key").map_err(db_error)?,
            digest: row.try_get("ciphertext_hash").map_err(db_error)?,
        })
    }
    pub(super) async fn group_file(
        &mut self,
        svc: &Services<'_>,
        r: &Room,
        a: &Actor<'_>,
        input: &Value,
        joined: i64,
    ) -> Result<Value> {
        let id = text(&input["attachmentId"], 100)?;
        let file = self.sealed_group_file(r, id, joined).await?;
        if file.remote()?.is_some() {
            return Err(CoreError::Conflict);
        }
        let SealedFile {
            name, mime, cipher, ..
        } = file;
        let clear = svc.key.decrypt(&cipher)?;
        let data = clear.as_str();
        if a.bot.is_none() || (a.task.is_none() && input["download"] == true) {
            return Ok(json!({"name":name,"mime":mime,"data":data}));
        }
        svc.port.read_file(&name, &mime, data)
    }
}
