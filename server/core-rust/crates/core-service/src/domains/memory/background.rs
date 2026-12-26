use super::*;
use std::sync::atomic::Ordering;
use tokio::{fs, io::AsyncWriteExt, time::Instant};

async fn journal(config: &Config) -> Result<Option<String>> {
    match fs::read_to_string(&config.journal).await {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(CoreError::Internal),
    }
}
async fn append(config: &Config, entry: JournalEntry) -> Result<JournalEntry> {
    let mut entries: Journal = match journal(config).await? {
        Some(text) => config.cipher.decrypt_json(&text)?,
        None => Vec::new(),
    };
    entries.push(entry);
    let encrypted = config.cipher.encrypt_json(&entries)?;
    let temp = config
        .journal
        .with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut f = options.open(&temp).await.map_err(|_| CoreError::Internal)?;
    f.write_all(encrypted.as_bytes())
        .await
        .map_err(|_| CoreError::Internal)?;
    f.sync_all().await.map_err(|_| CoreError::Internal)?;
    drop(f);
    fs::rename(&temp, &config.journal)
        .await
        .map_err(|_| CoreError::Internal)?;
    #[cfg(unix)]
    fs::File::open(config.journal.parent().ok_or(CoreError::Internal)?)
        .await
        .map_err(|_| CoreError::Internal)?
        .sync_all()
        .await
        .map_err(|_| CoreError::Internal)?;
    entries.pop().ok_or(CoreError::Internal)
}
pub async fn forget(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    config: &Config,
    v: &Value,
) -> Result<Value> {
    let mut tx = store.write(ctx, fence).await?;
    tx.lock_workflow().await?;
    let plan = tx.memory_preview(OWNER, v).await?;
    if string(v, "revision") != plan.revision {
        return Err(error("清理范围已变化，请重新预览"));
    }
    let id = Uuid::new_v4().to_string();
    config.ready.store(false, Ordering::Release);
    let entry = append(
        config,
        JournalEntry {
            id: id.clone(),
            plan,
        },
    )
    .await?;
    tx.queue_forget(&entry).await?;
    // First make the per-source read barrier durable. A failed cleanup
    // leaves this plan pending, never a false completion or a global outage.
    tx.commit().await?;
    config.ready.store(true, Ordering::Release);
    let mut tx = store.write(ctx, fence).await?;
    let response = tx
        .apply_forget(
            OWNER,
            &id,
            Some(config.chat.as_deref().ok_or(CoreError::MissingService)?),
            config.erasers.as_deref(),
        )
        .await?;
    tx.commit().await?;
    Ok(response)
}
async fn pump(run: jobs::Run) -> Result<Option<Instant>> {
    let config = run.state.service::<Config>()?;
    let store = run.state.store()?;
    let ctx = &run.context;
    let fence = &run.fence;
    let mut tx = store.write(ctx, fence).await?;
    tx.lock_workflow().await?;
    if (matches!(run.phase, jobs::Phase::Recover) || !config.ready.load(Ordering::Acquire))
        && let Some(data) = journal(&config).await?
    {
        tx.import_forget_journal(&config.cipher, &data).await?;
    }
    let pending = tx.pending_forget().await?;
    tx.commit().await?;
    config.ready.store(true, Ordering::Release);
    let backlog = pending.len() == 16;
    if !pending.is_empty() {
        for key in pending {
            let mut tx = store.write(ctx, fence).await?;
            match tx
                .apply_forget(
                    OWNER,
                    &key,
                    Some(config.chat.as_deref().ok_or(CoreError::MissingService)?),
                    config.erasers.as_deref(),
                )
                .await
            {
                Ok(_) => {
                    tx.commit().await?;
                }
                Err(_) => {
                    drop(tx);
                    let mut retry = store.write(ctx, fence).await?;
                    retry.defer_forget(&key).await?;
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
    let mut tx = store.write(ctx, fence).await?;
    let bots = tx.memory_due(OWNER).await?;
    tx.commit().await?;
    let mut allowed = Vec::new();
    for bot in &bots {
        if config
            .ports
            .allowed(&mut store.read(ctx).await?, bot)
            .await?
        {
            allowed.push(bot.clone());
        }
    }
    let mut tx = store.write(ctx, fence).await?;
    let moved = tx.memory_batch(OWNER, &*config.ports, &allowed).await?;
    tx.commit().await?;
    let embeddings = async {
        let providers = Providers::load(&mut store.read(ctx).await?, OWNER, &config).await?;
        if providers.model().is_some() {
            let lookup = Search {
                store,
                ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            };
            for pool in [Pool::Note, Pool::Document] {
                if lookup.embed(fence, pool, 8).await.is_err() {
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
                    if lookup.embed(fence, pool, 8).await.is_err() {
                        eprintln!("memory.due: embedding pool unavailable");
                    }
                }
            }
        }
        Ok::<_, CoreError>(())
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(15), embeddings).await,
        Ok(Ok(()))
    ) {
        eprintln!("memory.due: embedding cycle deferred");
    }
    Ok(Some(
        Instant::now()
            + if moved > 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(5)
            },
    ))
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "memory.due",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    run: |run| Box::pin(pump(run)),
}];
