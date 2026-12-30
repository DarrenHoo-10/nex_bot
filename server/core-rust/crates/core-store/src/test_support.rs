//! Isolated single-workspace fixture. The owned lock serializes authority changes
//! with commits. A cancelled writer drops its private snapshot without publishing it.
use crate::events::*;
use crate::scope::{ReadTx, Store, WriteTx};
pub use core_domain::access::test_support::workspace;
use core_domain::access::{WorkspaceContext, WriteFence};
use core_domain::{CoreError, Result};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Clone, Default)]
struct Snapshot {
    events: Vec<Change>,
    receipts: HashMap<InputKey, (RequestHash, InputReceipt)>,
    outbox: HashMap<EffectKey, (Effect, EffectState)>,
}

struct State {
    authority: WriteFence,
    committed: Snapshot,
}

#[derive(Clone)]
pub struct MemoryStore(Arc<Mutex<State>>);

impl MemoryStore {
    pub fn new(authority: WriteFence) -> Self {
        Self(Arc::new(Mutex::new(State {
            authority,
            committed: Snapshot::default(),
        })))
    }

    pub async fn take_over(&self, next: WriteFence) -> Result<()> {
        let mut state = self.0.lock().await;
        if next.wid() != state.authority.wid() {
            return Err(CoreError::Forbidden);
        }
        if next.epoch() <= state.authority.epoch() || next.cut_epoch() < state.authority.cut_epoch()
        {
            return Err(CoreError::StaleFence);
        }
        state.authority = next;
        Ok(())
    }

    /// Simulate loss of the dispatch process while an external call was in flight.
    pub async fn interrupt_sending(&self, key: &EffectKey) -> Result<()> {
        let mut state = self.0.lock().await;
        let (_, status) = state
            .committed
            .outbox
            .get_mut(key)
            .ok_or(CoreError::NotFound)?;
        if *status != EffectState::Ready {
            return Err(CoreError::Conflict);
        }
        *status = EffectState::Sending.after_interruption();
        Ok(())
    }
}

pub struct MemoryRead {
    context: WorkspaceContext,
    snapshot: Snapshot,
}

pub struct MemoryWrite {
    read: MemoryRead,
    lock: OwnedMutexGuard<State>,
    pending: HashMap<InputKey, RequestHash>,
    effects: Vec<EffectKey>,
}

impl State {
    fn read(&self, context: &WorkspaceContext) -> Result<MemoryRead> {
        if context.wid() != self.authority.wid() {
            return Err(CoreError::Forbidden);
        }
        if context.cut_epoch() != self.authority.cut_epoch() {
            return Err(CoreError::StaleFence);
        }
        Ok(MemoryRead {
            context: context.clone(),
            snapshot: self.committed.clone(),
        })
    }
}

impl Store for MemoryStore {
    type Read = MemoryRead;
    type Write = MemoryWrite;

    async fn read(&self, context: &WorkspaceContext) -> Result<MemoryRead> {
        self.0.lock().await.read(context)
    }

    async fn write(&self, context: &WorkspaceContext, fence: &WriteFence) -> Result<MemoryWrite> {
        let lock = self.0.clone().lock_owned().await;
        let read = lock.read(context)?;
        if fence.wid() != context.wid() {
            return Err(CoreError::Forbidden);
        }
        if &lock.authority != fence {
            return Err(CoreError::StaleFence);
        }
        Ok(MemoryWrite {
            read,
            lock,
            pending: HashMap::new(),
            effects: Vec::new(),
        })
    }
}

impl ReadTx for MemoryRead {
    fn context(&self) -> &WorkspaceContext {
        &self.context
    }

    async fn cursor(&mut self) -> Result<Cursor> {
        Ok(Cursor(self.snapshot.events.len() as u64))
    }

    async fn receipt(&mut self, key: &InputKey, hash: RequestHash) -> Result<Option<InputReceipt>> {
        match self.snapshot.receipts.get(key) {
            Some((existing, _)) if *existing != hash => Err(CoreError::InputMismatch),
            Some((_, receipt)) => Ok(Some(receipt.clone())),
            None => Ok(None),
        }
    }

    async fn effect_state(&mut self, key: &EffectKey) -> Result<Option<EffectState>> {
        Ok(self.snapshot.outbox.get(key).map(|(_, state)| *state))
    }
}

impl ReadTx for MemoryWrite {
    fn context(&self) -> &WorkspaceContext {
        self.read.context()
    }
    async fn cursor(&mut self) -> Result<Cursor> {
        self.read.cursor().await
    }
    async fn receipt(&mut self, key: &InputKey, hash: RequestHash) -> Result<Option<InputReceipt>> {
        self.read.receipt(key, hash).await
    }
    async fn effect_state(&mut self, key: &EffectKey) -> Result<Option<EffectState>> {
        self.read.effect_state(key).await
    }
}

impl WriteTx for MemoryWrite {
    async fn reserve_input(&mut self, key: InputKey, hash: RequestHash) -> Result<ReceiptState> {
        if let Some(receipt) = self.receipt(&key, hash).await? {
            return Ok(ReceiptState::Replay(receipt));
        }
        if let Some(reserved) = self.pending.get(&key) {
            return Err(if *reserved != hash {
                CoreError::InputMismatch
            } else {
                CoreError::Conflict
            });
        }
        self.pending.insert(key, hash);
        Ok(ReceiptState::Reserved)
    }

    async fn complete_input(&mut self, key: &InputKey, receipt: InputReceipt) -> Result<()> {
        let hash = self.pending.remove(key).ok_or(CoreError::Conflict)?;
        self.read
            .snapshot
            .receipts
            .insert(key.clone(), (hash, receipt));
        Ok(())
    }

    async fn append_event(&mut self, change: Change) -> Result<()> {
        let committed = self.lock.committed.events.len();
        let events = &mut self.read.snapshot.events;
        if change.kind != "state" || !events[committed..].iter().any(|c| c.kind == "state") {
            events.push(change);
        }
        Ok(())
    }

    async fn enqueue(&mut self, effect: Effect) -> Result<EffectKey> {
        if effect.wid != self.context().wid() {
            return Err(CoreError::Forbidden);
        }
        let key = effect.key.clone();
        let outbox = &mut self.read.snapshot.outbox;
        if let Some((original, state)) = outbox.get(&key) {
            if *state == EffectState::Unknown {
                return Err(CoreError::UnknownEffect);
            }
            if original.payload_ref != effect.payload_ref || original.kind != effect.kind {
                return Err(CoreError::Conflict);
            }
        } else {
            outbox.insert(key.clone(), (effect, EffectState::Ready));
            self.effects.push(key.clone());
        }
        Ok(key)
    }

    async fn commit(mut self) -> Result<Committed> {
        if !self.pending.is_empty() {
            return Err(CoreError::Conflict);
        }
        let cursor = (self.read.snapshot.events.len() > self.lock.committed.events.len())
            .then_some(self.cursor().await?);
        let wid = self.context().wid();
        self.lock.committed = self.read.snapshot;
        Ok(Committed {
            wid,
            cursor,
            effects: self.effects,
        })
    }
}
