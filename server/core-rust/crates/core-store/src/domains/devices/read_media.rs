//! D04/D08/D14/D07 publication for succeeded `device.read` image/video receipts.
//!
//! Runs strictly on already-masked payloads (`DeviceMasks::prepare_value`),
//! re-verifying original task, bot, conversation, workspace, session, local
//! `'shared'` read grant, cancellation, and idempotency inside the workflow
//! lock before writing any attachment or chat message. Any attachment failure
//! rolls back only its SQL savepoint so DCP receipt settlement never fails or
//! triggers command resend. Raw video base64 is always stripped from
//! `app.tool_calls.result_json`.
use super::*;
use crate::domains::conversations::Publication;
use core_domain::domains::attachments::Upload;
use core_wire::domains::attachments::File;

/// Verified original execution scope for a live `device.read` tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceReadTarget {
    pub task_id: String,
    pub bot_id: String,
    pub conversation_id: String,
    pub session_id: String,
    pub run_generation: i64,
}

/// Preflight classification of an unsettled DCP receipt before CPU masking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceReadContext {
    /// Not an unsettled `device.read` receipt (e.g. `device.computer`,
    /// `device.phone`, `device.exec`, `device.list`, `device.info`, failed,
    /// or already settled).
    NotDeviceRead,
    /// Unsettled `device.read` receipt for this device and argument hash.
    /// `publish` is `Some` only when the original task/bot/conversation/session
    /// and local `'shared'` read grant are currently eligible to display media.
    DeviceRead { publish: Option<DeviceReadTarget> },
}

/// D14-encrypted upload prepared off-thread from an already-masked `device.read`
/// image or video payload.
#[derive(Clone, Debug)]
pub struct PreparedUpload {
    pub file: File,
    pub ciphertext: String,
    pub label: String,
    pub object_key: Option<String>,
}

/// Off-thread prepared publication & video-stripping plan attached to a
/// `PreparedDeviceResult`.
#[derive(Clone, Debug)]
pub struct PreparedReadMedia {
    /// True when the masked result is a video payload (`!has_image && has_video`)
    /// eligible to report `{ attachmentId, url, published: true }` upon publish.
    pub is_video: bool,
    /// Replacement tool result object with raw `videos` bytes stripped.
    /// Present whenever the masked `device.read` object contained a `videos` key.
    pub stripped: Option<Value>,
    /// Validated & encrypted attachment ready for D14/D07 persistence.
    pub upload: Option<PreparedUpload>,
}

