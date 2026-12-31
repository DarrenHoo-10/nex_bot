//! One speculative projection per admitted chat. Only a committed PgRead
//! snapshot can populate it. The writer still resolves the caller, grants,
//! model, live context and evidence, and validates the inputs before use.
use super::*;
use core_domain::domains::vault::{Masks, VaultKey};
use std::{cell::RefCell, sync::Weak};

mod dependencies;
pub(super) mod recall;
use dependencies::DependenciesSnapshot;

const MAX_BYTES: usize = 512 * 1024;

tokio::task_local! {
    static SLOT: RefCell<Slot>;
}

enum Slot {
    Cold,
    Disabled,
    Ready(Box<Entry>),
}

/// The dispatch future owns this scope, including claim, permits and exit.
/// Cancellation drops the projection. Child tasks and unrelated calls never
/// inherit it. No borrow is held across an await.
pub struct PromptCache;
impl PromptCache {
    pub async fn scope<F: Future>(work: F) -> F::Output {
        recall::scope(SLOT.scope(RefCell::new(Slot::Cold), work)).await
    }

    pub fn needs_refresh() -> bool {
        SLOT.try_with(|slot| matches!(*slot.borrow(), Slot::Cold))
            .unwrap_or(false)
    }

    pub fn disable() {
        set_slot(Slot::Disabled);
    }
}

fn set_slot(next: Slot) {
    let _ = SLOT.try_with(|slot| slot.replace(next));
}

#[derive(PartialEq)]
struct Key {
    wid: Uuid,
    cut: Uuid,
    epoch: u64,
    request: Uuid,
    principal: Principal,
    conversation: String,
    bot: String,
    task: String,
    generation: i64,
    source: core_domain::domains::runtime::source::Source,
    role: catalog::Origin,
    external: bool,
    public: bool,
    topic: Option<String>,
    channel: Option<&'static str>,
    mask_epoch: i64,
}

impl Key {
    fn new<M: Send>(
        tx: &PgTx<M>,
        conversation: &str,
        bot: &str,
        scope: &context::Audience,
        mask_epoch: i64,
    ) -> Option<Self> {
        let ctx = tx.context();
        let caller = &scope.caller;
        Some(Self {
            wid: ctx.wid(),
            cut: tx.cut_id(),
            epoch: ctx.cut_epoch(),
            request: ctx.request_id(),
            principal: ctx.principal().clone(),
            conversation: conversation.to_owned(),
            bot: bot.to_owned(),
            task: scope.task.clone(),
            generation: scope.generation?,
            source: caller.source,
            role: caller.role,
            external: caller.external,
            public: caller.public,
            topic: caller.topic.clone(),
            channel: caller.channel,
            mask_epoch,
        })
    }
}

struct Entry {
    key: Key,
    // Identity check only. Do not keep decrypted mask material alive.
    masks: Weak<Masks>,
    digest: Vec<u8>,
    directory_version: Value,
    peers: Value,
    skills: Value,
    memory: Option<String>,
    private_search: bool,
}

pub(super) struct Hit {
    pub digest: Vec<u8>,
    pub peers: Value,
    pub status: Value,
    pub skills: Value,
    pub memory: Option<String>,
}

impl PgRead {
    pub async fn prepare_task_prompt(
        &mut self,
        conversation: &str,
        bot: &str,
        task: &str,
        generation: i64,
        vault: &VaultKey,
    ) -> Result<()> {
        if !PromptCache::needs_refresh() {
            return Ok(());
        }
        PromptCache::disable();
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Ok(());
        }
        let scope = context::Audience::resolve(self, conversation, bot, Some(task)).await?;
        if scope.generation != Some(generation)
            || scope.caller.role == catalog::Origin::Group
            || scope.caller.source == core_domain::domains::runtime::source::Source::Unknown
        {
            return Ok(());
        }
        let (epoch, masks) = self.vault_mask_snapshot(vault).await?;
        let Some(key) = Key::new(self, conversation, bot, &scope, epoch) else {
            return Ok(());
        };
        let private = scope.owner();
        let snapshot = DependenciesSnapshot::read(self, &key, private).await?;
        if !snapshot.live {
            return Ok(());
        }
        let rows = self.bot_directory(private).await?;
        let directory_version = rows
            .first()
            .map(|v| v["directory_version"].clone())
            .unwrap_or_default();
        let (peers, _) = context::directory(rows, bot, &masks);
        let skills = masked_skills(&masks);
        let memory = if snapshot.simple && scope.caller.permits("memory.find") {
            Some(masks.redact(&self.prompt_memory(bot, !private).await?))
        } else {
            None
        };
        if peers.to_string().len()
            + skills.to_string().len()
            + memory.as_ref().map_or(0, String::len)
            > MAX_BYTES
        {
            return Ok(());
        }
        set_slot(Slot::Ready(Box::new(Entry {
            key,
            masks: Arc::downgrade(&masks),
            digest: snapshot.digest,
            directory_version,
            peers,
            skills,
            memory,
            private_search: private && scope.caller.permits("memory.find"),
        })));
        Ok(())
    }
}

pub(super) async fn current(
    tx: &mut PgWrite,
    conversation: &str,
    bot: &str,
    scope: &context::Audience,
    epoch: i64,
    masks: &Arc<Masks>,
) -> Result<Option<Hit>> {
    let Ok(Slot::Ready(entry)) = SLOT.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        if matches!(*slot, Slot::Ready(_)) {
            std::mem::replace(&mut *slot, Slot::Cold)
        } else {
            Slot::Disabled
        }
    }) else {
        return Ok(None);
    };
    if Key::new(tx, conversation, bot, scope, epoch).as_ref() != Some(&entry.key)
        || !entry.masks.ptr_eq(&Arc::downgrade(masks))
    {
        return Ok(None);
    }
    let snapshot = DependenciesSnapshot::read(tx, &entry.key, scope.owner()).await?;
    if !snapshot.live
        || entry.digest != snapshot.digest
        || (entry.memory.is_some() && !snapshot.simple)
    {
        return Ok(None);
    }
    let status = json!({"directory_version":entry.directory_version,"peers":snapshot.status});
    let hit = Hit {
        digest: snapshot.digest,
        peers: entry.peers.clone(),
        status: masks.mask_deep(&status).0,
        skills: entry.skills.clone(),
        memory: entry.memory.clone(),
    };
    set_slot(Slot::Ready(entry));
    Ok(Some(hit))
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
