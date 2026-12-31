use super::{Notice, PgTx, PgWrite, db_error};
use crate::{ReadTx, WriteTx, events::*};
use core_domain::{CoreError, Result, access::WorkspaceContext};

fn parts(key: &InputKey) -> Result<(&'static str, &str)> {
    let (scope, id) = match &key.scope {
        InputScope::Bot(id) => ("bot", id),
        InputScope::Conversation(id) => ("conversation", id),
    };
    if id.is_empty() || key.client_id.is_empty() {
        return Err(CoreError::Invalid);
    }
    Ok((scope, id))
}

fn cursor(n: i64) -> Result<Cursor> {
    Ok(Cursor(n.try_into().map_err(|_| CoreError::Internal)?))
}

impl<M: Send> ReadTx for PgTx<M> {
    fn context(&self) -> &WorkspaceContext {
        &self.context
    }
    async fn cursor(&mut self) -> Result<Cursor> {
        if self.edge {
            return Err(CoreError::Forbidden);
        }
        cursor(
            sqlx::query_scalar("SELECT cursor_value FROM app.sync_head WHERE wid=$1")
                .bind(self.context.wid())
                .fetch_one(&mut *self.sql)
                .await
                .map_err(db_error)?,
        )
    }
    async fn receipt(&mut self, key: &InputKey, hash: RequestHash) -> Result<Option<InputReceipt>> {
        let (kind, id) = parts(key)?;
        let row = sqlx::query_as::<_, (Vec<u8>, Option<String>, String, Option<String>)>(
            "SELECT request_hash,task_id,conversation_id,message_id FROM app.input_receipt
             WHERE wid=$1 AND scope=$2 AND scope_id=$3 AND client_id=$4",
        )
        .bind(self.context.wid())
        .bind(kind)
        .bind(id)
        .bind(&key.client_id)
        .fetch_optional(&mut *self.sql)
        .await
        .map_err(db_error)?;
        match row {
            Some((stored, _, _, _)) if stored != hash.bytes() => Err(CoreError::InputMismatch),
            Some((_, task_id, conversation_id, message_id)) => Ok(Some(InputReceipt {
                task_id,
                conversation_id,
                message_id,
            })),
            None => Ok(None),
        }
    }
    async fn effect_state(&mut self, key: &EffectKey) -> Result<Option<EffectState>> {
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM app.outbox WHERE wid=$1 AND effect_key=$2")
                .bind(self.context.wid())
                .bind(key.as_str())
                .fetch_optional(&mut *self.sql)
                .await
                .map_err(db_error)?;
        Ok(match state.as_deref() {
            Some("ready") => Some(EffectState::Ready),
            Some("claimed") => Some(EffectState::Claimed),
            Some("sending") => Some(EffectState::Sending),
            Some("sent") => Some(EffectState::Sent),
            Some("unknown") => Some(EffectState::Unknown),
            Some("failed") => Some(EffectState::Failed),
            Some("cancelled") => Some(EffectState::Cancelled),
            Some(_) => return Err(CoreError::Internal),
            None => None,
        })
    }
}

