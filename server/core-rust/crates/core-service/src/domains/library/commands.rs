//! The dispatcher supplies a verified device session and a receipt. The raw
//! argument object never supplies authority, an approval or an idempotency key.
use super::*;
use core_domain::legacy_digest::canonical;
use core_store::postgres::PgTx;
use std::collections::BTreeSet;

pub struct Commands;

// A workspace has one active writer. Coalesce concurrent searches for the
// same receipt before any embedding call. Durable deduplication and access
// checks are still done inside the database after a restart or takeover.
async fn search_turn(ctx: &WorkspaceContext, receipt: &str) -> tokio::sync::OwnedMutexGuard<()> {
    use std::sync::{Arc, LazyLock, Mutex, Weak};
    type Pending =
        HashMap<(core_domain::access::WorkspaceId, String), Weak<tokio::sync::Mutex<()>>>;
    static SEARCHES: LazyLock<Mutex<Pending>> = LazyLock::new(Default::default);
    let lock = {
        let mut pending = SEARCHES.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, v| v.strong_count() != 0);
        let slot = pending.entry((ctx.wid(), receipt.to_owned())).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        })
    };
    lock.lock_owned().await
}

#[derive(Clone, Copy)]
pub struct Approval<'a> {
    pub id: &'a str,
    pub version: i64,
}

pub struct Preview {
    pub id: String,
    pub version: i64,
    pub summary: String,
    pub detail: String,
}

#[derive(Clone, Copy)]
pub struct CommandRequest<'a> {
    pub wire_name: &'a str,
    pub session: &'a str,
    pub args: &'a Value,
    pub receipt: &'a str,
    pub approved: Option<Approval<'a>>,
    pub public_group: bool,
}

struct Key {
    receipt: String,
    request: String,
}
impl CommandRequest<'_> {
    fn command(&self, ctx: &WorkspaceContext) -> Result<&str> {
        if self.public_group {
            return Err(error(403, "含外部 Bot 的群协作不能访问私人记忆和知识库"));
        }
        if !matches!(ctx.principal(), Principal::Device(_))
            || self.session.trim().is_empty()
            || self.session.contains('\0')
        {
            return Err(CoreError::Forbidden);
        }
        let raw = self
            .wire_name
            .strip_prefix("kb.")
            .ok_or(CoreError::Invalid)?;
        let op = match raw {
            "show" | "get" => "read",
            "link" => "links",
            "add" => "create",
            "rm" => "delete",
            "list" | "toc" | "read" | "links" | "search" | "create-book" | "create" | "update"
            | "delete" => raw,
            _ => return Err(error(400, format!("未知的知识库子命令: {raw}"))),
        };
        cli::validate(op, self.args)?;
        Ok(op)
    }
    fn key(&self, ctx: &WorkspaceContext, command: &str) -> Result<Key> {
        let Principal::Device(device) = ctx.principal() else {
            return Err(CoreError::Forbidden);
        };
        if self.receipt.trim().is_empty() || !self.args.is_object() {
            return Err(CoreError::Invalid);
        }
        Ok(Key {
            receipt: hash(self.receipt),
            request: hash(&canonical(&json!([
                ctx.wid().to_string(),
                device,
                self.session,
                command,
                self.args
            ]))),
        })
    }
}