impl<M: Send> PgTx<M> {
    /// Classifies whether `(link, proof)` refers to an unsettled `device.read`
    /// call and, if so, whether its original task/conversation/bot/workspace/grant
    /// are currently eligible to publish media into chat.
    pub async fn device_read_media_context(
        &mut self,
        link: &Link,
        proof: &ReceiptProof<'_>,
        fence_epoch: Option<u64>,
    ) -> Result<DeviceReadContext> {
        if proof.failed || link.phone || link.device != proof.device {
            return Ok(DeviceReadContext::NotDeviceRead);
        }
        let w = self.context().wid();
        let is_read: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.tool_calls c
                JOIN app.device_calls d ON (d.wid, d.id) = (c.wid, c.id)
                JOIN app.device_dispatch p ON (p.wid, p.id) = (c.wid, c.id)
                WHERE c.wid = $1
                  AND c.id = $2
                  AND c.tool_name = 'device.read'
                  AND c.target_kind = 'device'
                  AND c.target_id = $3
                  AND c.argument_hash = $4
                  AND c.retention_stage = 0
                  AND c.workspace_id = 'personal'
                  AND c.owner_user_id = 'local-owner'
                  AND d.device_id = c.target_id
                  AND d.received_at IS NULL
                  AND d.status IN ('delivered', 'running', 'unknown')
                  AND d.workspace_id = c.workspace_id
                  AND d.owner_user_id = c.owner_user_id
                  AND d.bot_id = c.bot_id
                  AND p.tool = 'device.read'
                  AND p.device_id = c.target_id
                  AND p.argument_hash = c.argument_hash
                  AND p.task_id = c.task_id
                  AND p.conversation_id = c.conversation_id
            )",
        )
        .bind(w)
        .bind(proof.id)
        .bind(proof.device)
        .bind(proof.digest)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !is_read {
            return Ok(DeviceReadContext::NotDeviceRead);
        }
        let publish = self
            .eligible_device_read_target(link, proof, fence_epoch)
            .await?;
        Ok(DeviceReadContext::DeviceRead { publish })
    }

    async fn eligible_device_read_target(
        &mut self,
        link: &Link,
        proof: &ReceiptProof<'_>,
        fence_epoch: Option<u64>,
    ) -> Result<Option<DeviceReadTarget>> {
        if proof.failed || link.phone || link.device != proof.device {
            return Ok(None);
        }
        let epoch: Option<i64> = fence_epoch
            .map(i64::try_from)
            .transpose()
            .map_err(|_| CoreError::Invalid)?;
        let w = self.context().wid();
        let at = now_ms();
        let row: Option<(String, String, String, String, i64)> = sqlx::query_as(
            "SELECT c.task_id, c.bot_id, c.conversation_id, t.authorized_session_id, t.run_generation
             FROM app.tool_calls c
             JOIN app.device_calls d ON (d.wid, d.id) = (c.wid, c.id)
             JOIN app.device_dispatch p ON (p.wid, p.id) = (c.wid, c.id)
             JOIN app.tasks t ON (t.wid, t.id, t.bot_id, t.conversation_id, t.workspace_id, t.owner_user_id)
                 = (c.wid, c.task_id, c.bot_id, c.conversation_id, c.workspace_id, c.owner_user_id)
             JOIN app.bots b ON (b.wid, b.id, b.workspace_id, b.owner_user_id)
                 = (t.wid, t.bot_id, t.workspace_id, t.owner_user_id)
             JOIN app.conversations v ON (v.wid, v.id, v.bot_id, v.workspace_id, v.owner_user_id)
                 = (t.wid, t.conversation_id, t.bot_id, t.workspace_id, t.owner_user_id)
             JOIN app.users u ON (u.wid, u.id) = (t.wid, t.owner_user_id)
             JOIN app.memberships m ON (m.wid, m.workspace_id, m.user_id)
                 = (t.wid, t.workspace_id, t.owner_user_id)
             JOIN app.devices dev ON (dev.wid, dev.id, dev.workspace_id, dev.owner_user_id)
                 = (c.wid, c.target_id, c.workspace_id, c.owner_user_id)
             JOIN app.device_local_grants g ON (g.wid, g.device_id, g.workspace_id, g.owner_user_id)
                 = (dev.wid, dev.id, dev.workspace_id, dev.owner_user_id)
             WHERE c.wid = $1
               AND c.id = $2
               AND c.tool_name = 'device.read'
               AND c.target_kind = 'device'
               AND c.target_id = $3
               AND c.argument_hash = $4
               AND c.retention_stage = 0
               AND c.workspace_id = 'personal'
               AND c.owner_user_id = 'local-owner'
               AND c.status IN ('executing', 'unknown')
               AND d.device_id = c.target_id
               AND d.received_at IS NULL
               AND d.status IN ('delivered', 'running', 'unknown')
               AND d.workspace_id = c.workspace_id
               AND d.owner_user_id = c.owner_user_id
               AND d.bot_id = c.bot_id
               AND p.tool = 'device.read'
               AND p.device_id = c.target_id
               AND p.argument_hash = c.argument_hash
               AND p.task_id = c.task_id
               AND p.conversation_id = c.conversation_id
               AND t.ended_at IS NULL
               AND btrim(coalesce(t.authorized_session_id, '')) <> ''
               AND b.status = 'active'
               AND v.status = 'open'
               AND u.status = 'active'
               AND m.status = 'active'
               AND dev.status = 'bound'
               AND dev.platform <> 'android'
               AND g.local_grant_id = 'shared'
               AND g.status = 'active'
               AND g.scope_json::jsonb->>'read' = 'true'
               AND coalesce(g.scope_json::jsonb->>'phone', 'false') <> 'true'
               AND NOT EXISTS(
                   SELECT FROM app.external_bots e WHERE (e.wid, e.bot_id) = (b.wid, b.id)
               )
               AND NOT EXISTS(
                   SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (t.wid, t.id)
               )
               AND NOT EXISTS(
                   SELECT FROM app.chat_erase_batch e
                   WHERE e.wid = t.wid
                     AND ((e.kind = 'task' AND t.id = ANY(e.ids))
                       OR (e.kind = 'closed' AND t.conversation_id = ANY(e.ids)))
               )
               AND NOT EXISTS(
                   SELECT FROM app.outbox o
                   WHERE o.wid = c.wid
                     AND o.kind = 'device.cancel'
                     AND o.payload_ref = c.id
                     AND o.state <> 'cancelled'
               )
               AND NOT EXISTS(
                   SELECT FROM app.user_sessions s
                   WHERE (s.wid, s.id) = (t.wid, t.authorized_session_id)
                     AND (s.revoked_at IS NOT NULL
                       OR s.expires_at <= $5
                       OR s.workspace_id <> 'personal'
                       OR s.user_id <> 'local-owner')
               )
               AND (
                   (c.status = 'executing'
                    AND t.status = 'running'
                    AND EXISTS(
                        SELECT FROM app.outbox o
                        JOIN app.run_lease l ON (l.wid, l.task_id, l.generation, l.conversation_id, l.runtime_id, l.run_id)
                            = (c.wid, t.id, t.run_generation, c.conversation_id, c.runtime_session_id, c.delivery_run)
                        WHERE o.wid = c.wid
                          AND o.effect_key = c.effect_key
                          AND o.payload_ref = c.id
                          AND o.kind = 'tools'
                          AND o.state = 'sending'
                          AND ($6::bigint IS NULL OR o.claim_epoch = $6)
                          AND l.owner_epoch = o.claim_epoch
                          AND l.deadline_ms > $5
                    ))
                   OR (c.status = 'unknown'
                       AND t.status IN ('running', 'awaiting_approval', 'queued', 'needs_reconciliation'))
               )",
        )
        .bind(w)
        .bind(proof.id)
        .bind(proof.device)
        .bind(proof.digest)
        .bind(at)
        .bind(epoch)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(
            |(task_id, bot_id, conversation_id, session_id, run_generation)| DeviceReadTarget {
                task_id,
                bot_id,
                conversation_id,
                session_id,
                run_generation,
            },
        ))
    }
}

