//! Project every requested section on the caller's snapshot. No second store read.
use super::*;
#[path = "sync_state/approvals.rs"]
mod approvals;
#[path = "sync_state/overview.rs"]
mod overview;
#[path = "sync_state/owner.rs"]
mod owner;
#[path = "sync_state/preview.rs"]
mod preview;
#[path = "sync_state/roster.rs"]
mod roster;
use preview::{clean, report_text, report_title};

use crate::domains::devices::Gateway;
use std::{
    sync::{Mutex, Weak},
    time::{Duration, Instant},
};

pub(super) struct Live {
    devices: overview::Devices,
    workspace: String,
    vault: Arc<VaultKey>,
    catalog: Option<Value>,
    usage: Mutex<Option<(Instant, Value)>>,
}

pub(in crate::compose) fn install(
    state: &http::AppState,
    hub: &domains::cli_sessions::Hub,
    links: &Links,
) -> Result<()> {
    let sync = state.service::<domains::sync_push::Sync>()?;
    let connectors = state.service::<domains::connectors::Connectors>()?;
    let live = Live {
        usage: Mutex::default(),
        workspace: sync.workspace_core_id.clone(),
        devices: overview::Devices::Installed(
            Arc::downgrade(&state.service::<Gateway>()?),
            hub.clone(),
        ),
        vault: state.service()?,
        catalog: Some(core_domain::domains::connectors::catalog(
            &connectors.config,
        )),
    };
    links.live.set(live).map_err(|_| CoreError::Conflict)
}

pub(super) fn project<'a>(
    links: &'a Links,
    tx: &'a mut PgRead,
    selection: &'a sync::Selection,
    client: &'a sync::Client,
    section: sync::Section,
) -> Pending<'a, Value> {
    Box::pin(async move {
        let live = links.live.get().ok_or(CoreError::MissingService)?;
        read(tx, selection, client, section, &links.cipher, live).await
    })
}

async fn read(
    tx: &mut PgRead,
    selection: &sync::Selection,
    client: &sync::Client,
    section: sync::Section,
    cipher: &WorkspaceCipher,
    live: &Live,
) -> Result<Value> {
    use sync::Section::*;
    if !client.owner
        || !matches!(tx.context().principal(), Principal::User(id) if id == &client.user_id)
    {
        return Err(CoreError::Forbidden);
    }
    Ok(match section {
        Approvals => approvals::cards(tx, &live.vault).await?,
        Work => {
            json!({"routines":tx.routines().await?,"occurrences":tx.recent_occurrences().await?})
        }
        Conversations => json!({"conversations":tx.state_conversations().await?}),
        History => {
            json!({"historySeq":tx.state_history_seq(&selection.bot,&selection.conversation).await?})
        }
        Journal => json!({"journal":tx.state_journal().await?}),
        Roster => roster::roster(tx, selection, live).await?,
        Models => {
            let mut state = selection
                .rows
                .models
                .get_or_try_init(|| tx.state_models())
                .await?
                .0
                .clone();
            state["usage"] = live
                .model_usage(tx, selection.view == sync::View::Workspace)
                .await?;
            state
        }
        Overview => overview::overview(tx, cipher, live).await?,
        Owner => owner::fields(tx, selection, live).await?,
        Tasks => json!({"tasks":selection.rows.tasks.get_or_try_init(||tx.state_tasks()).await?}),
        Chat => chat(tx, selection).await?,
        Settings => overview::settings(tx, live).await?,
    })
}

#[cfg(test)]
#[path = "sync_state/tests.rs"]
mod tests;

async fn chat(tx: &mut PgRead, selection: &sync::Selection) -> Result<Value> {
    let mut out = tx.state_jobs().await?;
    out["memories"] = Value::Array(
        tx.memory_state_documents(
            selection.view == sync::View::Full,
            (selection.view == sync::View::Workspace && !selection.bot.is_empty())
                .then_some(selection.bot.as_str()),
        )
        .await?,
    );
    out["delegations"] = json!(tx.state_delegations().await?);
    // Reuse the same bounded task projection and the workspace rule applied
    // to Tasks. Never include plans from an unselected assistant.
    let mut cards =
        json!({"tasks":selection.rows.tasks.get_or_try_init(||tx.state_tasks()).await?});
    selection.filter(&mut cards);
    let mut tasks = cards["tasks"].take();
    let tasks = tasks.as_array_mut().ok_or(CoreError::Internal)?;
    if selection.view == sync::View::Workspace && !selection.bot.is_empty() {
        tasks.retain(|v| v["bot_id"] == selection.bot);
    }
    let ids = tasks
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect::<Vec<_>>();
    let calls = tx.state_plan_calls(&ids).await?;
    out["plans"] = json!(core_store::domains::runtime::state::task_plans(
        tasks, calls
    )?);
    Ok(out)
}

// Like CoreStore.usage, only the compact workspace view may reuse totals.
// The cache belongs to one composition (one workspace), not a global key.
impl Live {
    async fn model_usage(&self, tx: &mut PgRead, compact: bool) -> Result<Value> {
        if compact
            && let Some((at, rows)) = self.usage.lock().map_err(|_| CoreError::Internal)?.as_ref()
            && at.elapsed() < Duration::from_secs(10)
        {
            return Ok(rows.clone());
        }
        let start = Instant::now();
        let totals = Value::Array(tx.model_totals().await?);
        let mut cache = self.usage.lock().map_err(|_| CoreError::Internal)?;
        if cache.as_ref().is_none_or(|(t, _)| *t < start) {
            *cache = Some((start, totals.clone()));
        }
        Ok(totals)
    }
}