/// Only the encrypted response and visibility stamps are kept. A replay
/// checks current D27 headers but never runs a model, search or mutation.
pub(super) struct Recorded {
    pub response: Value,
    pub refs: Vec<Value>,
}
fn reference(book: &Book, doc: &str) -> Result<Value> {
    let meta = |p: &Page| {
        json!([
            p.id,
            p.version,
            p.slug,
            p.title,
            p.summary,
            p.access_level,
            p.updated_at
        ])
    };
    let pages = if doc.is_empty() {
        let mut pages = book.pages.iter().collect::<Vec<_>>();
        pages.sort_unstable_by_key(|p| &p.id);
        json!([
            book.version,
            pages.into_iter().map(meta).collect::<Vec<_>>()
        ])
    } else {
        meta(
            book.pages
                .iter()
                .find(|p| p.id == doc)
                .ok_or(CoreError::Forbidden)?,
        )
    };
    let stamp = hash(
        &json!([
            book.id,
            book.scope,
            book.bot_id,
            book.title,
            book.slug,
            book.legacy,
            pages
        ])
        .to_string(),
    );
    Ok(json!({"book":book.id,"doc":doc,"stamp":stamp}))
}
impl Recorded {
    pub(super) fn capture(books: &[Book], response: Value) -> Result<Self> {
        let data = &response["data"];
        let mut targets = BTreeSet::new();
        for b in array(&data["books"]).iter().chain(data["toc"].get("book")) {
            targets.insert((string(&b["id"]), ""));
        }
        for p in ["page", "indexPage"].iter().filter_map(|k| data.get(*k)) {
            let book = string(&p["bookId"]);
            targets.insert((book, string(&p["id"])));
            for link in array(&p["outLinks"]).iter().chain(array(&p["backLinks"])) {
                targets.insert((book, string(&link["documentId"])));
            }
        }
        for h in array(&data["hits"]) {
            let id = string(&h["bookId"]);
            let book = books
                .iter()
                .find(|b| b.id == id && b.scope == "workspace")
                .ok_or(CoreError::Forbidden)?;
            if !book.pages.iter().any(|p| {
                p.id == h["documentId"] && h["version"] == p.version && h["pageTitle"] == p.title
            }) {
                return Err(CoreError::Forbidden);
            }
            targets.insert((id, string(&h["documentId"])));
        }
        let mut refs = Vec::with_capacity(targets.len());
        for (id, doc) in targets {
            let b = books
                .iter()
                .find(|b| b.id == id)
                .ok_or(CoreError::Forbidden)?;
            refs.push(reference(b, doc)?);
        }
        Ok(Self { response, refs })
    }
    fn verify(&self, books: &[Book]) -> Result<()> {
        for r in &self.refs {
            let b = books
                .iter()
                .find(|b| r["book"] == b.id)
                .ok_or(CoreError::Forbidden)?;
            if reference(b, string(&r["doc"]))? != *r {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(())
    }
}

async fn cached<M: Send>(
    tx: &mut PgTx<M>,
    reader: &dyn Sources<PgTx<M>>,
    cipher: &WorkspaceCipher,
    key: &Key,
) -> Result<Option<Value>> {
    let Some(mut saved) = tx
        .library_command_result(&key.receipt, &key.request, cipher)
        .await?
    else {
        return Ok(None);
    };
    let old = Recorded {
        response: saved["response"].take(),
        refs: saved["refs"]
            .as_array_mut()
            .map(std::mem::take)
            .ok_or(CoreError::Internal)?,
    };
    let headers = reader.catalog(tx).await?;
    let current = tx.library_inventory(headers, cipher).await?;
    old.verify(&current.books)?;
    Ok(Some(old.response))
}
impl Commands {
    pub async fn preview(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        req: CommandRequest<'_>,
    ) -> Result<Preview> {
        if req.command(ctx)? != "delete" {
            return Err(CoreError::Invalid);
        }
        let svc = state.service::<Services>()?;
        let mut tx = state.store()?.read(ctx).await?;
        let inv = tx.library_catalog(&*svc.reader, &svc.cipher).await?;
        cli::preview(&inv, req.args)
    }
    pub async fn replay(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        req: CommandRequest<'_>,
    ) -> Result<Value> {
        let key = req.key(ctx, req.command(ctx)?)?;
        let svc = state.service::<Services>()?;
        let mut tx = state.store()?.read(ctx).await?;
        cached(&mut tx, &*svc.reader, &svc.cipher, &key)
            .await?
            .ok_or(CoreError::NotFound)
    }
    pub async fn execute(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        req: CommandRequest<'_>,
    ) -> Result<Value> {
        match self.run(state, ctx, fence, req).await {
            Err(CoreError::Legacy { message, .. }) => Ok(json!({"ok":false,"error":message})),
            result => result,
        }
    }
    async fn run(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        req: CommandRequest<'_>,
    ) -> Result<Value> {
        let command = req.command(ctx)?;
        let key = req.key(ctx, command)?;
        let svc = state.service::<Services>()?;
        let store = state.store()?;
        let _turn = if command == "search" {
            Some(search_turn(ctx, &key.receipt).await)
        } else {
            None
        };
        let prepared = if matches!(command, "list" | "read" | "search" | "toc" | "links") {
            let mut tx = store.read(ctx).await?;
            if let Some(value) = cached(&mut tx, &*svc.reader, &svc.cipher, &key).await? {
                return Ok(value);
            }
            drop(tx);
            // Embedding and reranking never run while holding a write fence.
            Some(cli::query(state, &svc, ctx, command, req.args).await?)
        } else {
            None
        };
        let mut tx = store.write(ctx, fence).await?;
        tx.library_lock().await?;
        // Check again after serialization. A competing request may just have
        // committed, including after a client timed out awaiting its reply.
        if let Some(value) = cached(&mut tx, &*svc.memory, &svc.cipher, &key).await? {
            return Ok(value);
        }
        let at = now(state)?;
        let record = if let Some(record) = prepared {
            let headers = svc.memory.catalog(&mut tx).await?;
            let current = tx.library_inventory(headers, &svc.cipher).await?;
            record.verify(&current.books)?;
            record
        } else {
            cli::mutate(
                &mut tx,
                &svc,
                req.session,
                command,
                req.args,
                req.approved,
                at,
            )
            .await?
        };
        let payload=(command!="delete").then(||json!({"request":key.request,"receipt":key.receipt,"response":record.response,"refs":record.refs}));
        tx.library_command_save(
            &key.receipt,
            &key.request,
            payload.as_ref(),
            &svc.cipher,
            at,
        )
        .await?;
        tx.commit().await?;
        if matches!(command, "create-book" | "create" | "update")
            && (req.args["syncEmbed"] == true || req.args["sync"] == true)
        {
            let data = &record.response["data"];
            let id = string(&data.get("page").unwrap_or(&data["indexPage"])["id"]);
            let _ = worker::sync_page(state, &svc, ctx, fence, id).await;
            // Authorization may have changed while the embedder ran.
            return self.replay(state, ctx, req).await;
        }
        Ok(record.response)
    }
}
