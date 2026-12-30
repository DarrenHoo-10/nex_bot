//! Private first-send projection. The CLI keeps its short rule/ongoing
//! index even if the semantic service is temporarily unavailable.
use super::*;
use core_domain::domains::vault::VaultKey;
use core_store::domains::memory::AgentScope;

const CLI_BUDGET: Duration = Duration::from_millis(1500);
const RANK_BUDGET: Duration = Duration::from_millis(1100);

/// Shared D27 search. A cold provider must not hold the writer, a model
/// lease or a connection. Fall back to lexical results under a separate
/// short budget. A failed search leaves the core prompt intact.
pub(crate) async fn task_references(
    store: &PgStore,
    ctx: &WorkspaceContext,
    config: &Config,
    vault: &VaultKey,
    bot: &str,
    query: &str,
) -> Option<Vec<String>> {
    let retrieve = async |providers: Providers| {
        let search = Search {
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
        let result = search
            .retrieve_with_vault(
                query,
                &[Pool::Memory, Pool::Episode, Pool::Document, Pool::Note],
                &Filter {
                    unified: true,
                    ..Default::default()
                },
                5,
                Some(vault),
            )
            .await?;
        Ok::<_, CoreError>(
            result
                .hits
                .into_iter()
                .map(|hit| hit.row.reference())
                .collect::<Vec<_>>(),
        )
    };
    let ranked = async {
        let mut tx = store.read(ctx).await?;
        let provider =
            Providers::load(&mut tx, OWNER, config)
                .await?
                .measured(store, ctx, bot, "task_recall");
        drop(tx);
        retrieve(provider).await
    };
    match Providers::timeout(Duration::from_millis(1550), ranked).await {
        Ok(Ok(refs)) => Some(refs),
        _ => Providers::timeout(Duration::from_millis(350), retrieve(Providers::default()))
            .await
            .ok()?
            .ok(),
    }
}

pub(crate) async fn first_cli_context(
    state: &AppState,
    ctx: &WorkspaceContext,
    cwd: &str,
    prompt: &str,
    remaining: usize,
) -> String {
    let q = prompt.trim();
    if remaining <= agent::REFERENCE.len()
        || q.is_empty()
        || cwd.trim().is_empty()
        || q.starts_with(['/', '!'])
        || q.starts_with("[NexAgent")
        || q.starts_with("<!--")
        || q.contains("nexbot-memory-context")
        || validate_content("", prompt).is_err()
        || core_domain::domains::approvals::sensitive(prompt)
        || !matches!(ctx.principal(), Principal::User(id) if id == OWNER)
    {
        return String::new();
    }
    Providers::timeout(CLI_BUDGET, cli(state, ctx, cwd, q, remaining))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

async fn cli(
    state: &AppState,
    ctx: &WorkspaceContext,
    cwd: &str,
    q: &str,
    remaining: usize,
) -> Result<String> {
    let store = state.store()?;
    let config = state.service::<Config>()?;
    let vault = state.service::<VaultKey>()?;
    let session = ctx.session().ok_or(CoreError::Forbidden)?;
    let mut tx = store.read(ctx).await?;
    authorize_memory(config.ports.finance(&mut tx, &session.id).await?)?;
    let (epoch, masks) = tx.vault_mask_snapshot(&vault).await?;
    if tx.memory_settings(OWNER).await?["enabled"] != 1 || masks.redact(q) != q {
        return Ok(String::new());
    }
    let project = tx.memory_project(cwd, None, None).await?;
    drop(tx);

    let scope = AgentScope {
        owner: OWNER,
        project: project.as_deref(),
        others: false,
        only: false,
    };
    let args = json!({"query":clip(q,1000),"limit":5});
    let ranked = Providers::timeout(
        RANK_BUDGET,
        agent::find_from(
            store,
            ctx,
            &config,
            &scope,
            &args,
            "cli_first_recall",
            Some(&vault),
        ),
    )
    .await
    .ok()
    .and_then(Result::ok);
    // Re-open after external I/O. Re-resolve the project and load all titles
    // from this final authorized snapshot, never from provider output.
    let mut tx = store.read(ctx).await?;
    authorize_memory(config.ports.finance(&mut tx, &session.id).await?)?;
    if tx.memory_settings(OWNER).await?["enabled"] != 1
        || tx.memory_project(cwd, None, None).await? != project
        || tx.vault_mask_snapshot(&vault).await?.0 != epoch
    {
        return Ok(String::new());
    }
    let headers = tx.auto_titles(OWNER, project.as_deref()).await?;
    let mut related = Vec::new();
    let hits = ranked
        .as_ref()
        .and_then(|r| r["data"]["hits"].as_array())
        .cloned()
        .unwrap_or_default();
    if !hits.is_empty() {
        let ids: Vec<_> = hits.iter().map(|h| string(h, "id").to_owned()).collect();
        let live = tx.agent_recheck(&scope, &ids).await?;
        for hit in hits {
            let Some(row) = live.iter().flatten().find(|row| {
                row.id == hit["id"]
                    && row.version == hit["version"]
                    && row.title == hit["title"]
                    && agent::address(row) == hit["slug"]
            }) else {
                continue;
            };
            let reference = if row.pool == Pool::Note {
                format!("note:{}", row.id)
            } else {
                format!("memory:{}", row.id)
            };
            related.push((reference, row.title.clone()));
        }
    }
    drop(tx);
    Ok(auto_context(&headers, &related, &masks, remaining))
}
