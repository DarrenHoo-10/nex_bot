use super::*;
use futures_util::{StreamExt, TryStreamExt, stream as futures};
use zeroize::Zeroizing;

const AUTH: &str = "login or session mismatch";
const ROUTE: &str = "workspace route mismatch";
const TODO: &str = "todo readback mismatch";
const CLI: &str = "device or session list mismatch";
const VOICE: &str = "dictation handshake failed";

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Process {
    Healthy,
    Disabled,
    Stopped,
    Starting,
    Unhealthy,
    Unknown,
}
#[derive(Deserialize, PartialEq, Eq)]
struct Measurement {
    listener_pid: u32,
    traffic: Traffic,
    public_writer: Traffic,
    primary_writer: Traffic,
    node: Process,
    workspace: Process,
    gateway: Process,
    postgres: Process,
    permit_live: bool,
    node_tasks: u64,
    node_outbox: u64,
    node_unknown: u64,
    wrong_routes: u64,
    dual_writers: u64,
}
impl Measurement {
    fn verify(&self, ctx: &Context, action: Action) -> Result<()> {
        use Process::{Disabled, Healthy};
        let gateway = self.traffic == Traffic::Gateway;
        let hold = self.primary_writer == Traffic::Hold;
        require(
            self.listener_pid > 1
                && ctx.listener_pid.is_none_or(|p| p == self.listener_pid)
                && ctx.traffic.unwrap_or(Traffic::Gateway) == self.traffic
                && self.public_writer == self.traffic
                && (self.primary_writer == self.traffic || gateway && hold)
                && self.permit_live == gateway
                && self.node == Healthy
                && self.gateway == if gateway { Healthy } else { Disabled }
                && self.workspace == if gateway && !hold { Healthy } else { Disabled }
                && (!gateway || self.postgres == Healthy)
                && (action != Action::Observe || !hold)
                && self.wrong_routes == 0
                && self.dual_writers == 0,
            ROUTE,
        )
    }
    fn health(&self, ctx: &Context, count: u32, denied: u32) -> Value {
        json!({"cut_id":ctx.cut_id,"epoch":ctx.epoch,"observed_ms":now(),
            "gateway":self.gateway,"workspace":self.workspace,"postgres":self.postgres,"node":self.node,
            "traffic":self.traffic,"primary_writer":self.primary_writer,"public_writer":self.public_writer,
            "node_tasks":self.node_tasks,"node_outbox":self.node_outbox,"node_unknown":self.node_unknown,
            "permit_live":self.permit_live,"other_accounts_healthy":count,"quarantined_accounts_denied":denied})
    }
}

pub(super) async fn check(client: &Local<'_>, action: Action) -> Result<Value> {
    let ctx = client.ctx;
    let before: Measurement = client.call("measure", ctx.wid, json!({})).await?;
    before.verify(ctx, action)?;
    let hold = before.primary_writer == Traffic::Hold;
    let count = futures::iter(ctx.accounts.clone())
        .map(move |(wid, dir)| async move { legacy(client, wid, &dir).await })
        .buffer_unordered(8)
        .try_fold(0_u32, |n, ()| async move { n.checked_add(1).ok_or(INPUT) })
        .await?;
    let denied = futures::iter(ctx.quarantined_accounts.clone())
        .map(move |(wid, dir)| async move { quarantine(client, wid, &dir).await })
        .buffer_unordered(8)
        .try_fold(0_u32, |n, ()| async move { n.checked_add(1).ok_or(INPUT) })
        .await?;
    if hold {
        let status: u16 = client.call("primary-status", ctx.wid, json!({})).await?;
        require(status == 503, ROUTE)?;
    } else {
        primary(client, action).await?;
    }
    // Observe's post-delete resource check already took a fresh sample.
    if action != Action::Observe {
        client.invalidate_sample().await;
    }
    let after: Measurement = client.call("measure", ctx.wid, json!({})).await?;
    after.verify(ctx, action)?;
    require(
        before.listener_pid == after.listener_pid && before.primary_writer == after.primary_writer,
        ROUTE,
    )?;
    Ok(if action == Action::Observe {
        Value::Bool(true)
    } else {
        after.health(ctx, count, denied)
    })
}

