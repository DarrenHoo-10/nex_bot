use super::*;
use core_store::domains::memory::{JournalResult, MemoryProgress};
use tokio::{
    fs,
    io::AsyncWriteExt,
    sync::{Mutex, OwnedMutexGuard},
    time::Instant,
};

/// Only journal publishers serialize. Readers always use the committed
/// per-plan SQL barriers, including before a publisher's first rename.
#[derive(Default)]
pub struct JournalState {
    pub(super) publisher: Arc<Mutex<()>>,
    loaded: std::sync::atomic::AtomicBool,
}
use std::sync::atomic::Ordering;

async fn journal(config: &Config) -> Result<Journal> {
    match fs::read_to_string(&config.journal).await {
        Ok(v) => config.cipher.decrypt_json(&v),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(_) => Err(CoreError::Internal),
    }
}
/// The only stage that can fail before we commit a barrier. A temporary
/// file is never a journal and is never replayed.
pub(super) async fn prepare(config: &Config, entries: &Journal) -> Result<PathBuf> {
    let encrypted = config.cipher.encrypt_json(entries)?;
    let temp = config
        .journal
        .with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temp).await.map_err(|_| CoreError::Internal)?;
    let result = async {
        file.write_all(encrypted.as_bytes()).await?;
        file.sync_all().await
    }
    .await;
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(&temp).await;
        return Err(CoreError::Internal);
    }
    Ok(temp)
}
/// If the caller times out, the blocking writer still owns the workspace
/// journal mutex through rename and directory sync. Ambiguous failures leave
/// their SQL intent intact for replay, never unlocking a different generation.
pub(super) async fn publish(
    config: &Config,
    guard: OwnedMutexGuard<()>,
    temp: PathBuf,
) -> Result<(OwnedMutexGuard<()>, bool)> {
    let target = config.journal.clone();
    tokio::task::spawn_blocking(move || {
        if std::fs::rename(&temp, &target).is_err() {
            if matches!(temp.try_exists(), Ok(true)) {
                let _ = std::fs::remove_file(temp);
                return Ok((guard, false));
            }
            return Err(CoreError::UnknownEffect);
        }
        #[cfg(unix)]
        std::fs::File::open(target.parent().ok_or(CoreError::Internal)?)
            .and_then(|d| d.sync_all())
            .map_err(|_| CoreError::UnknownEffect)?;
        Ok((guard, true))
    })
    .await
    .map_err(|_| CoreError::UnknownEffect)?
}

pub(crate) async fn recover(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    config: &Config,
) -> Result<()> {
    let state = &config.journal_state;
    let Ok(mut guard) = state.publisher.clone().try_lock_owned() else {
        return Ok(());
    };
    let mut staged = store.read(ctx).await?.memory_intents().await?;
    if !staged.is_empty() {
        // Wait for an in-flight Unpublished commit before reconstructing
        // the journal. Keep the publisher lock, never a SQL lock, over I/O.
        let mut tx = store.write(ctx, fence).await?;
        staged = tx.memory_intents().await?;
        tx.commit().await?;
    }
    let initial = !state.loaded.load(Ordering::Acquire);
    if !initial && staged.is_empty() {
        return Ok(());
    }
    let mut entries = journal(config).await?;
    let on_disk = entries.len();
    for pending in &staged {
        if let Some(old) = entries.iter().find(|e| e.id == pending.id) {
            if json!(&old.plan) != json!(&pending.plan) {
                return Err(CoreError::Conflict);
            }
        } else {
            entries.push(pending.clone());
        }
    }
    if entries.len() != on_disk {
        let temp = prepare(config, &entries).await?;
        let (locked, published) = publish(config, guard, temp).await?;
        if !published {
            return Err(CoreError::Internal);
        }
        guard = locked;
    }
    // An interrupted publisher may have renamed the file but not synced its
    // directory. Reconfirm durability without replacing the journal again.
    #[cfg(unix)]
    if !staged.is_empty() && entries.len() == on_disk {
        fs::File::open(config.journal.parent().ok_or(CoreError::Internal)?)
            .await
            .map_err(|_| CoreError::UnknownEffect)?
            .sync_all()
            .await
            .map_err(|_| CoreError::UnknownEffect)?;
    }
    if !staged.is_empty() {
        store
            .register_result(ctx, fence, &JournalResult::Published(&staged))
            .await?;
    }
    // A restored database may predate some files. Rebuild missing barriers
    // independently of confirmations, without reopening completed work.
    if initial {
        for entry in &entries[..on_disk] {
            let mut tx = store.write(ctx, fence).await?;
            tx.replay_memory_entry(entry, config.chat.as_deref(), config.erasers.as_deref())
                .await?;
            tx.commit().await?;
        }
    }
    state.loaded.store(true, Ordering::Release);
    drop(guard);
    Ok(())
}

