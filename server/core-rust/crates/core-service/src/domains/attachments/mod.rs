mod media;
mod objects;
pub mod oss;
mod preview;
mod syntax;
use crate::http::{
    ApiError, AppState, LegacyJson, LegacyPath, LegacyQuery, Required, Route, Timeout, jobs, legacy,
};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Uri},
    response::Response,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        attachments::*,
        sync_push::{error, now_ms, session},
    },
    legacy_crypto::WorkspaceCipher,
    legacy_digest::hash,
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::attachments::*,
    postgres::{PgRead, PgWrite},
};
use core_wire::{
    domains::attachments::{Annotation, ArchiveResult, Query},
    public::LegacyResponse,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub const ROUTES: &[Route] = &[
    Route::new("/api/attachments", Timeout::Upload, || post(save)).body_limit(36_000_000),
    Route::new("/api/attachments/archive", Timeout::Upload, || post(save)).body_limit(8_390_656),
    Route::new("/api/attachments/{id}", Timeout::Long, || {
        get(media::download)
    }),
    Route::new("/api/preview", Timeout::Long, || get(preview::inspect)),
    Route::new("/api/preview/raw", Timeout::Long, || get(preview::raw)),
    Route::new("/api/preview/annotations", Timeout::Long, || {
        post(preview::annotate)
    }),
    Route::new("/api/preview/annotations/delete", Timeout::Long, || {
        post(preview::annotate)
    }),
];
fn unavailable(dependency: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 503,
        message: format!("D14 {dependency} 服务不可用").into(),
        code: Some("domain_unavailable"),
    }
}
pub struct Files {
    pub key: WorkspaceCipher,
    pub objects: Option<oss::Oss>,
    pub root: Option<PathBuf>,
    pub auth: Arc<dyn Authorization>,
    pub references: Arc<dyn References<PgRead, PgWrite>>,
}
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "attachments.archive",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| Box::pin(objects::sweep(run)),
    },
    jobs::Job {
        name: "attachments.objects",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| Box::pin(objects::drain(run)),
    },
];

type Reply = std::result::Result<Response, ApiError>;
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn save(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    uri: Uri,
    body: LegacyJson<Value>,
) -> Reply {
    let id = session(&ctx)?;
    let files = app.service::<Files>()?;
    let chunked = uri.path().ends_with("/archive");
    let source = files.clone();
    let input = tokio::task::spawn_blocking(move || {
        if chunked {
            archive(&body.value, &source.key)
        } else {
            upload(&body.value, &source.key).map(Archive::Part)
        }
    })
    .await
    .map_err(|_| CoreError::Internal)??;
    files.auth.recheck(&ctx, &call).await?;
    let mut tx = app.store()?.write(&ctx, &fence).await?;
    tx.lock_workflow().await?;
    let bot = match &input {
        Archive::Cancel(_, bot) => bot,
        Archive::Part(data) => &data.file.bot_id,
    };
    tx.check_selected_bot(bot).await?;
    let result = match input {
        Archive::Cancel(upload, bot) => {
            tx.cancel_archive(&upload, &bot, id).await?;
            ArchiveResult::Cancelled { cancelled: true }
        }
        Archive::Part(data) => {
            let key = files
                .objects
                .as_ref()
                .map(|o| o.key(&data.file.id))
                .transpose()?;

            if data.part.as_ref().is_none_or(|p| p.index == 0)
                && objects::sweep_page(&mut tx, &files, now_ms(), None).await?
            {
                tx.notify_on_commit("attachments.archive");
            }
            let cli = files.references.cli_bytes(&mut tx).await?;
            tx.save_attachment(data, id, cli, key.as_deref()).await?
        }
    };
    tx.commit().await?;
    if let ArchiveResult::Complete { attachment } = &result
        && let Some(oss) = &files.objects
    {
        objects::persist(&app, &ctx, &fence, &files, oss, &attachment.id).await?;
    }
    files.auth.recheck(&ctx, &call).await?;
    Ok(ok(if chunked {
        json!(result)
    } else if let ArchiveResult::Complete { attachment } = result {
        json!(attachment)
    } else {
        return Err(CoreError::Internal.into());
    }))
}
fn denied() -> CoreError {
    bad("附件不存在或不可访问")
}
impl Files {
    pub(crate) async fn authorize(
        &self,
        tx: &mut PgRead,
        id: &str,
        bot: Option<&str>,
    ) -> Result<Record> {
        let row = tx.attachment(id).await?.ok_or_else(denied)?;
        if !self.references.visible(tx, &row, bot).await? {
            return Err(denied());
        }
        Ok(row)
    }
    /// Read and verify one encrypted attachment object from remote OSS storage.
    /// Matches legacy `ChatFiles.readObject(fileId, key, digest)`: checks workspace-scoped
    /// key binding, downloads outside any DB transaction, and verifies SHA-256 digest.
    pub async fn read_object(&self, id: &str, key: &str, digest: &str) -> Result<String> {
        let oss = self.objects.as_ref().ok_or_else(|| unavailable("OSS"))?;
        if key != oss.key(id)? {
            return Err(denied());
        }
        let value = oss.get(key).await?.ok_or(bad("附件存储不可用"))?;
        if hash(&value) != digest {
            return Err(bad("附件完整性校验失败"));
        }
        Ok(value)
    }

    /// Read and decrypt a `Blob::Local` or `Blob::Remote` attachment into raw bytes,
    /// enforcing `max_bytes` and optional exact `expected_size`. Never call inside a
    /// DB transaction when `blob` is `Blob::Remote`.
    pub async fn read_blob(
        &self,
        id: &str,
        blob: Blob,
        max_bytes: usize,
        expected_size: Option<i64>,
    ) -> Result<Vec<u8>> {
        let chunks = match blob {
            Blob::Local(parts) => parts,
            Blob::Remote { key, digest } => vec![self.read_object(id, &key, &digest).await?],
        };
        let max_b64 = (max_bytes as u128)
            .saturating_div(3)
            .saturating_add(2)
            .saturating_mul(4);
        let mut out = Vec::new();
        for chunk in chunks {
            let plain = self.key.decrypt(&chunk)?;
            if (plain.len() as u128) > max_b64 {
                return Err(CoreError::TooLarge);
            }
            STANDARD
                .decode_vec(plain.as_bytes(), &mut out)
                .map_err(|_| CoreError::Internal)?;
            if out.len() > max_bytes {
                return Err(CoreError::TooLarge);
            }
        }
        if let Some(size) = expected_size
            && out.len() as i64 != size
        {
            return Err(bad("附件完整性校验失败"));
        }
        Ok(out)
    }

    /// Read and decrypt a `Blob::Local` or `Blob::Remote` attachment into its
    /// standard base64 payload (used by `user.avatar` and `sticker.save`).
    pub async fn read_blob_base64(
        &self,
        id: &str,
        blob: Blob,
        max_bytes: usize,
        expected_size: Option<i64>,
    ) -> Result<String> {
        let bytes = self.read_blob(id, blob, max_bytes, expected_size).await?;
        Ok(STANDARD.encode(bytes))
    }

    pub async fn bytes(&self, blob: Blob, row: &Record) -> Result<Vec<u8>> {
        self.read_blob(&row.file.id, blob, usize::MAX, Some(row.file.size))
            .await
    }
}
#[cfg(test)]
pub(crate) mod tests;
