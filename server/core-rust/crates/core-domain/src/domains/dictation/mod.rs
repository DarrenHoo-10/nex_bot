use crate::{
    CoreError, Result, access::WorkspaceContext, domains::sync_push::Pending, ports::Call,
};
use core_wire::domains::dictation::{Command, Event, FRAME_LIMIT, Failure, MAX_AUDIO};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const HANDSHAKE: Duration = Duration::from_secs(10);
pub const IDLE: Duration = Duration::from_secs(15);
pub const MAX_DURATION: Duration = Duration::from_secs(300);
pub const FINAL: Duration = Duration::from_secs(8);
pub const GLOBAL_LIMIT: usize = 8;

/// G holds a single instance for both W and the legacy workspaces. W also
/// enforces its own local ceiling. No async cleanup is needed on cancellation.
#[derive(Clone, Default)]
pub struct Permits(Arc<Mutex<HashMap<Uuid, Slot>>>);
struct Slot {
    generation: Uuid,
    wid: Uuid,
    session: String,
    expires: Option<Instant>,
    cancel: CancellationToken,
}
pub struct Permit {
    pool: Permits,
    generation: Uuid,
    id: Uuid,
    pub cancelled: CancellationToken,
}
impl Permits {
    pub fn acquire(&self, wid: Uuid, session: &str, id: Uuid, limit: usize) -> Result<Permit> {
        let mut slots = self.0.lock().map_err(|_| CoreError::Internal)?;
        slots.retain(|_, slot| {
            slot.expires.is_none_or(|t| t > Instant::now()) && !slot.cancel.is_cancelled()
        });
        if slots.len() >= GLOBAL_LIMIT
            || slots.values().filter(|s| s.wid == wid).count() >= limit
            || slots.contains_key(&id)
        {
            return Err(CoreError::RateLimited);
        }
        let cancelled = CancellationToken::new();
        let generation = Uuid::new_v4();
        slots.insert(
            id,
            Slot {
                generation,
                wid,
                session: session.into(),
                expires: Some(Instant::now() + HANDSHAKE),
                cancel: cancelled.clone(),
            },
        );
        Ok(Permit {
            pool: self.clone(),
            generation,
            id,
            cancelled,
        })
    }
    pub fn revoke(&self, wid: Uuid, session: &str) {
        self.revoke_matching(wid, Some(session))
    }
    pub fn revoke_workspace(&self, wid: Uuid) {
        self.revoke_matching(wid, None)
    }
    fn revoke_matching(&self, wid: Uuid, session: Option<&str>) {
        if let Ok(slots) = self.0.lock() {
            for slot in slots
                .values()
                .filter(|s| s.wid == wid && session.is_none_or(|id| s.session == id))
            {
                slot.cancel.cancel()
            }
        }
    }
}
impl Permit {
    pub fn activate(&self) -> Result<()> {
        let mut slots = self.pool.0.lock().map_err(|_| CoreError::Internal)?;
        let slot = slots.get_mut(&self.id).ok_or(CoreError::Timeout)?;
        if slot.generation != self.generation
            || self.cancelled.is_cancelled()
            || slot
                .expires
                .is_none_or(|deadline| Instant::now() >= deadline)
        {
            return Err(CoreError::Timeout);
        }
        slot.expires = None;
        Ok(())
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.pool.0.lock()
            && slots
                .get(&self.id)
                .is_some_and(|s| s.generation == self.generation)
        {
            slots.remove(&self.id);
        }
    }
}
pub struct Login {
    pub expires_at: i64,
    pub revoked: CancellationToken,
}
pub trait Access: Send + Sync {
    fn session<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, Login>;
}
pub enum Input {
    Audio(Vec<u8>, tokio::sync::OwnedSemaphorePermit),
    Finish,
}
pub const MAX_QUEUE: usize = 128000;
pub fn queued(pcm: Vec<u8>, capacity: &Arc<tokio::sync::Semaphore>) -> Result<Input> {
    let permit = capacity
        .clone()
        .try_acquire_many_owned(pcm.len().try_into().map_err(|_| CoreError::TooLarge)?)
        .map_err(|_| CoreError::Busy)?;
    Ok(Input::Audio(pcm, permit))
}
pub trait Provider: Send + Sync {
    fn half_close_after(&self) -> Option<Duration> {
        None
    }
    fn recognize<'a>(
        &'a self,
        input: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Pending<'a, ()>;
    fn warmup(&self) -> Pending<'_, ()>;
}
#[derive(PartialEq, Debug)]
enum Phase {
    New,
    Starting,
    Listening,
    Finishing,
}
pub enum Action {
    Start,
    Audio(Vec<u8>, bool),
    Finish,
    Send(Event),
    End(Option<Event>),
    Ignore,
}
pub struct Stream {
    phase: Phase,
    received: usize,
    cutoff: Option<Instant>,
    deadline: Instant,
    reached_limit: bool,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            phase: Phase::New,
            received: 0,
            cutoff: None,
            deadline: Instant::now() + IDLE,
            reached_limit: false,
        }
    }
}
impl Stream {
    pub fn next_timeout(&self) -> Instant {
        self.cutoff.map_or(self.deadline, |t| t.min(self.deadline))
    }
    pub fn timeout(&mut self) -> Action {
        if self
            .cutoff
            .is_some_and(|t| t <= self.deadline && t <= Instant::now())
        {
            self.reached_limit = true;
            self.finish()
        } else {
            Self::error(Failure::Timeout)
        }
    }
    pub fn error(code: Failure) -> Action {
        Action::End(Some(Event::Error { code }))
    }
    pub fn command(&mut self, raw: &str) -> Action {
        if raw.len() > 256 {
            return Self::error(Failure::Invalid);
        }
        match serde_json::from_str(raw) {
            Ok(Command::Cancel) => Action::End(None),
            Ok(Command::Start { version: 1 }) if self.phase == Phase::New => {
                self.phase = Phase::Starting;
                Action::Start
            }
            Ok(Command::Stop) if self.phase == Phase::Listening => self.finish(),
            Ok(Command::Stop) if self.reached_limit => Action::Ignore,
            _ => Self::error(Failure::Invalid),
        }
    }
    pub fn audio(&mut self, data: &[u8]) -> Action {
        if self.reached_limit {
            return Action::Ignore;
        }
        if self.phase != Phase::Listening
            || data.is_empty()
            || !data.len().is_multiple_of(2)
            || data.len() > FRAME_LIMIT
        {
            return Self::error(Failure::Invalid);
        }
        let accepted = &data[..data.len().min(MAX_AUDIO - self.received)];
        self.received += accepted.len();
        self.deadline = Instant::now() + IDLE;
        if self.received == MAX_AUDIO {
            self.reached_limit = true;
            self.finish();
        }
        Action::Audio(accepted.to_owned(), self.reached_limit)
    }
    fn finish(&mut self) -> Action {
        self.phase = Phase::Finishing;
        self.cutoff = None;
        self.deadline = Instant::now() + FINAL;
        if self.received == 0 {
            Action::End(Some(Event::Transcript {
                text: String::new(),
                last: true,
            }))
        } else {
            Action::Finish
        }
    }
    pub fn provider(&mut self, event: Event) -> Action {
        match event {
            Event::Ready if self.phase == Phase::Starting => {
                self.phase = Phase::Listening;
                self.deadline = Instant::now() + IDLE;
                self.cutoff = Some(Instant::now() + MAX_DURATION);
                Action::Send(event)
            }
            Event::Transcript { last, .. }
                if matches!(self.phase, Phase::Listening | Phase::Finishing) =>
            {
                if last {
                    Action::End(Some(event))
                } else {
                    Action::Send(event)
                }
            }
            Event::Error { .. } => Action::End(Some(event)),
            _ => Action::Ignore,
        }
    }
}