impl WriteTx for PgWrite {
    async fn reserve_input(&mut self, key: InputKey, hash: RequestHash) -> Result<ReceiptState> {
        let (kind, id) = parts(&key)?;
        if let Some(reserved) = self.mode.pending.get(&key) {
            return Err(if *reserved != hash {
                CoreError::InputMismatch
            } else {
                CoreError::Conflict
            });
        }
        // Serialize missing keys too. Collisions only introduce contention;
        // the full key and digest are checked again in a fresh statement snapshot.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1::uuid,$2::text,$3::text,$4::text)::text,0))")
            .bind(self.context.wid()).bind(kind).bind(id).bind(&key.client_id)
            .execute(&mut *self.sql).await.map_err(db_error)?;
        if let Some(receipt) = self.receipt(&key, hash).await? {
            return Ok(ReceiptState::Replay(receipt));
        }
        self.mode.pending.insert(key, hash);
        Ok(ReceiptState::Reserved)
    }
    async fn complete_input(&mut self, key: &InputKey, receipt: InputReceipt) -> Result<()> {
        let hash = self.mode.pending.get(key).ok_or(CoreError::Conflict)?;
        let (kind, id) = parts(key)?;
        sqlx::query("INSERT INTO app.input_receipt(wid,scope,scope_id,client_id,request_hash,task_id,conversation_id,message_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(self.context.wid()).bind(kind).bind(id).bind(&key.client_id).bind(hash.bytes().as_slice())
            .bind(receipt.task_id).bind(receipt.conversation_id).bind(receipt.message_id)
            .execute(&mut *self.sql).await.map_err(db_error)?;
        self.mode.pending.remove(key);
        Ok(())
    }
    async fn append_event(&mut self, change: Change) -> Result<()> {
        // This API promises an ordered receipt, even for an explicit "state".
        // Keep the flag in the same savepoint as the staged event.
        sqlx::query("SELECT app.emit($1,$2,$3),set_config('app.sync_explicit','1',true)")
            .bind(self.context.wid())
            .bind(change.kind)
            .bind(change.created_ms)
            .execute(&mut *self.sql)
            .await
            .map_err(db_error)?;
        Ok(())
    }
    async fn enqueue(&mut self, effect: Effect) -> Result<EffectKey> {
        if effect.wid != self.context.wid() {
            return Err(CoreError::Forbidden);
        }
        let key = effect.key;
        let inserted=sqlx::query("INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at)
            VALUES($1,$2,$3,$4,'ready',to_timestamp($5::bigint/1000.0)) ON CONFLICT(wid,effect_key) DO NOTHING")
            .bind(effect.wid).bind(key.as_str()).bind(&effect.kind).bind(&effect.payload_ref).bind(effect.due_ms)
            .execute(&mut *self.sql).await.map_err(db_error)?.rows_affected();
        if inserted == 1 {
            self.mode.effects.push(key.clone());
        } else {
            let (state, same): (String, bool) = sqlx::query_as(
                "SELECT state,kind=$3 AND payload_ref=$4 FROM app.outbox
                WHERE wid=$1 AND effect_key=$2 FOR UPDATE",
            )
            .bind(effect.wid)
            .bind(key.as_str())
            .bind(effect.kind)
            .bind(effect.payload_ref)
            .fetch_one(&mut *self.sql)
            .await
            .map_err(db_error)?;
            if state == "unknown" {
                return Err(CoreError::UnknownEffect);
            }
            if !same {
                return Err(CoreError::Conflict);
            }
        }
        Ok(key)
    }
    async fn commit(self) -> Result<Committed> {
        self.commit_with(db_error, true).await
    }
}

impl PgWrite {
    /// For callers that need this transaction's state event immediately.
    /// A replay or no-op still does not create an event.
    pub async fn commit_sync(self) -> Result<Committed> {
        self.commit_with(db_error, false).await
    }

    async fn finish_write(
        &mut self,
        batch: bool,
    ) -> Result<(Option<Cursor>, bool, Option<String>, Option<String>)> {
        let wid = self.context.wid();
        if self.edge {
            sqlx::query("SELECT control.check_writer($1)")
                .bind(wid)
                .execute(&mut *self.sql)
                .await
                .map_err(db_error)?;
            sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
                .execute(&mut *self.sql)
                .await
                .map_err(db_error)?;
            return Ok((None, false, None, None));
        }
        let (seq, queued, inbox, cli): (Option<i64>, bool, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT published,queued,nullif(current_setting('app.inbox_dirty',true),''),
                nullif(current_setting('app.cli_dirty',true),'') FROM control.finish_sync($1,$2)",
            )
            .bind(wid)
            .bind(batch)
            .fetch_one(&mut *self.sql)
            .await
            .map_err(db_error)?;
        Ok((seq.map(cursor).transpose()?, queued, inbox, cli))
    }

    // Only an idempotent registration may retry an ambiguous COMMIT.
    pub(super) async fn commit_with(
        mut self,
        commit_error: fn(sqlx::Error) -> CoreError,
        batch: bool,
    ) -> Result<Committed> {
        if self.mode.broken || !self.mode.items.is_empty() {
            return Err(CoreError::Internal);
        }
        if !self.mode.pending.is_empty() {
            return Err(CoreError::Conflict);
        }
        let wid = self.context.wid();
        // No further business DML after flushing the deferred events.
        let (cursor, queued, inbox, cli) = self.finish_write(batch).await.inspect_err(|error| {
            if *error == CoreError::StaleFence {
                self.mode.revoked.cancel();
            }
        })?;
        if self.mode.revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        for check in &self.mode.commit_checks {
            check()?;
        }
        if let Some(views) = &self.mode.views {
            views.begin(inbox.as_deref(), cli.as_deref());
        }
        // A cancelled/ambiguous COMMIT deliberately leaves the affected view
        // bypassed for this boot. Its eventual visibility is unknown.
        self.board_edits.committing();
        self.sql.commit().await.map_err(commit_error)?;
        self.boards.publish(self.board_edits);
        if let Some(views) = &self.mode.views {
            views.committed(inbox.is_some(), cli.is_some());
        }
        let has_effects = !self.mode.effects.is_empty();
        if queued {
            self.mode.sync_pending.send_replace(());
        }
        if let Some(seq) = cursor {
            // COMMIT acknowledgements can reach Rust out of order.
            self.mode.published.send_if_modified(|seen| {
                if seen.is_some_and(|old| old >= seq) {
                    return false;
                }
                *seen = Some(seq);
                true
            });
            self.mode.topics.insert(super::topics::STATE);
        } else {
            self.mode.topics.remove(super::topics::STATE);
        }
        let mut emitted_outbox = false;
        for topic in self.mode.topics {
            let notice = Notice { wid, topic, cursor };
            let _ = self.mode.notices.send(notice);
            if topic != super::topics::STATE {
                if topic == super::topics::OUTBOX {
                    emitted_outbox = true;
                }
                let _ = self.mode.topic_notices.send(notice);
            }
        }
        if has_effects && !emitted_outbox {
            let _ = self.mode.topic_notices.send(Notice {
                wid,
                topic: super::topics::OUTBOX,
                cursor,
            });
        }
        Ok(Committed {
            wid,
            cursor,
            effects: self.mode.effects,
        })
    }
}
