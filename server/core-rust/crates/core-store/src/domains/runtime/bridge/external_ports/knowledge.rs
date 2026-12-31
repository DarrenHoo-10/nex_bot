use super::*;
use crate::domains::{
    library::Edit,
    memory::{LibraryBridge, LibraryGate, LibraryGrant},
};
use core_domain::{
    access::WorkspaceContext,
    domains::{
        library::{
            projects::folder_key,
            wiki::{find_book, string},
        },
        memory::{Filter, Pool, Reader},
    },
};
const OWNER: &str = "local-owner";

// Unlike the general owner gate this grant is usable only for this bot.
// LibraryBridge applies the device projection (workspace documents only).
struct Gate(String);
impl LibraryGate for Gate {
    fn verify(&self, ctx: &WorkspaceContext) -> Result<LibraryGrant> {
        if !matches!(ctx.principal(), Principal::ExternalBot(id) if *id==self.0) {
            return Err(CoreError::Forbidden);
        }
        Ok(LibraryGrant {
            owner: OWNER.into(),
            finance: false,
            public_group: false,
        })
    }
}
fn library<M: Send>(tx: &PgTx<M>, actor: &ext::Bot) -> LibraryBridge {
    LibraryBridge {
        wid: tx.context().wid(),
        gate: Arc::new(Gate(actor.id.clone())),
    }
}
fn project(v: &Value) -> Option<String> {
    let name = ["project", "projectKey"]
        .iter()
        .filter_map(|k| v[*k].as_str())
        .map(str::trim)
        .find(|n| !n.is_empty())?;
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "auto" | "all" | "global" | "workspace"
    ) {
        return None;
    }
    folder_key(name)
}
fn kind(v: &Value) -> Option<&str> {
    v["kind"]
        .as_str()
        .map(str::trim)
        .filter(|s| matches!(*s, "fact" | "decision" | "rule" | "lesson" | "observation"))
}

