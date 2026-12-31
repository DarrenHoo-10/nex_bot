//! One cache per fenced workspace generation, shared by all clones of PgStore.
//! Keep business authorization in the existing caller's transaction. Publish
//! only at commit, including for tools nested in a recoverable batch item.
use super::{PgStore, PgTx, PgWrite, db_error};
use core_domain::{
    CoreError, Result,
    domains::board::{Board, BoardActor, BoardScope},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

mod persistence;
#[cfg(test)]
mod tests;

const IDLE: Duration = Duration::from_secs(30 * 60);
const CACHE_LIMIT: usize = 2048;

fn now_ms() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis() as i64
}

fn key(scope: &BoardScope) -> (&'static str, &str, &str) {
    match scope {
        BoardScope::Group(id) => ("group", id, ""),
        BoardScope::Work { group_id, work_id } => ("work", group_id, work_id),
        BoardScope::Team(id) => ("team", id, ""),
    }
}

fn in_group(scope: &BoardScope, group: &str) -> bool {
    !matches!(scope, BoardScope::Team(_)) && key(scope).1 == group
}

struct Snapshot {
    data: Board,
    due: Option<i64>,
    prompt: OnceLock<(usize, String)>,
}

impl Snapshot {
    fn new(data: Board) -> Arc<Self> {
        Arc::new(Self {
            due: data.next_maintenance(),
            data,
            prompt: OnceLock::new(),
        })
    }

    fn render(&self, limit: usize) -> String {
        let limit = limit.min(4096);
        let (size, text) = self.prompt.get_or_init(|| (limit, self.data.prompt(limit)));
        if limit == *size {
            text.clone()
        } else {
            self.data.prompt(limit)
        }
    }
}

struct Slot {
    value: OnceCell<RwLock<Arc<Snapshot>>>,
    // One writer reservation across the outer commit. Readers can still
    // take the previous committed snapshot. No blocking lock spans I/O.
    writer: Arc<Semaphore>,
    accessed: Mutex<Instant>,
}

impl Slot {
    fn new() -> Self {
        Self {
            value: OnceCell::new(),
            writer: Arc::new(Semaphore::new(1)),
            accessed: Mutex::new(Instant::now()),
        }
    }

    fn reserve(&self) -> Result<Arc<OwnedSemaphorePermit>> {
        self.writer
            .clone()
            .try_acquire_owned()
            .map(Arc::new)
            .map_err(|_| CoreError::Busy)
    }

    fn current(&self) -> Option<Arc<Snapshot>> {
        Some(
            self.value
                .get()?
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        )
    }
}

#[derive(Default)]
struct Index {
    slots: HashMap<BoardScope, Arc<Slot>>,
    // FIFO by first unpublished change. A hot board is moved to the back
    // after each flush, so quiet boards cannot starve under continuous writes.
    dirty: HashMap<BoardScope, u64>,
    ticket: u64,
}

#[derive(Default)]
pub(super) struct Cache {
    index: Mutex<Index>,
    notify: AtomicBool,
    privacy_epoch: AtomicU64,
    // Serialize background flushes with privacy cleanup, never normal CRUD.
    flush: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone)]
struct Edit {
    slot: Arc<Slot>,
    value: Arc<Snapshot>,
    _permit: Arc<OwnedSemaphorePermit>,
}

#[derive(Clone, Default)]
pub(super) struct Edits {
    read_epoch: Option<u64>,
    cleaned: HashSet<String>,
    staged: HashMap<BoardScope, Edit>,
    removed: HashSet<String>,
    privacy: Option<Arc<Privacy>>,
}

struct Privacy {
    cache: Arc<Cache>,
    _flush: tokio::sync::OwnedMutexGuard<()>,
    uncertain: Mutex<HashSet<String>>,
}

impl Edits {
    /// Even cancellation in the middle of COMMIT must leave no stale
    /// snapshot eligible for a later flush. Clear only on confirmed commit.
    pub(super) fn committing(&self) {
        if let Some(privacy) = &self.privacy {
            let mut pending = privacy.uncertain.lock().unwrap_or_else(|p| p.into_inner());
            pending.extend(self.cleaned.iter().chain(&self.removed).cloned());
        }
    }
}

impl Drop for Privacy {
    fn drop(&mut self) {
        for group in self
            .uncertain
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
        {
            self.cache.invalidate(&group);
        }
        self.cache.privacy_epoch.fetch_add(1, Ordering::AcqRel);
    }
}

