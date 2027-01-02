use crate::http::{AppState, jobs};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::teams::{Sessions, Snapshot, TOPIC},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx};
use core_wire::domains::teams::TeamCall;
use serde_json::{Value, json};
use std::time::Duration;

mod bridge;
mod git;
mod results;
mod routes;
pub(crate) use results::dispatch_reply;
pub mod shots;
pub use routes::{BotTeams, ROUTES, TeamLogins};
pub struct Teams(pub Box<dyn Sessions>);

/// Called by D25 outside the socket reader. D25 must discard the reply if
/// the link generation changed while this future was pending.
pub async fn team_frame(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: &TeamCall,
    facts: &Snapshot,
) -> Value {
    match handle(state, ctx, fence, call, facts).await {
        Ok(v) => call.reply(&v),
        Err(error) if call.command == "board" || core_domain::domains::teams::read_only(&call.command) => {
            call.reply(&json!({"ok":false,"error":error.public().message}))
        }
        Err(_) => call.reply(&json!({
            "ok":false,"status":"unknown","uncertain":true,
            "error":format!("持久幂等收据不可用（requestId: {}），已拒绝执行写入；请稍后运行 `nex status` 核对。",call.request().unwrap_or_default())
        })),
    }
}
// A caller can wait for a row lock while its device is replaced.
// Re-read the synchronous D25 view after acquisition without doing device IO.
fn current_directory(
    state: &AppState,
    ctx: &WorkspaceContext,
    facts: &Snapshot,
) -> Result<Snapshot> {
    refresh_caller(facts, state.service::<Teams>()?.0.snapshot(ctx)?)
}

fn refresh_caller(facts: &Snapshot, current: Snapshot) -> Result<Snapshot> {
    let caller = current
        .sessions
        .get(&facts.key)
        .ok_or(core_domain::CoreError::Forbidden)?;
    let generation = facts.generation.ok_or(core_domain::CoreError::Forbidden)?;
    if !facts.current_link
        || caller["generation"] != json!(generation)
        || caller["online"] != true
        || caller["synced"] != true
        || caller["state"] == "stopped"
        || caller["archived"] == true
        || caller["hidden"] == true
        || facts.sessions.get(&facts.key).is_none_or(|before| {
            before["generation"] != caller["generation"]
                || before["sessionGeneration"] != caller["sessionGeneration"]
                || before["nativeGeneration"] != caller["nativeGeneration"]
                || before["accountId"] != caller["accountId"]
        })
    {
        return Err(core_domain::CoreError::Forbidden);
    }
    Ok(Snapshot {
        sessions: current.sessions,
        devices: current.devices,
        synced: current.synced,
        automation_paused: facts.automation_paused || current.automation_paused,
        ..facts.clone()
    })
}