pub async fn forget(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    config: &Config,
    v: &Value,
) -> Result<Value> {
    let guard = config.journal_state.publisher.clone().lock_owned().await;
    let review = store.read(ctx).await?.review_forget(OWNER, v).await?;
    let entry = review.entry().clone();
    let mut entries = journal(config).await?;
    entries.push(entry.clone());
    let temp = prepare(config, &entries).await?;
    let staged = async {
        let mut tx = store.write(ctx, fence).await?;
        tx.stage_reviewed_forget(&review, config.chat.as_deref(), config.erasers.as_deref())
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(err) = staged {
        let _ = fs::remove_file(temp).await;
        return Err(err);
    }
    let guard = match publish(config, guard, temp).await {
        Ok((guard, true)) => guard,
        Ok((_guard, false)) => {
            // D07 may already have destroyed content. Keep this intent
            // for recovery rather than lifting the D27 fence on its own.
            if !entry.plan.tasks.is_empty()
                || !entry.plan.messages.is_empty()
                || !entry.plan.bots.is_empty()
            {
                return Err(CoreError::UnknownEffect);
            }
            store
                .register_result(ctx, fence, &JournalResult::Unpublished(&entry))
                .await?;
            return Err(CoreError::Internal);
        }
        Err(e) => return Err(e),
    };
    store
        .register_result(
            ctx,
            fence,
            &JournalResult::Published(std::slice::from_ref(&entry)),
        )
        .await?;
    drop(guard);
    let first = async {
        let mut tx = store.write(ctx, fence).await?;
        let response = tx
            .apply_forget(
                OWNER,
                &entry.id,
                config.chat.as_deref(),
                config.erasers.as_deref(),
            )
            .await?;
        tx.commit().await?;
        Ok::<_, CoreError>(response)
    }
    .await;
    match first {
        Ok(response) => Ok(response),
        Err(CoreError::StaleFence) => Err(CoreError::StaleFence),
        Err(error) => {
            // Publication already succeeded. The aborted first write is gone.
            let mut retry = store.write(ctx, fence).await?;
            retry.defer_forget_page(&entry.id, 0, &error).await?;
            retry.commit().await?;
            Ok(
                json!({"id":entry.id,"status":"cleaning","documents":entry.plan.documents.len(),
                "messages":entry.plan.messages.len(),"workspaceMemories":entry.plan.workspace_memories.len(),"kbBooks":entry.plan.kb_books.len()}),
            )
        }
    }
}

// Limit provider calls without cancelling a registration that has already
// received a result. The store owns its retry budget inside the drain scope.
async fn embed_pool(
    lookup: &Search<'_>,
    run: &jobs::Run,
    pool: Pool,
    deadline: Instant,
) -> Result<()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(CoreError::Timeout);
    }
    let prepared = Providers::timeout_at(
        deadline.min(now + Duration::from_secs(2)),
        lookup.prepare_embeddings(pool, 8),
    )
    .await
    .map_err(|_| CoreError::Timeout)??;
    if prepared.has_rows() {
        let _receipt = run.db_permit("memory.due").await?;
        lookup.register_embeddings(&run.fence, &prepared).await?;
    }
    Ok(())
}

