//! The dispatcher supplies a verified device session and a receipt. The raw
//! argument object never supplies authority, an approval or an idempotency key.
use super::*;
use crate::domains::cli_environment::dcp;
pub(super) use calls::Preview;
use core_domain::{
    domains::cli_environment::{Pending, calls, parse_key},
    legacy_digest::canonical,
    ports::Call,
};
use std::{
    collections::{BTreeSet, hash_map::Entry},
    sync::Arc,
};

/// Install after library Services, before attaching the D24 router to AppState.
pub fn register_commands(state: &AppState, router: &mut dcp::Router) -> Result<()> {
    if state.optional_service::<AwaitingMemory>().is_none() {
        state.service::<Services>()?;
    }
    let Entry::Vacant(slot) = router.providers.entry(calls::Family::Kb) else {
        return Err(CoreError::Conflict);
    };
    slot.insert(Arc::new(KbCommands(state.clone())));
    Ok(())
}

struct KbCommands(AppState);
pub(super) struct Commands;

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct CommandReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<CommandReply> for calls::Reply {
    fn from(reply: CommandReply) -> Self {
        Self {
            text: reply.text,
            data: (!reply.data.is_null()).then_some(reply.data),
            error: reply.error,
            undelivered: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Approval<'a> {
    pub id: &'a str,
    pub version: i64,
    pub snapshot: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub(super) enum Binding<'a> {
    D24 {
        request: &'a calls::Request<'a>,
        live: &'a calls::Live,
        call: &'a Call,
    },
    #[cfg(test)]
    Fixture {
        event: Option<&'a str>,
        prior: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
pub(super) struct CommandRequest<'a> {
    pub command: calls::Command,
    pub session: &'a str,
    pub args: &'a Value,
    pub binding: Binding<'a>,
    pub receipt: &'a str,
    pub approved: Option<Approval<'a>>,
    pub scope_error: Option<&'static str>,
}

struct Key {
    receipt: String,
    request: String,
}
impl<'a> CommandRequest<'a> {
    fn bind(
        ctx: &WorkspaceContext,
        live: &'a calls::Live,
        req: &'a calls::Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Result<Self> {
        call.check()?;
        let (device, _, _) = parse_key(&req.key)?;
        if !matches!(ctx.principal(), Principal::Device(id) if id == device)
            && !matches!(ctx.principal(), Principal::Job(_))
        {
            return Err(CoreError::Forbidden);
        }
        if req.command.family() != calls::Family::Kb
            || !req.allowed()
            || !live.allows(&req.key, live.socket)
        {
            return Err(CoreError::Forbidden);
        }
        Ok(Self {
            command: req.command,
            session: &req.key,
            args: req.args,
            binding: Binding::D24 {
                request: req,
                live,
                call,
            },
            receipt,
            approved: req.approved().map(|(id, version)| Approval {
                id,
                version,
                snapshot: req.approved_snapshot(),
            }),
            scope_error: req.scope_error(live),
        })
    }

    fn command(&self) -> Result<&'static str> {
        if let Some(message) = self.scope_error {
            return Err(error(403, message));
        }
        let op = self.command.wire_name();
        cli::validate(op, self.args)?;
        Ok(op)
    }

    fn device<'b>(&'b self, ctx: &'b WorkspaceContext) -> Result<&'b str> {
        match ctx.principal() {
            Principal::Device(device) => Ok(device),
            Principal::Job(_) => Ok(parse_key(self.session)?.0),
            _ => Err(CoreError::Forbidden),
        }
    }

    fn check(&self) -> Result<()> {
        match self.binding {
            Binding::D24 { call, .. } => call.check(),
            #[cfg(test)]
            Binding::Fixture { .. } => Ok(()),
        }
    }

    async fn accept(&self, ctx: &WorkspaceContext, tx: &mut PgWrite) -> Result<Option<String>> {
        match self.binding {
            Binding::D24 {
                request,
                live,
                call,
            } => {
                let prior = tx.cli_accept_command(request, self.receipt).await?;
                call.check()?;
                tx.cli_environment_link(self.device(ctx)?, live.socket)
                    .await?;
                Ok(prior)
            }
            #[cfg(test)]
            Binding::Fixture { event, prior } => {
                super::tests::accept_fixture(tx, self.receipt, event, prior).await
            }
        }
    }

    fn key(&self, ctx: &WorkspaceContext, command: &str) -> Result<Key> {
        let device = self.device(ctx)?;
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
        if req.command()? != "delete" {
            return Err(CoreError::Invalid);
        }
        let svc = Services::resolve(state)?;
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
        let command = req.command()?;
        let svc = Services::resolve(state)?;
        if req.command.read_only() {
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
        let command = req.command()?;
        let svc = Services::resolve(state)?;
        if req.command.read_only() {
            return cli::query(state, &svc, ctx, command, req.args).await;
        }
        let key = req.key(ctx, command)?;
        let fence = fence.ok_or(CoreError::StaleFence)?;
        let mut tx = state.store()?.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        if let Some(prior) = req.accept(ctx, &mut tx).await? {
            // Release the writer, including its workflow lock, before replay.
            drop(tx);
            // A concurrent D24 deletion may have won the receipt while
            // this request waited for the workflow lock.
            if command == "delete" && matches!(req.binding, Binding::D24 { .. }) {
                return Ok(CommandReply {
                    ok: true,
                    text: Some("已完成".into()),
                    data: Value::Null,
                    error: None,
                });
            }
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
        req.check()?;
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
        req.check()?;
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

impl calls::Commands for KbCommands {
    fn preview<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a calls::Live,
        req: &'a calls::Request<'_>,
        call: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async move {
            let bound = CommandRequest::bind(ctx, live, req, "", call)?;
            Commands.preview(&self.0, ctx, bound).await
        })
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a calls::Live,
        req: &'a calls::Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, calls::Reply> {
        Box::pin(async move {
            let bound = CommandRequest::bind(ctx, live, req, receipt, call)?;
            let fence = if req.command.read_only() {
                None
            } else {
                Some(ctx.claim(self.0.store()?, call).await?)
            };
            Commands
                .execute(&self.0, ctx, fence.as_ref(), bound)
                .await
                .map(Into::into)
        })
    }

    fn replay<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a calls::Live,
        req: &'a calls::Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, calls::Reply> {
        Box::pin(async move {
            let bound = CommandRequest::bind(ctx, live, req, receipt, call)?;
            Commands.replay(&self.0, ctx, bound).await.map(Into::into)
        })
    }
}