async fn handle(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: &TeamCall,
    facts: &Snapshot,
) -> Result<Value> {
    let cipher = state.service::<WorkspaceCipher>()?;
    if core_domain::domains::teams::read_only(&call.command) {
        let store = state.store()?;
        let mut read = store.read(ctx).await?;
        let current;
        let facts = if read.team_revival_needed(call, facts).await? {
            drop(read);
            let mut tx = store.write(ctx, fence).await?;
            current = current_directory(state, ctx, facts)?;
            tx.team_revive_self(call, &current).await?;
            tx.commit().await?;
            read = store.read(ctx).await?;
            &current
        } else {
            facts
        };
        return read
            .team_read(call, facts, &cipher, fence.owner_boot())
            .await;
    }
    let mut refreshed;
    let facts = if call.command == "decide"
        && call.args["decision"] == "accept"
        && facts.current_link
        && call
            .r#ref
            .as_ref()
            .is_some_and(|r| facts.key == format!("{}:{r}", facts.device))
    {
        refreshed = facts.clone();
        git::refresh(
            state,
            ctx,
            &mut refreshed,
            Some((
                &facts.key,
                call.args["worker"].as_str().unwrap_or_default(),
                call.args["assignmentId"].as_str().unwrap_or_default(),
            )),
        )
        .await?;
        &refreshed
    } else {
        facts
    };
    let mut tx = state.store()?.write(ctx, fence).await?;
    let current;
    let facts = if matches!(call.command.as_str(), "send" | "reply" | "board" | "task")
        || tx.team_revival_needed(call, facts).await?
    {
        current = current_directory(state, ctx, facts)?;
        &current
    } else {
        facts
    };
    // The store retries only rolled-back attempts. If the commit reply
    // was lost, consult the durable receipt once without claiming work.
    let mut result = tx.team_call(call, facts, &cipher).await?;
    if let Err(error) = tx.commit().await {
        if matches!(
            error,
            CoreError::Internal | CoreError::Busy | CoreError::Timeout | CoreError::Conflict
        ) && core_domain::domains::teams::mutating(&call.command)
            && let Some(saved) = state
                .store()?
                .read(ctx)
                .await?
                .team_result(call, facts)
                .await?
        {
            return Ok(saved);
        }
        if call.command == "board" && call.args["action"] != "read" && result["ok"] == true {
            return Ok(json!({"ok":false,"status":"unknown","uncertain":true,
                "error":"团队板写入结果未确认，请用 `nex board read` 核对后再操作。"}));
        }
        return Err(error);
    }
    if result["uncertain"] == true
        && call.args["_receiptOnly"] != true
        && matches!(call.command.as_str(), "start" | "wake" | "approve" | "send")
    {
        for _ in 0..3 {
            let socket = facts.generation.ok_or(core_domain::CoreError::Forbidden)?;
            let progressed = drain(state, ctx, fence, false, Some((call, socket)))
                .await
                .unwrap_or(false);
            let mut tx = state.store()?.read(ctx).await?;
            if let Some(final_result) = tx.team_result(call, facts).await? {
                result = final_result;
            }
            if result["uncertain"] != true || !progressed {
                break;
            }
        }
    }
    Ok(result)
}
async fn drain(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    lookup: bool,
    inline: Option<(&TeamCall, uuid::Uuid)>,
) -> Result<bool> {
    let sessions = state.service::<Teams>()?;
    let cipher = state.service::<WorkspaceCipher>()?;
    let store = state.store()?;
    let mut tx = store.write(ctx, fence).await?;
    let facts = sessions.0.snapshot(ctx)?;
    let paused = facts.automation_paused || !facts.synced;
    let next = match inline {
        Some((call, _)) => tx.team_claim_call(&cipher, call, paused).await?,
        None => {
            tx.team_claim_background(&cipher, lookup, paused, &facts)
                .await?
        }
    };
    if state.shutdown.is_cancelled() {
        // Drop the uncommitted claim before any device operation can start.
        return Ok(false);
    }
    tx.commit().await?;
    let Some(job) = next else { return Ok(false) };
    store.validate(ctx, fence).await?;
    let result = bridge::invoke(
        state,
        ctx,
        fence,
        &job.operation,
        job.lookup(),
        inline.map(|(_, socket)| socket),
    )
    .await?;
    // Never retry the claim or device call on a lost COMMIT response.
    let record = job.registration(&cipher, &result);
    store.register_result(ctx, fence, &record).await?;
    Ok(true)
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: TOPIC,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    wake_topics: &[TOPIC, core_store::postgres::topics::OUTBOX],
    run: |run| {
        Box::pin(async move {
            let sessions = run.state.service::<Teams>()?;
            let mut facts = sessions.0.snapshot(&run.context)?;
            git::refresh(&run.state, &run.context, &mut facts, None).await?;
            let cipher = run.state.service::<WorkspaceCipher>()?;
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            tx.recover_effects().await?;
            let current = sessions.0.snapshot(&run.context)?;
            if current.generation != facts.generation || current.sessions != facts.sessions {
                facts.probes.clear();
            }
            facts = Snapshot {
                probes: facts.probes,
                ..current
            };
            let result = tx.team_due_result().await?;
            let more = tx.team_sweep(&cipher, &facts).await?;
            tx.commit().await?;
            let store = run.state.store()?;
            if let Some(mut frames) = store
                .read(&run.context)
                .await?
                .team_updates(&cipher, &facts)
                .await?
            {
                let versions = frames["versions"].take();
                store.validate(&run.context, &run.fence).await?;
                if sessions.0.publish(&run.context, &frames).is_ok() {
                    let mut tx = store.write(&run.context, &run.fence).await?;
                    tx.team_ack_updates(&versions).await?;
                    tx.commit().await?;
                }
            }
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            let lookup = drain(&run.state, &run.context, &run.fence, true, None).await?;
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            let sent = drain(&run.state, &run.context, &run.fence, false, None).await?;
            if let Some(plan) = result {
                let hub = run.state.service::<crate::domains::cli_sessions::Hub>()?;
                let bots = run.state.service::<BotTeams>()?;
                // The durable due time covers cancellation, read failures and
                // commit uncertainty. A retry only reads, never resends.
                tokio::select! {
                    _=run.stop.cancelled()=>return Ok(None),
                    collected=hub.collect_team_result(&run.context,&run.fence,bots.0.as_ref(),&plan)=>{
                        if let Err(err)=collected {
                            eprintln!("CLI team collection deferred ({:?})",err.public().code);
                        }
                    }
                }
            }
            Ok(Some(
                tokio::time::Instant::now()
                    + if sent || lookup || more {
                        Duration::from_millis(1)
                    } else {
                        Duration::from_secs(5)
                    },
            ))
        })
    },
}];

#[cfg(test)]
mod revival_tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn recheck_caller_after_write_wait_rejects_replacement_and_account_change() {
        let socket = Uuid::new_v4();
        let key = "dev:pi:worker";
        let session = json!({"generation":socket,"sessionGeneration":Uuid::new_v4(),
            "accountId":"owner","online":true,"synced":true,"state":"running"});
        let captured = Snapshot {
            generation: Some(socket),
            current_link: true,
            key: key.into(),
            sessions: [(key.to_owned(), session)].into(),
            ..Default::default()
        };
        for (field, value) in [
            ("generation", json!(Uuid::new_v4())),
            ("sessionGeneration", json!(Uuid::new_v4())),
            ("nativeGeneration", json!(Uuid::new_v4())),
            ("accountId", json!("other")),
            ("online", json!(false)),
            ("synced", json!(false)),
            ("state", json!("stopped")),
        ] {
            let mut now = captured.clone();
            now.sessions.get_mut(key).unwrap()[field] = value;
            assert!(refresh_caller(&captured, now).is_err(), "{field}");
        }
        let mut now = captured.clone();
        now.sessions.get_mut(key).unwrap()["state"] = json!("idle");
        assert_eq!(
            refresh_caller(&captured, now).unwrap().sessions[key]["state"],
            "idle"
        );
        let mut absent = captured.clone();
        absent.sessions.clear();
        assert!(refresh_caller(&absent, captured.clone()).is_err());
        assert!(refresh_caller(&captured, absent).is_err());
    }
}