async fn observe(client: &Local<'_>) -> Result<()> {
    #[derive(Deserialize)]
    struct Resources {
        snapshot: String,
        legacy_primary_handles: u64,
        usage: BTreeMap<String, u64>,
        limits: BTreeMap<String, u64>,
    }
    let r: Resources = client.call("resources", client.ctx.wid, json!({})).await?;
    require(
        Some(&r.snapshot) == client.ctx.snapshot.as_ref()
            && r.legacy_primary_handles == 0
            && !r.limits.is_empty()
            && r.usage.len() == r.limits.len()
            && r.limits.iter().all(|(name, limit)| {
                !name.is_empty() && *limit > 0 && r.usage.get(name).is_some_and(|v| v <= limit)
            }),
        "frozen primary or resource limit violation",
    )
}

async fn quarantine(client: &Local<'_>, wid: Uuid, directory: &str) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        request_id: Uuid,
        directory: String,
        read_denied: bool,
        write_denied: bool,
    }
    let id = Uuid::new_v4();
    let proof: Refusal = client
        .call(
            "quarantined",
            wid,
            json!({"directory":directory,"request_id":id}),
        )
        .await?;
    require(
        proof.request_id == id
            && proof.directory == directory
            && proof.read_denied
            && proof.write_denied,
        ROUTE,
    )
}

async fn legacy(client: &Local<'_>, wid: Uuid, directory: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Receipt {
        request_id: Uuid,
        origin: String,
        status: u16,
        healthy: bool,
        authenticated: bool,
        imported: u64,
    }
    let request = Uuid::new_v4();
    let reply: Receipt = client
        .call(
            "legacy",
            wid,
            json!({"directory":directory,"request_id":request}),
        )
        .await?;
    require(
        reply.request_id == request
            && reply.origin == "node"
            && reply.status == 401
            && reply.healthy
            && !reply.authenticated
            && client.frozen.get(&wid) == Some(&reply.imported),
        ROUTE,
    )
}

async fn primary(client: &Local<'_>, action: Action) -> Result<()> {
    let wid = client.ctx.wid;
    #[derive(Deserialize)]
    struct Grant {
        session: String,
        expires_ms: i64,
    }
    let grant: Grant = client.call("open", wid, json!({})).await?;
    let key = Zeroizing::new(grant.session);
    let details = || json!({"session":key.as_str()});
    require(
        !key.is_empty() && (1..=600_000).contains(&grant.expires_ms.saturating_sub(now())),
        AUTH,
    )?;
    // The private adapter reports counts, never user conversations or names.
    #[derive(Deserialize)]
    struct State {
        sessions: u64,
        conversations: u64,
        devices: u64,
        online: u64,
        connected: u64,
    }
    let state: State = client.call("read", wid, details()).await?;
    require(
        state.online == state.connected && state.online <= state.devices,
        CLI,
    )?;
    let _ = (state.sessions, state.conversations);
    let status: u16 = client.call("dictation", wid, details()).await?;
    require(status == 101, VOICE)?;
    if action == Action::Observe {
        observe(client).await?;
        #[derive(Deserialize)]
        struct Todo {
            id: String,
            done: bool,
            cursor: i64,
            boot: Uuid,
        }
        let created: Todo = client.call("todo-create", wid, details()).await?;
        require(
            created.id == client.marker()
                && created.done
                && created.cursor > 0
                && !created.boot.is_nil(),
            TODO,
        )?;
        let event: Todo = client.call("events", wid, details()).await?;
        require(
            event.id == created.id
                && event.done
                && event.cursor == created.cursor
                && event.boot == created.boot,
            TODO,
        )?;
        #[derive(Deserialize)]
        struct Removal {
            id: String,
            remaining_rows: u64,
        }
        let removed: Removal = client.call("todo-delete", wid, details()).await?;
        require(
            removed.id == created.id && removed.remaining_rows == 0,
            TODO,
        )?;
        client.invalidate_sample().await;
        observe(client).await?;
    }
    Ok(())
}