impl Workspace {
    // Embedding and reranking can perform I/O. Return only normalized search
    // arguments to the service and let it reauthorize after retrieval.
    pub(super) async fn search_request<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        r: &ext::Resource<'_>,
    ) -> Result<Response> {
        let v = r.input;
        let kb = r.operation == Op::Search;
        let query = todos::text(&v["query"], if kb { 500 } else { 1000 })?;
        let args = json!({"query":query,"project":project(v),"all":true,"book":todos::optional(&v["book"],200)?,
            "includeKb":r.operation==Op::Find || v["includeKb"]==true,"limit":ext::clamp(&v["limit"],10,1,if kb{20}else{30})});
        Ok(Response::Pending(
            tx.vault_masks(&self.vault)
                .await?
                .mask_deep(&args)
                .0
                .to_string(),
        ))
    }
    pub(super) async fn library_read<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        r: &ext::Resource<'_>,
    ) -> Result<Value> {
        let snapshot = library(tx, r.actor)
            .load(tx, false, r.operation == Op::Books, &[])
            .await?;
        let mut inv = tx.library_inventory(snapshot.source, &self.cipher).await?;
        inv.books.retain(|b| b.scope == "workspace");
        if r.operation == Op::Books {
            let q = todos::optional(&r.input["query"], 500)?.to_lowercase();
            let books = inv
                .books
                .iter()
                .filter(|b| {
                    [&b.title, &b.slug, &b.description]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&q))
                })
                .map(|b| b.summary())
                .collect::<Vec<_>>();
            return Ok(json!({"books":books}));
        }
        let key = core_domain::domains::conversations::text(r.object, 200)?;
        let b = find_book(&inv.books, key, "")?.ok_or_else(|| ext::error(404, "未找到知识库"))?;
        if r.operation == Op::Toc {
            Ok(b.toc())
        } else {
            Ok(b.detail(b.resolve(r.sub, false)?))
        }
    }
    pub(super) async fn library_write(
        &self,
        tx: &mut PgWrite,
        r: &ext::Resource<'_>,
    ) -> Result<Value> {
        let (op, fields): (_, &[&str]) = match r.operation {
            Op::NewBook => (
                "create-book",
                &["title", "slug", "cover", "description", "indexContent"],
            ),
            Op::NewPage => (
                "create-page",
                &["title", "content", "slug", "summary", "isIndex"],
            ),
            Op::EditPage => (
                "update-page",
                &["title", "content", "summary", "expectedVersion"],
            ),
            _ => return Err(CoreError::Forbidden),
        };
        let mut body = json!({"scope":"workspace","book":r.object.trim(),"page":r.sub.trim()});
        for k in fields {
            if let Some(value) = r.input.get(*k) {
                body[*k] = if *k == "expectedVersion" {
                    json!(ext::clamp(value, 0, 1, 1_000_000))
                } else {
                    value.clone()
                };
            }
        }
        if r.operation != Op::EditPage || body.get("title").is_some() {
            todos::text(&body["title"], 200)?;
        }
        if r.operation == Op::NewPage || body.get("content").is_some() {
            todos::text(&body["content"], 50_000)?;
        }
        let bridge = library(tx, r.actor);
        tx.ensure_library_settings().await?;
        let snapshot = bridge.locked_snapshot(tx).await?;
        let mut inv = tx.library_inventory(snapshot.source, &self.cipher).await?;
        inv.books.retain(|b| b.scope == "workspace");
        let actor = format!("bot:{}", r.actor.id);
        let result = tx
            .library_edit(
                &inv,
                &bridge,
                Edit {
                    op,
                    body: &body,
                    actor: &actor,
                    at: now(),
                },
            )
            .await?;
        let mut reply = json!({"warnings":result.http["warnings"]});
        if r.operation != Op::EditPage {
            reply["book"] = result.book.summary();
        }
        reply[if r.operation == Op::NewBook {
            "indexPage"
        } else {
            "page"
        }] = result.book.detail(result.page.ok_or(CoreError::Internal)?);
        Ok(reply)
    }
    pub(super) async fn memory_read<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        r: &ext::Resource<'_>,
    ) -> Result<Value> {
        let v = r.input;
        match r.operation {
            Op::Memory => {
                let mut result = tx.device_note(OWNER, r.object).await?;
                Ok(result["item"].take())
            }
            Op::Memories => {
                let scope = string(&v["scope"]);
                let key = project(v);
                let filter = Filter {
                    unified: true,
                    all: scope != "workspace",
                    project_only: scope == "project" && key.is_some(),
                    project: key.as_deref(),
                    kind: kind(v),
                    ..Default::default()
                };
                let rows = tx
                    .memory_rows(
                        &Reader::owner(OWNER),
                        Pool::Note,
                        &filter,
                        ext::clamp(&v["limit"], 30, 1, 100),
                    )
                    .await?;
                let items = rows
                    .iter()
                    .filter(|row| {
                        !matches!(scope, "workspace" | "project") || row.extra["scope"] == scope
                    })
                    .map(|row| row.item())
                    .collect::<Vec<_>>();
                Ok(json!({"items":items}))
            }
            Op::Find => {
                let raw = todos::text(&v["open"], 200)?;
                if ["message:", "entry:", "episode:", "cli:"]
                    .iter()
                    .any(|prefix| raw.starts_with(prefix))
                {
                    return Err(ext::error(
                        403,
                        "外部助手不支持查看原话、运行记录或对话档案",
                    ));
                }
                let key = raw.strip_prefix("memory:").unwrap_or(raw);
                let mut ids = vec![key.to_owned()];
                for pool in [Pool::Note, Pool::Document] {
                    if pool == Pool::Document
                        && let Some((book, page)) = raw.split_once('/')
                    {
                        let candidate:Option<(String,)>=get!(tx,"SELECT d.id FROM app.memory_documents d JOIN app.kb_books b ON (b.wid,b.id)=(d.wid,d.book_id)
                          WHERE d.wid=app.current_wid() AND b.slug=$1 AND d.page_slug=$2 AND d.scope='workspace' AND b.scope='workspace'
                          AND d.status='active' AND b.status='active' AND b.id NOT IN(SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks')",book,page);
                        if let Some((id,)) = candidate {
                            ids.push(id);
                        }
                    }
                    if let Some(row) = tx
                        .memory_rows(
                            &Reader::owner(OWNER),
                            pool,
                            &Filter {
                                ids: &ids,
                                all: true,
                                unified: true,
                                ..Default::default()
                            },
                            1,
                        )
                        .await?
                        .pop()
                    {
                        let mut out = json!({"id":row.id,"ref":format!("memory:{}",row.id),"title":row.title,"content":row.content,
                            "version":row.version,"updatedAt":row.updated,"source":if pool==Pool::Note{"笔记"}else{"知识库"}});
                        for k in [
                            "bookSlug",
                            "pageSlug",
                            "summary",
                            "tags",
                            "kind",
                            "scope",
                            "projectKey",
                        ] {
                            if let Some(value) = row.extra.get(k) {
                                out[k] = value.clone()
                            }
                        }
                        return Ok(out);
                    }
                }
                Err(ext::error(404, "没有这条记忆"))
            }
            _ => Err(CoreError::Forbidden),
        }
    }
    pub(super) async fn memory_write(
        &self,
        tx: &mut PgWrite,
        r: &ext::Resource<'_>,
    ) -> Result<Value> {
        let v = r.input;
        let create = r.operation != Op::EditMemory;
        let mut body = json!({"id":r.object,"scope":v["scope"],"project":project(v),"sourceKind":"external_bot","sourceRef":format!("ext-bot:{}",r.actor.id)});
        if create || v.get("text").is_some() || v.get("content").is_some() {
            body["content"] = json!(todos::text(
                v.get("text")
                    .filter(|s| !s.is_null())
                    .unwrap_or(&v["content"]),
                10_000
            )?);
        }
        if let Some(title) = v.get("title") {
            body["title"] = json!(if create {
                todos::optional(title, 200)?
            } else {
                todos::text(title, 200)?
            });
        }
        if let Some(k) = kind(v) {
            body["kind"] = json!(k)
        }
        if let Some(tags) = v.get("tags") {
            let tags = tags
                .as_array()
                .filter(|a| a.len() <= 16)
                .ok_or_else(|| invalid("标签无效"))?;
            body["tags"] = json!(
                tags.iter()
                    .map(|v| todos::text(v, 40))
                    .collect::<Result<Vec<_>>>()?
            );
        }
        if !create {
            body["supersede"] = json!(v["supersede"] == true);
            if let Some(n) = v.get("expectedVersion") {
                body["expectedVersion"] = json!(ext::clamp(n, 0, 1, 1_000_000));
            }
        }
        tx.external_note_write(&r.actor.id, create, &body).await
    }
}
