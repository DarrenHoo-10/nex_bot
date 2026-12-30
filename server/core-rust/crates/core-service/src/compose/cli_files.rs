//! D25 media uses the workspace upload namespace and configured public origin.
use super::{WorkspaceAuth, domains};
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        identity::{CallbackRoute, CallbackSink},
        sync_push::Pending,
    },
    legacy_digest::hash,
    ports::Call,
};
use domains::{
    attachments::{
        self,
        oss::{ImageTickets, Oss},
    },
    cli_sessions::{Files, Resources},
};
use serde_json::Value;
use std::{future::Future, sync::Arc};
use uuid::Uuid;

struct Directory {
    auth: Arc<WorkspaceAuth>,
    storage: Arc<attachments::Files>,
    origin: String,
    prefix: String,
}

pub(super) fn files(
    auth: Arc<WorkspaceAuth>,
    storage: Arc<attachments::Files>,
    origin: String,
    workspace: String,
    tickets: Arc<ImageTickets>,
) -> Files {
    Files::with_tickets(
        Arc::new(Directory {
            auth,
            storage,
            origin,
            prefix: format!("nexbot/attachments/v1/{}/", hash(&workspace)),
        }),
        tickets,
    )
}

impl Directory {
    fn objects(&self) -> Result<&Oss> {
        self.storage
            .objects
            .as_ref()
            .ok_or(CoreError::MissingService)
    }

    async fn update(
        &self,
        ctx: &WorkspaceContext,
        kind: &str,
        digest: String,
        expires: i64,
        call: &Call,
    ) -> Result<()> {
        call.check()?;
        if ctx.wid() != self.auth.wid || ctx.cut_epoch() != self.auth.epoch {
            return Err(CoreError::Forbidden);
        }
        let fence = ctx.claim(&self.auth.store, call).await?;
        self.auth.store.validate(ctx, &fence).await?;
        let route = CallbackRoute {
            principal: format!("{kind}:{digest}"),
            kind: kind.to_owned(),
            digest,
            expires,
            version: if expires == 0 { i64::MAX } else { expires },
        };
        self.auth
            .publish(ctx.wid(), ctx.cut_epoch(), &route, call)
            .await?;
        self.auth.store.validate(ctx, &fence).await
    }
}

async fn bounded<T>(call: &Call, f: impl Future<Output = Result<T>>) -> Result<T> {
    call.check()?;
    tokio::select! {
        biased;
        _=call.cancel.cancelled()=>Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline)=>Err(CoreError::Timeout),
        result=f=>result,
    }
}

impl Resources for Directory {
    fn register<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        kind: &'static str,
        digest: String,
        expires: i64,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if !matches!(kind, "site" | "cli_image") || expires <= 0 {
                return Err(CoreError::Invalid);
            }
            bounded(call, self.update(ctx, kind, digest, expires, call)).await
        })
    }

    fn revoke_image<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        digest: String,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(bounded(
            call,
            self.update(ctx, "cli_image", digest, 0, call),
        ))
    }

    fn origin(&self, device: &str) -> Result<String> {
        if device.is_empty() {
            return Err(CoreError::Invalid);
        }
        Ok(self.origin.clone())
    }

    fn object(&self, id: &str) -> Result<String> {
        let file = Uuid::parse_str(id).map_err(|_| CoreError::Invalid)?;
        if file.is_nil() || file.to_string() != id {
            return Err(CoreError::Invalid);
        }
        match self.storage.objects.as_ref() {
            Some(oss) => oss.key(id),
            // prepare asks for the object name before negotiating direct upload.
            None => Ok(format!("{}{id}.enc", self.prefix)),
        }
    }

    fn archived_image_object(&self, id: &str) -> Result<String> {
        self.objects()?
            .key(&core_store::domains::attachments::ObjectOwner::Cli.object_id(id))
    }

    fn signed_get(&self, object: &str) -> Result<Option<String>> {
        self.storage
            .objects
            .as_ref()
            .map(|oss| oss.signed_get(object))
            .transpose()
    }

    fn form(&self, object: &str, size: usize, expires: i64) -> Result<Option<(String, Value)>> {
        self.storage
            .objects
            .as_ref()
            .map(|oss| Ok((oss.public_origin(), oss.form(object, size, expires)?)))
            .transpose()
    }

    fn prefix<'a>(
        &'a self,
        object: &'a str,
        size: usize,
        length: usize,
        call: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async move {
            let oss = self.objects()?;
            oss.validate(object)?;
            bounded(call, oss.prefix(object, length, size)).await
        })
    }

    fn get<'a>(
        &'a self,
        object: &'a str,
        size: usize,
        etag: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async move {
            let oss = self.objects()?;
            oss.validate(object)?;
            let (data, tag) = match etag {
                Some(tag) => (
                    bounded(call, oss.read_version(object, size, tag)).await?,
                    tag.to_owned(),
                ),
                // Legacy ciphertext is additionally checked by D25 against its saved digest.
                None => (
                    bounded(call, oss.get_limited(object, size))
                        .await?
                        .ok_or(CoreError::NotFound)?
                        .into_bytes(),
                    String::new(),
                ),
            };
            if data.len() != size {
                return Err(CoreError::Conflict);
            }
            Ok((data, tag))
        })
    }
}