impl PgWrite {
    /// Persists a D14 attachment, publishes an idempotent `image:<callId>`
    /// assistant message into the original task's conversation, and binds
    /// `chat_attachments.message_id`, all inside a SQL savepoint so any
    /// attachment/quota/business error rolls back cleanly without aborting
    /// DCP receipt settlement or triggering a resend.
    pub(super) async fn publish_device_read_media(
        &mut self,
        link: &Link,
        proof: &ReceiptProof<'_>,
        media: &PreparedReadMedia,
    ) -> Result<Option<String>> {
        if proof.failed {
            return Ok(None);
        }
        self.begin_item().await?;
        let attempt = async {
            let Some(target) = self
                .eligible_device_read_target(link, proof, Some(self.fence().epoch()))
                .await?
            else {
                return Ok(None);
            };
            if let Some(existing) = self
                .image_call_attachment(&target.bot_id, proof.id)
                .await?
            {
                return Ok(Some(existing));
            }
            let source = format!("image:{}", proof.id);
            let existing_message: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.message WHERE wid = $1 AND bot_id = $2 AND source_key = $3)",
            )
            .bind(self.context().wid())
            .bind(&target.bot_id)
            .bind(&source)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if existing_message {
                return Ok(None);
            }
            let Some(prepared) = &media.upload else {
                return Ok(None);
            };
            if prepared.file.bot_id != target.bot_id {
                return Err(CoreError::Forbidden);
            }
            let cli = self.cli_bytes().await?;
            let id = prepared.file.id.clone();
            let upload = Upload {
                file: prepared.file.clone(),
                ciphertext: prepared.ciphertext.clone(),
                part: None,
            };
            self.save_attachment(
                upload,
                &target.session_id,
                cli,
                prepared.object_key.as_deref(),
            )
            .await?;
            if prepared.object_key.is_some() {
                self.notify_on_commit("attachments.objects");
            }
            let url = format!("/api/attachments/{id}");
            let content = format!("![{}]({url})", prepared.label);
            let message_id = self
                .publish_chat_at(
                    Publication {
                        bot: &target.bot_id,
                        role: "assistant",
                        kind: "message",
                        content: &content,
                        source: &source,
                        task: Some(&target.task_id),
                        conversation: Some(&target.conversation_id),
                        sender: None,
                    },
                    target.run_generation,
                )
                .await?;
            self.bind_attachments(
                std::slice::from_ref(&id),
                &target.bot_id,
                &target.session_id,
                &message_id,
            )
            .await?;
            Ok(Some(id))
        }
        .await;
        match self.end_item(attempt).await? {
            Ok(published) => Ok(published),
            Err(
                e @ (CoreError::StaleFence
                | CoreError::Busy
                | CoreError::Timeout
                | CoreError::Internal),
            ) => Err(e),
            Err(_) => Ok(None),
        }
    }
}

/// Computes the final settled `(json, digest)` override for a `device.read`
/// media receipt.
/// - Images without a `videos` field return `Ok(None)` so the original masked
///   `PreparedDeviceResult` (including valid `images`) is preserved verbatim.
/// - Videos always strip raw `videos` base64 and only attach `attachmentId`,
///   `url`, and `published: true` when attachment + chat publication actually
///   succeeded (`published_id.is_some()`).
pub fn finalize_device_read_json(
    media: &PreparedReadMedia,
    published_id: Option<&str>,
) -> Result<Option<(String, String)>> {
    let Some(stripped) = &media.stripped else {
        return Ok(None);
    };
    let mut out = stripped.clone();
    if media.is_video
        && let Some(id) = published_id
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("attachmentId".into(), json!(id));
        obj.insert("url".into(), json!(format!("/api/attachments/{id}")));
        obj.insert("published".into(), json!(true));
    }
    let encoded = masked_device_json(&out)?;
    let digest = hash(&encoded);
    Ok(Some((encoded, digest)))
}