impl Cache {
    pub(super) fn read_edits(&self) -> Edits {
        Edits {
            read_epoch: Some(self.privacy_epoch.load(Ordering::Acquire)),
            ..Edits::default()
        }
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn slot(&self, scope: &BoardScope) -> Result<Arc<Slot>> {
        let mut index = self.index();
        if let Some(slot) = index.slots.get(scope) {
            *slot.accessed.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
            return Ok(slot.clone());
        }
        if index.slots.len() >= CACHE_LIMIT {
            let victim = index
                .slots
                .iter()
                .filter(|(s, slot)| Arc::strong_count(slot) == 1 && !index.dirty.contains_key(*s))
                .min_by_key(|(_, slot)| *slot.accessed.lock().unwrap_or_else(|p| p.into_inner()))
                .map(|(s, _)| s.clone())
                .ok_or(CoreError::Busy)?;
            index.slots.remove(&victim);
        }
        let slot = Arc::new(Slot::new());
        index.slots.insert(scope.clone(), slot.clone());
        Ok(slot)
    }

    fn install(&self, scope: BoardScope, slot: &Arc<Slot>, value: Arc<Snapshot>) {
        let mut index = self.index();
        if !index
            .slots
            .get(&scope)
            .is_some_and(|s| Arc::ptr_eq(s, slot))
        {
            return;
        }
        if let Some(cell) = slot.value.get() {
            *cell.write().unwrap_or_else(|p| p.into_inner()) = value;
            if !matches!(scope, BoardScope::Team(_)) {
                self.notify.store(true, Ordering::Release);
            }
            index.ticket += 1;
            let ticket = index.ticket;
            index.dirty.entry(scope).or_insert(ticket);
        }
    }

    fn invalidate(&self, group: &str) {
        let mut index = self.index();
        index.slots.retain(|s, _| !in_group(s, group));
        index.dirty.retain(|s, _| !in_group(s, group));
        self.notify.store(true, Ordering::Release);
    }

    pub(super) fn publish(&self, edits: Edits) {
        for (scope, edit) in edits.staged {
            self.install(scope, &edit.slot, edit.value);
        }
        for group in edits.removed {
            self.invalidate(&group);
        }
        if let Some(privacy) = edits.privacy {
            privacy
                .uncertain
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
        }
    }

    fn maintain(&self, scope: &BoardScope, slot: &Arc<Slot>, now: i64) {
        if let Some(before) = slot.current()
            && before.due.is_some_and(|at| at <= now)
            && let Ok(_permit) = slot.reserve()
            && slot.current().is_some_and(|p| Arc::ptr_eq(&p, &before))
        {
            let mut data = before.data.clone();
            data.maintain(now);
            if data.seq() != before.data.seq() {
                self.install(scope.clone(), slot, Snapshot::new(data));
            }
        }
    }
}

impl<M: Send> PgTx<M> {
    async fn board_slot(&mut self, scope: &BoardScope) -> Result<Arc<Slot>> {
        if self.edge {
            return Err(CoreError::Forbidden);
        }
        let slot = self.boards.slot(scope)?;
        if !slot.value.initialized() {
            // A REPEATABLE READ request may still see a snapshot from before
            // a withdrawal. Never let that request populate a cold slot.
            if let Some(epoch) = self.board_edits.read_epoch
                && (epoch % 2 != 0 || epoch != self.boards.privacy_epoch.load(Ordering::Acquire))
            {
                return Err(CoreError::Busy);
            }
            let (kind, parent, item) = key(scope);
            let wid = self.context.wid();
            slot.value
                .get_or_try_init(|| async {
                    let value: Option<sqlx::types::Json<Board>> = sqlx::query_scalar(
                        "SELECT snapshot FROM app.board_snapshots
                     WHERE wid=$1 AND scope=$2 AND parent_id=$3 AND item_id=$4",
                    )
                    .bind(wid)
                    .bind(kind)
                    .bind(parent)
                    .bind(item)
                    .fetch_optional(self.connection())
                    .await
                    .map_err(db_error)?;
                    Ok::<_, CoreError>(RwLock::new(Snapshot::new(
                        value.map(|v| v.0).unwrap_or_default(),
                    )))
                })
                .await?;
        }
        Ok(slot)
    }