async fn pump(run: jobs::Run) -> Result<Option<Instant>> {
    let permit = run.db_permit("memory.due").await?;
    let config = run.state.service::<Config>()?;
    let store = run.state.store()?;
    let ctx = &run.context;
    let fence = &run.fence;
    if recover(store, ctx, fence, &config).await.is_err() {
        eprintln!("memory.due: journal replay deferred");
    }
    let pending = store.read(ctx).await?.pending_forget_pages().await?;
    let mut backlog = pending.len() == 16;
    if !pending.is_empty() {
        for (key, observed) in pending {
            let page = async {
                let mut tx = store.write(ctx, fence).await?;
                let progress = tx
                    .apply_forget(
                        OWNER,
                        &key,
                        config.chat.as_deref(),
                        config.erasers.as_deref(),
                    )
                    .await?;
                tx.commit().await?;
                Ok::<_, CoreError>(progress["status"] == "cleaning" && progress["phase"] != "chat")
            }
            .await;
            match page {
                Ok(more) => backlog |= more,
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(error) => {
                    let mut retry = store.write(ctx, fence).await?;
                    retry.defer_forget_page(&key, observed, &error).await?;
                    retry.commit().await?;
                    eprintln!("memory.due: forget replay failed");
                }
            }
        }
        if backlog {
            return Ok(Some(Instant::now()));
        }
    }
    if matches!(run.phase, jobs::Phase::Recover) {
        return Ok(Some(Instant::now()));
    }
    // Handoffs and terminal reviews must run even without an enabled model.
    let maintenance = store.read(ctx).await?.review_maintenance(OWNER).await?;
    if let Some(page) = maintenance {
        let mut tx = store.write(ctx, fence).await?;
        tx.maintain_reviews(OWNER, &page).await?;
        tx.commit().await?;
    }
    let bots = store.read(ctx).await?.memory_candidates(OWNER).await?;
    let mut allowed = Vec::new();
    let mut moved = 0;
    let mut scanned = false;
    let mut busy = 0;
    let mut spent = Duration::ZERO;
    let mut last = None;
    let mut full = false;
    for (bot, missing) in &bots {
        last = Some(bot);
        let mut retries = 0;
        // Each committed migration transition gets a new snapshot. A stale
        // selection may be replaced once, never replayed after submission.
        for _ in 0..6 {
            let mut read = store.read(ctx).await?;
            match config.ports.allowed(&mut read, bot).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(_) => {
                    eprintln!("memory.due: permission check deferred");
                    break;
                }
            }
            if *missing && retries == 0 && allowed.last() != Some(bot) {
                drop(read);
                let mut tx = store.write(ctx, fence).await?;
                tx.ensure_memory_progress(OWNER, bot).await?;
                tx.commit().await?;
                read = store.read(ctx).await?;
            }
            let started = Instant::now();
            let prepared = read.prepare_memory(OWNER, bot).await;
            spent += started.elapsed();
            let plan = match prepared {
                Ok(plan) => plan,
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(_) => {
                    eprintln!("memory.due: candidate read deferred");
                    break;
                }
            };
            drop(read);
            if allowed.last() != Some(bot) {
                allowed.push(bot.clone())
            }
            let Some(plan) = plan else { break };
            let started = Instant::now();
            let submitted = async {
                let mut tx = store.write(ctx, fence).await?;
                let progress = tx.schedule_memory(OWNER, &*config.ports, plan).await?;
                full |= tx.batch_full();
                tx.commit().await?;
                Ok::<_, CoreError>(progress)
            }
            .await;
            spent += started.elapsed();
            match submitted {
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(CoreError::Busy | CoreError::Timeout) | Ok(MemoryProgress::Busy) => busy += 1,
                Err(error) => return Err(error),
                Ok(MemoryProgress::Moved) => moved += 1,
                // Never feed a 32-page continuation into the immediate
                // six-transition retry loop. Rotate the bot window first.
                Ok(MemoryProgress::Scanned) => scanned = true,
                Ok(MemoryProgress::Continue) => {
                    moved += 1;
                    if !full && spent < Duration::from_millis(800) {
                        continue;
                    }
                }
                Ok(MemoryProgress::Retry)
                    if retries == 0 && !full && spent < Duration::from_millis(800) =>
                {
                    retries += 1;
                    continue;
                }
                Ok(MemoryProgress::Idle | MemoryProgress::Retry) => {}
            }
            break;
        }
        if full || busy >= 3 || spent >= Duration::from_millis(800) {
            full = true;
            break;
        }
    }
    if let Some(bot) = last {
        let mut tx = store.write(ctx, fence).await?;
        tx.memory_visited(OWNER, bot).await?;
        tx.commit().await?;
    }
    if full {
        return Ok(Some(
            Instant::now()
                + if moved > 0 {
                    Duration::ZERO
                } else {
                    Duration::from_secs(1)
                },
        ));
    }
    drop(permit);
    let _effects = run.effect_permit().await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let embeddings = async {
        let providers = tokio::time::timeout_at(deadline, async {
            Providers::load(&mut store.read(ctx).await?, OWNER, &config).await
        })
        .await
        .map_err(|_| CoreError::Timeout)??;
        let providers = providers.measured(store, ctx, "workspace", "background");
        if providers.model().is_some() {
            let lookup = Search {
                store,
                ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            };
            for pool in [Pool::Note, Pool::Document] {
                if embed_pool(&lookup, &run, pool, deadline).await.is_err() {
                    eprintln!("memory.due: embedding pool unavailable");
                }
            }
            for bot in allowed.iter().take(2) {
                let lookup = Search {
                    store,
                    ctx,
                    reader: Reader {
                        owner: OWNER,
                        bot,
                        public: false,
                        search_allowed: true,
                    },
                    providers: &providers,
                };
                for pool in [Pool::Memory, Pool::Episode] {
                    if embed_pool(&lookup, &run, pool, deadline).await.is_err() {
                        eprintln!("memory.due: embedding pool unavailable");
                    }
                }
            }
        }
        Ok::<_, CoreError>(())
    };
    if embeddings.await.is_err() {
        eprintln!("memory.due: embedding cycle deferred");
    }
    Ok(Some(
        Instant::now()
            + if moved > 0 {
                Duration::ZERO
            } else if scanned {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(5)
            },
    ))
}
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "memory.due",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &["memory.due", core_store::postgres::topics::MEMORY],
        run: |run| Box::pin(pump(run)),
    },
    health::JOB,
];
