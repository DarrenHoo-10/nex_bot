use super::*;
use serde_json::json;

const MAX_BATCH: usize = 100;
const BATCH_BYTES: usize = 1024 * 1024;
const MAX_BATCHES: usize = 8;

pub(super) struct Batch {
    pub(super) rows: Vec<Value>,
    versions: Vec<(BoardScope, u64)>,
    bytes: usize,
}

impl Batch {
    fn new() -> Self {
        Self {
            rows: vec![],
            versions: vec![],
            bytes: 2,
        }
    }

    fn push(&mut self, scope: &BoardScope, data: &Board) -> Result<bool> {
        let (kind, parent, item) = key(scope);
        let row = json!({"scope":kind, "parent_id":parent, "item_id":item,
            "version":data.seq(), "snapshot":data});
        let size = serde_json::to_vec(&row)
            .map_err(|_| CoreError::Internal)?
            .len()
            + 1;
        if size + 2 > BATCH_BYTES {
            return Err(CoreError::TooLarge);
        }
        if self.bytes + size > BATCH_BYTES || self.rows.len() == MAX_BATCH {
            return Ok(false);
        }
        self.bytes += size;
        self.rows.push(row);
        self.versions.push((scope.clone(), data.seq()));
        Ok(true)
    }
}

impl Cache {
    pub(super) fn batch(&self, scopes: &[BoardScope]) -> Result<Batch> {
        let mut batch = Batch::new();
        for scope in scopes.iter().take(MAX_BATCH) {
            // Capture the immutable pointer only. JSON serialization happens
            // outside both the index lock and the board read lock.
            let snapshot = self
                .index()
                .slots
                .get(scope)
                .and_then(|slot| slot.current())
                .ok_or(CoreError::Internal)?;
            if !batch.push(scope, &snapshot.data)? {
                break;
            }
        }
        Ok(batch)
    }

    pub(super) fn confirm(&self, batch: &Batch) {
        let mut index = self.index();
        for (scope, version) in &batch.versions {
            if index
                .slots
                .get(scope)
                .and_then(|slot| slot.current())
                .is_some_and(|now| now.data.seq() == *version)
            {
                index.dirty.remove(scope);
            } else {
                index.ticket += 1;
                let ticket = index.ticket;
                if let Some(order) = index.dirty.get_mut(scope) {
                    *order = ticket;
                }
            }
        }
    }
}

impl PgStore {
    pub fn has_dirty_boards(&self) -> bool {
        !self.boards.index().dirty.is_empty()
    }

