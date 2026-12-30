//! The runner's offset is raw UTF-16. Subscribers count only the UTF-16
//! units released by the masker. PostgreSQL sees complete, masked batches.
use super::*;
use core_wire::domains::sync_push::Delta;

const BATCH_DELAY: Duration = Duration::from_millis(700);
const BATCH_BYTES: usize = 16 * 1024;

impl Driver {
    pub(super) fn new_stream(&self, masks: Arc<run_mask::RunMasks>) -> RunStream {
        RunStream::new(masks, self.ctx.wid(), self.store.revoked())
    }

    pub(super) async fn refresh_stream(&self, run: &Run, stream: &mut RunStream) -> Result<()> {
        let stamp = stream.watch.snapshot().await;
        let mut read = self.store.read(&self.ctx).await?;
        if !read.run_alive(run).await? {
            return Err(CoreError::StaleFence);
        }
        if let Some(key) = &self.vault {
            stream.masks.refresh(&mut read, key).await?;
        }
        stream.topic = match &run.task {
            Some(task) => read.stream_topic(task).await?,
            None => None,
        };
        stream.stamp = Some(stamp);
        Ok(())
    }

    // There is no await between checking the stamp and enqueuing the SSE
    // frame. Never send a delta after dropping the old generation's guard.
    async fn emit_text(&self, run: &Run, stream: &mut RunStream, text: Option<&str>) -> Result<()> {
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        loop {
            if stream.stamp.is_none() {
                self.refresh_stream(run, stream).await?;
            }
            let stamp = stream.stamp.ok_or(CoreError::Internal)?;
            let watch = stream.watch.clone();
            if let Some(result) = watch.if_current(stamp, || {
                if stream.revoked.is_cancelled()
                    || stream.masks.cancelled.is_cancelled()
                    || self.stop.is_cancelled()
                    || run.deadline <= now()
                {
                    return Err(CoreError::StaleFence);
                }
                let masks = stream.masks.current();
                let safe = match text {
                    Some(raw) => stream.push_with_masks(raw, masks),
                    None => stream.flush_with_masks(masks),
                };
                if safe.is_empty() {
                    return Ok(());
                }
                let offset = stream.visible_offset;
                stream.visible_offset = offset
                    .checked_add(safe.encode_utf16().count() as u64)
                    .ok_or(CoreError::Invalid)?;
                stream.batch.push_str(&safe);
                stream
                    .due
                    .get_or_insert_with(|| Instant::now() + BATCH_DELAY);
                if let (Some(sync), Some(topic)) = (&self.sync, stream.topic) {
                    sync.streams.publish(
                        self.ctx.wid(),
                        &run.bot,
                        &run.conversation,
                        topic,
                        false,
                        &Delta {
                            task_id: task.clone(),
                            offset,
                            text: safe,
                        },
                    );
                }
                Ok(())
            }) {
                return result;
            }
            stream.stamp = None;
        }
    }

    pub(super) async fn push_text(
        &self,
        run: &Run,
        stream: &mut RunStream,
        offset: u64,
        text: &str,
    ) -> Result<()> {
        stream.advance_raw_offset(offset, text)?;
        self.emit_text(run, stream, Some(text)).await?;
        if stream.batch.len() >= BATCH_BYTES {
            self.save_batch(run, stream).await?;
        }
        Ok(())
    }

    /// Time/size flushes must never release an incomplete secret prefix.
    /// Only the logical boundaries below end a masking segment.
    pub(super) async fn save_batch(&self, run: &Run, stream: &mut RunStream) -> Result<()> {
        if stream.batch.is_empty() {
            return Ok(());
        }
        if stream.revoked.is_cancelled()
            || stream.masks.cancelled.is_cancelled()
            || run.deadline <= now()
        {
            return Err(CoreError::StaleFence);
        }
        let mut tx = self.store.write(&self.ctx, &self.fence).await?;
        if let Some(key) = &self.vault {
            let masks = match stream.masks.checked(&mut tx, key).await {
                Err(CoreError::Conflict) => {
                    // Rotation won the epoch check. This transaction has
                    // not appended anything. Retry only the local batch.
                    drop(tx);
                    tx = self.store.write(&self.ctx, &self.fence).await?;
                    stream.masks.checked(&mut tx, key).await?
                }
                other => other?,
            };
            // Rotation may have protected text since it was emitted.
            if masks.contains(&stream.batch) {
                stream.batch = masks.redact(&stream.batch);
            }
        }
        let next = stream
            .saved_bytes
            .checked_add(stream.batch.len() as i64)
            .ok_or(CoreError::Invalid)?;
        tx.append_stream_batch(run, stream.saved_bytes, &stream.batch)
            .await?;
        tx.commit().await?;
        stream.saved_bytes = next;
        stream.batch.clear();
        stream.due = None;
        Ok(())
    }

    pub(super) async fn flush_stream_standalone(
        &self,
        run: &Run,
        stream: &mut RunStream,
    ) -> Result<()> {
        if stream.has_pending() {
            self.emit_text(run, stream, None).await?;
        }
        self.save_batch(run, stream).await
    }
}
