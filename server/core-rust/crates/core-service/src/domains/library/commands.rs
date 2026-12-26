//! The dispatcher supplies a verified device session and a receipt. The raw
//! argument object never supplies authority, an approval or an idempotency key.
use super::*;
use core_domain::legacy_digest::canonical;
use std::collections::BTreeSet;

pub struct Commands;

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommandReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn read_only(op: &str) -> bool {
    matches!(op, "list" | "read" | "search" | "toc" | "links")
}

#[derive(Clone, Copy)]
pub struct Approval<'a> {
    pub id: &'a str,
    pub version: i64,
    pub snapshot: Option<&'a str>,
}

pub struct Preview {
    pub id: String,
    pub version: i64,
    pub summary: String,
    pub detail: String,
    pub snapshot: Option<String>,
}

#[derive(Clone, Copy)]
pub struct CommandRequest<'a> {
    pub wire_name: &'a str,
    pub session: &'a str,
    pub args: &'a Value,
    /// Bound to D24's verified request. Never derived from wire arguments.
    pub acceptance: &'a dyn CommandAcceptance<PgWrite>,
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
        if !self.args.is_object() {
            return Err(CoreError::Invalid);
        }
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
        if self.receipt.trim().is_empty() {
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
    pub response: CommandReply,
    pub refs: Vec<Value>,
}
fn reference(book: &Book, doc: &str) -> Result<Value> {
    let p = book
        .pages
        .iter()
        .find(|p| p.id == doc)
        .ok_or(CoreError::Forbidden)?;
    // Preserve the stamp format of previous write receipts. Reads never
    // use a cached reply, so a book-wide reference is no longer accepted.
    let page = json!([
        p.id,
        p.version,
        p.slug,
        p.title,
        p.summary,
        p.access_level,
        p.updated_at
    ]);
    let stamp = hash(
        &json!([
            book.id,
            book.scope,
            book.bot_id,
            book.title,
            book.slug,
            book.legacy,
            page
        ])
        .to_string(),
    );
    Ok(json!({"book":book.id,"doc":doc,"stamp":stamp}))
}
impl Recorded {
    pub(super) fn capture(book: &Book, response: CommandReply) -> Result<Self> {
        let data = &response.data;
        let p = data.get("page").unwrap_or(&data["indexPage"]);
        if book.scope != "workspace" || p["bookId"] != book.id {
            return Err(CoreError::Forbidden);
        }
        let mut targets = BTreeSet::from([string(&p["id"])]);
        for link in array(&p["outLinks"]).iter().chain(array(&p["backLinks"])) {
            targets.insert(string(&link["documentId"]));
        }
        let mut refs = Vec::with_capacity(targets.len());
        for doc in targets {
            refs.push(reference(book, doc)?);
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

async fn cached(tx: &mut PgRead, svc: &Services, key: &Key) -> Result<CommandReply> {
    let mut saved = tx
        .library_command_result(&key.receipt, &key.request, &svc.cipher)
        .await?
        .ok_or(CoreError::NotFound)?;
    let old = Recorded {
        response: serde_json::from_value(saved["response"].take())
            .map_err(|_| CoreError::Internal)?,
        refs: saved["refs"]
            .as_array_mut()
            .map(std::mem::take)
            .filter(|v| !v.is_empty())
            .ok_or(CoreError::Forbidden)?,
    };
    let headers = svc.reader.catalog(tx).await?;
    let current = tx.library_inventory(headers, &svc.cipher).await?;
    old.verify(&current.books)?;
    Ok(old.response)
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
    ) -> Result<CommandReply> {
        let command = req.command(ctx)?;
        let svc = state.service::<Services>()?;
        if read_only(command) {
            return cli::query(state, &svc, ctx, command, req.args).await;
        }
        let key = req.key(ctx, command)?;
        let mut tx = state.store()?.read(ctx).await?;
        cached(&mut tx, &svc, &key).await
    }
    pub async fn execute<'a>(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: impl Into<Option<&'a WriteFence>>,
        req: CommandRequest<'_>,
    ) -> Result<CommandReply> {
        match self.run(state, ctx, fence.into(), req).await {
            Err(e @ CoreError::Legacy { .. }) => Ok(CommandReply {
                ok: false,
                // The generic HTTP filter treats the literal <md路径> in
                // static CLI usage text as HTML. Never bypass it for input.
                error: Some(match &e {
                    CoreError::Legacy { message, .. } if message.starts_with("用法: nex kb ") => {
                        message.to_string()
                    }
                    _ => e.public().message,
                }),
                text: None,
                data: Value::Null,
            }),
            result => result,
        }
    }
    async fn run(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: Option<&WriteFence>,
        req: CommandRequest<'_>,
    ) -> Result<CommandReply> {
        let command = req.command(ctx)?;
        let svc = state.service::<Services>()?;
        if read_only(command) {
            return cli::query(state, &svc, ctx, command, req.args).await;
        }
        let key = req.key(ctx, command)?;
        let fence = fence.ok_or(CoreError::StaleFence)?;
        let mut tx = state.store()?.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        if let Some(prior) = req
            .acceptance
            .cli_accept_command(&mut tx, req.receipt)
            .await?
        {
            // Release the writer, including its workflow lock, before replay.
            drop(tx);
            return self
                .replay(
                    state,
                    ctx,
                    CommandRequest {
                        receipt: &prior,
                        ..req
                    },
                )
                .await;
        }
        tx.library_lock().await?;
        let at = now(state)?;
        let record = cli::mutate(
            &mut tx,
            &svc,
            req.session,
            command,
            req.args,
            req.approved,
            at,
        )
        .await?;
        let payload = (command != "delete").then(|| {
            json!({
                "request":key.request, "receipt":key.receipt,
                "response":record.response, "refs":record.refs
            })
        });
        tx.library_command_save(
            &key.receipt,
            &key.request,
            payload.as_ref(),
            &svc.cipher,
            at,
        )
        .await?;
        tx.commit().await?;
        if command != "delete" && (req.args["syncEmbed"] == true || req.args["sync"] == true) {
            let data = &record.response.data;
            let id = string(&data.get("page").unwrap_or(&data["indexPage"])["id"]);
            let _ = worker::sync_page(state, &svc, ctx, fence, id).await;
            // Authorization may have changed while the embedder ran.
            return self.replay(state, ctx, req).await;
        }
        Ok(record.response)
    }
}