    /// Cancel-safe. Nothing is removed from the dirty set until SQL commit
    /// succeeds and the version still matches. Repeated failures coalesce.
    pub async fn flush_boards(&self) -> Result<()> {
        if self.edge {
            return Err(CoreError::Forbidden);
        }
        let _guard = self.boards.flush.lock().await;
        let mut pending: Vec<_> = {
            let index = self.boards.index();
            let mut pending: Vec<_> = index.dirty.keys().cloned().collect();
            pending.sort_unstable_by_key(|s| index.dirty[s]);
            pending
        };
        pending.truncate(MAX_BATCH * MAX_BATCHES);
        let mut pos = 0;
        for _ in 0..MAX_BATCHES {
            if pos == pending.len() {
                break;
            }
            let batch = self.boards.batch(&pending[pos..])?;
            self.write_board_batch(&batch).await?;
            self.boards.confirm(&batch);
            pos += batch.rows.len();
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn write_board_batch(&self, batch: &Batch) -> Result<()> {
        let epoch = self.generation.get().ok_or(CoreError::StaleFence)?;
        let mut tx = self.scoped(false).await?;
        self.checked(
            sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
                .bind(self.permit.cut_id)
                .bind(super::super::number(self.permit.cut_epoch)?)
                .bind(self.boot)
                .bind(epoch)
                .execute(&mut *tx)
                .await
                .map_err(db_error),
        )?;
        // Yield to a membership or group deletion transaction holding a
        // parent row. In particular do not wait for that row while its owner
        // waits for the snapshot flush lock.
        sqlx::query("SET LOCAL lock_timeout = '20ms'")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        // A run or group may have been removed by cross-domain cleanup.
        // Never re-create it just to store a disposable projection.
        sqlx::query(
            "INSERT INTO app.board_snapshots AS old
                 (wid,scope,parent_id,item_id,version,snapshot,updated_at)
             SELECT $1,b.scope,b.parent_id,b.item_id,b.version,b.snapshot,$3
               FROM jsonb_to_recordset($2::jsonb)
                 AS b(scope text,parent_id text,item_id text,version bigint,snapshot jsonb)
              WHERE CASE WHEN b.scope='team'
                THEN EXISTS(SELECT FROM app.cli_team_runs WHERE wid=$1 AND id=b.parent_id)
                ELSE EXISTS(SELECT FROM app.native_groups WHERE wid=$1 AND id=b.parent_id) END
             ON CONFLICT(wid,scope,parent_id,item_id) DO UPDATE
                SET version=excluded.version,snapshot=excluded.snapshot,updated_at=excluded.updated_at
              WHERE old.version < excluded.version")
            .bind(self.permit.wid).bind(sqlx::types::Json(&batch.rows)).bind(now_ms())
            .execute(&mut *tx).await.map_err(db_error)?;
        if self.permit.revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        tx.commit().await.map_err(db_error)
    }
}

impl PgWrite {
    // An explicit erasure also removes old persisted content in the originating
    // transaction. Otherwise a process crash could restore a withdrawn message.
    async fn board_privacy(&mut self) -> Result<()> {
        if self.board_edits.privacy.is_none() {
            let guard = tokio::time::timeout(
                Duration::from_millis(200),
                self.boards.flush.clone().lock_owned(),
            )
            .await
            .map_err(|_| CoreError::Busy)?;
            self.boards.privacy_epoch.fetch_add(1, Ordering::AcqRel);
            self.board_edits.privacy = Some(Arc::new(Privacy {
                cache: self.boards.clone(),
                _flush: guard,
                uncertain: Mutex::default(),
            }));
        }
        Ok(())
    }

    pub(crate) async fn board_remove_group(&mut self, group: &str) -> Result<()> {
        self.board_privacy().await?;
        // ON DELETE CASCADE clears the persisted versions.
        self.board_edits.removed.insert(group.to_owned());
        Ok(())
    }

    pub(crate) async fn board_forget_messages(
        &mut self,
        group: &str,
        ids: &[String],
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let sources: Vec<_> = ids.iter().map(|id| Board::source_digest(id)).collect();
        self.clean_boards(group, &sources, None, |board| board.forget(ids))
            .await
    }

    pub(crate) async fn board_release_bot(&mut self, group: &str, bot: &str) -> Result<()> {
        self.clean_boards(group, &[], Some(bot), |board| board.release(bot))
            .await
    }

    async fn clean_boards(
        &mut self,
        group: &str,
        sources: &[String],
        bot: Option<&str>,
        clean: impl Fn(&mut Board),
    ) -> Result<()> {
        self.board_privacy().await?;
        self.board_edits.cleaned.insert(group.to_owned());
        // Stage hot edits before changing SQL. A concurrent cold reader may
        // already own the once-cell, and a rollback must restore both views.
        let scopes: Vec<_> = self
            .boards
            .index()
            .slots
            .keys()
            .filter(|s| in_group(s, group))
            .cloned()
            .collect();
        for scope in scopes {
            self.edit_board(&scope, |board| {
                clean(board);
                Ok(())
            })
            .await?;
        }
        let wid = self.context.wid();
        // The persisted version might be behind a reassignment in memory.
        // Always prefer that newer, already cleaned state over a parallel
        // edit of the old snapshot, which could generate the same version.
        let mut after: Option<String> = None;
        loop {
            let rows: Vec<(String, Value)> = sqlx::query_as(
                "SELECT item_id, snapshot FROM app.board_snapshots WHERE wid=$1 AND group_id=$2
                 AND ($3::text IS NULL OR item_id>$3)
                 AND (jsonb_path_query_array(snapshot,'$.entries[*].sources[*]') ?| $4::text[]
                  OR jsonb_path_query_array(snapshot,'$.entries[*].entry.assigneeId') ? $5::text)
                 ORDER BY item_id LIMIT 3",
            )
            .bind(wid)
            .bind(group)
            .bind(after.as_deref())
            .bind(sources)
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let last = rows.len() < 3;
            if rows.is_empty() {
                break;
            }
            let mut replacements = Vec::new();
            for (id, raw) in rows {
                after = Some(id.clone());
                let scope = if id.is_empty() {
                    BoardScope::Group(group.into())
                } else {
                    BoardScope::Work {
                        group_id: group.into(),
                        work_id: id.clone(),
                    }
                };
                let hot = self
                    .board_edits
                    .staged
                    .get(&scope)
                    .map(|e| e.value.clone())
                    .or_else(|| {
                        self.boards
                            .index()
                            .slots
                            .get(&scope)
                            .and_then(|s| s.current())
                    });
                let data = if let Some(current) = hot {
                    current
                } else {
                    // An unreadable, disposable old snapshot must not obstruct
                    // the user's erasure. Replace only the affected board.
                    let mut cold = serde_json::from_value::<Board>(raw).unwrap_or_default();
                    clean(&mut cold);
                    Snapshot::new(cold)
                };
                replacements
                    .push(json!({"id": id, "version":data.data.seq(), "snapshot":data.data}));
            }
            sqlx::query(
                "UPDATE app.board_snapshots s SET version=r.version,snapshot=r.snapshot,updated_at=$4
                 FROM jsonb_to_recordset($3::jsonb) r(id text, version bigint, snapshot jsonb)
                 WHERE s.wid=$1 AND s.group_id=$2 AND s.item_id=r.id")
                .bind(wid).bind(group).bind(sqlx::types::Json(replacements)).bind(now_ms())
                .execute(self.connection()).await.map_err(db_error)?;
            if last {
                break;
            }
        }
        Ok(())
    }
}