    async fn board_snapshot(&mut self, scope: &BoardScope) -> Result<Arc<Snapshot>> {
        if let Some(edit) = self.board_edits.staged.get(scope) {
            return Ok(edit.value.clone());
        }
        let slot = self.board_slot(scope).await?;
        self.boards.maintain(scope, &slot, now_ms());
        slot.current().ok_or(CoreError::Internal)
    }

    pub(crate) async fn board_list(&mut self, scope: &BoardScope, input: &Value) -> Result<Value> {
        self.board_snapshot(scope).await?.data.list(input)
    }

    pub(crate) async fn board_notice_prompt(
        &mut self,
        scope: &BoardScope,
        ids: &[String],
    ) -> Result<String> {
        Ok(self.board_snapshot(scope).await?.data.notice_prompt(ids))
    }

    pub(crate) async fn board_prompt(
        &mut self,
        scope: &BoardScope,
        max_chars: usize,
    ) -> Result<String> {
        Ok(self.board_snapshot(scope).await?.render(max_chars))
    }
}

impl PgWrite {
    /// Prompt enrichment is optional. Only a cold load can issue SQL, so a
    /// warm delivery never pays for a SAVEPOINT or an extra round trip.
    pub(crate) async fn optional_board_prompt(
        &mut self,
        scope: &BoardScope,
        limit: usize,
    ) -> Result<String> {
        let Ok(slot) = self.boards.slot(scope) else {
            return Ok(String::new());
        };
        if slot.value.initialized() {
            return self.board_prompt(scope, limit).await;
        }
        self.begin_item().await?;
        let prompt = self.board_prompt(scope, limit).await;
        Ok(self.end_item(prompt).await?.unwrap_or_default())
    }

    async fn edit_board<T>(
        &mut self,
        scope: &BoardScope,
        f: impl FnOnce(&mut Board) -> Result<T>,
    ) -> Result<T> {
        let (slot, permit, original) = if let Some(prev) = self.board_edits.staged.get(scope) {
            (prev.slot.clone(), prev._permit.clone(), prev.value.clone())
        } else {
            let slot = self.board_slot(scope).await?;
            let permit = slot.reserve()?;
            let current = slot.current().ok_or(CoreError::Internal)?;
            (slot, permit, current)
        };
        let mut data = original.data.clone();
        let result = f(&mut data)?;
        if data.seq() != original.data.seq() {
            self.board_edits.staged.insert(
                scope.clone(),
                Edit {
                    slot,
                    _permit: permit,
                    value: Snapshot::new(data),
                },
            );
        }
        Ok(result)
    }

    pub(crate) async fn board_write(
        &mut self,
        scope: &BoardScope,
        actor: &BoardActor,
        operation_id: &str,
        input: &Value,
    ) -> Result<Value> {
        self.board_write_once(scope, actor, operation_id, input)
            .await
            .map(|(result, _)| result)
    }

    pub(crate) async fn board_write_once(
        &mut self,
        scope: &BoardScope,
        actor: &BoardActor,
        operation_id: &str,
        input: &Value,
    ) -> Result<(Value, bool)> {
        if matches!(actor, BoardActor::RunOwner) && !matches!(scope, BoardScope::Team(_)) {
            return Err(CoreError::Forbidden);
        }
        self.edit_board(scope, |data| {
            let before = data.seq();
            let result = data.write_draft(actor, operation_id, input, now_ms())?;
            // A replay may still run lease maintenance. Check the sequence
            // recorded on the operation itself, not just the draft sequence.
            let fresh = result["boardSeq"].as_u64().is_some_and(|seq| seq > before);
            Ok((result, fresh))
        })
        .await
    }
}

impl PgStore {
    /// Coalesced UI invalidation, separate from message/unread events.
    pub fn take_board_notice(&self) -> Option<uuid::Uuid> {
        self.boards
            .notify
            .swap(false, Ordering::AcqRel)
            .then_some(self.permit.wid)
    }

    pub fn maintain_boards(&self) {
        let now = now_ms();
        let slots = {
            let mut index = self.boards.index();
            let Index { slots, dirty, .. } = &mut *index;
            slots.retain(|scope, slot| {
                Arc::strong_count(slot) > 1
                    || dirty.contains_key(scope)
                    || slot
                        .accessed
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .elapsed()
                        < IDLE
            });
            slots.clone()
        };
        for (scope, slot) in slots {
            self.boards.maintain(&scope, &slot, now);
        }
    }
}
