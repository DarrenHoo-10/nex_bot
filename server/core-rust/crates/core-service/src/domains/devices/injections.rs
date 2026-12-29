//! The in-memory copy only covers an active dispatch. A late receipt uses
//! the recorded vault references and ciphertext fingerprints instead.
use super::*;
use core_store::{
    domains::devices::DeviceInjection,
    postgres::{Notice, PgStore},
};
use tokio::sync::broadcast;

// Legacy CALL_MASK_TTL_MS = DEVICE_DEADLINE_MS + 60_000.
const TTL: Duration = Duration::from_secs(120 + 60);

pub(super) struct Cached {
    socket: Uuid,
    task: String,
    digest: String,
    expires: Instant,
    material: DeviceInjection,
}

impl Gateway {
    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<InjectionKey, Cached>> {
        self.injections.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn remember_injection(
        &self,
        wid: Uuid,
        link: &Link,
        op: &Operation,
        material: DeviceInjection,
        issued: Instant,
    ) {
        let now = Instant::now();
        let mut entries = self.cache();
        entries.retain(|_, v| v.expires > now);
        let expires = issued + TTL;
        if expires > now {
            entries.insert(
                InjectionKey(wid, link.device.clone(), op.id.clone()),
                Cached {
                    socket: link.socket,
                    task: op.task.clone(),
                    digest: op.digest.clone(),
                    expires,
                    material,
                },
            );
        }
    }

    pub(super) fn prune_injections(&self) {
        let now = Instant::now();
        self.cache().retain(|_, v| v.expires > now);
    }

    /// Take ownership before the first await. Every outcome (including a
    /// rejected proof or dropped registration) then releases the material.
    pub(super) fn take_injection(
        &self,
        wid: Uuid,
        link: &Link,
        proof: &ReceiptProof<'_>,
    ) -> Option<DeviceInjection> {
        let key = InjectionKey(wid, link.device.clone(), proof.id.into());
        let mut entries = self.cache();
        if entries.get(&key)?.socket != link.socket {
            return None;
        }
        entries
            .remove(&key)
            .filter(|v| {
                v.expires > Instant::now()
                    && proof.device == link.device
                    && v.digest == proof.digest
            })
            .map(|v| v.material)
    }

    pub(super) fn forget_injection(&self, wid: Uuid, device: &str, call: Option<&str>) {
        self.cache().retain(|InjectionKey(w, d, id), _| {
            *w != wid || d != device || call.is_some_and(|c| id != c)
        });
    }

    pub(super) fn forget_socket(&self, link: &Link, call: Option<&str>) {
        self.cache().retain(|InjectionKey(_, d, id), v| {
            d != &link.device || v.socket != link.socket || call.is_some_and(|c| id != c)
        });
    }

    pub(super) fn forget_task(&self, wid: Uuid, task: &str) {
        self.cache()
            .retain(|InjectionKey(w, ..), v| *w != wid || v.task != task);
    }
}

/// Subscribe before committing the dispatch, so a concurrent D06 retirement
/// or D04 interrupted read cannot slip between the commit and the wait.
/// Only proof metadata is inspected. Failure to confirm liveness releases
/// the cache, with no change to the command or reconciliation state.
pub(super) async fn invalidated(
    store: &PgStore,
    ctx: &WorkspaceContext,
    link: &Link,
    id: &str,
    notices: &mut Option<broadcast::Receiver<Notice>>,
) {
    let Some(notices) = notices else {
        return std::future::pending().await;
    };
    loop {
        match notices.recv().await {
            Ok(n)
                if n.wid == ctx.wid()
                    && matches!(n.topic, "device.steps" | core_store::domains::bots::SWEEP) => {}
            Ok(_) => continue,
            Err(_) => return,
        }
        let Ok(mut read) = store.read(ctx).await else {
            return;
        };
        if !matches!(read.device_injection_active(link, id).await, Ok(true)) {
            return;
        }
    }
}
