use super::*;
use futures_util::{StreamExt, TryStreamExt, stream as futures};
use reqwest::{
    RequestBuilder, Response,
    header::{CONTENT_TYPE, COOKIE, HeaderValue},
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zeroize::Zeroizing;

const AUTH: &str = "login or session mismatch";
const ROUTE: &str = "workspace route mismatch";
const TODO: &str = "todo readback mismatch";
const CLI: &str = "device or session list mismatch";
const VOICE: &str = "dictation handshake failed";

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Process {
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
    fn health(&self, ctx: &Context, count: u32) -> Value {
        json!({"cut_id":ctx.cut_id,"epoch":ctx.epoch,"observed_ms":now(),
            "gateway":self.gateway,"workspace":self.workspace,"postgres":self.postgres,"node":self.node,
            "traffic":self.traffic,"primary_writer":self.primary_writer,"public_writer":self.public_writer,
            "node_tasks":self.node_tasks,"node_outbox":self.node_outbox,"node_unknown":self.node_unknown,
            "permit_live":self.permit_live,"other_accounts_healthy":count})
    }
}

pub(super) async fn check(client: &Local<'_>, action: Action) -> Result<Value> {
    let ctx = client.ctx;
    client.health().await?;
    let before: Measurement = client.call("measure", ctx.wid, json!({})).await?;
    before.verify(ctx, action)?;
    let hold = before.primary_writer == Traffic::Hold;
    let primary = account(client, ctx.wid, None, hold, action == Action::Observe);
    let legacy = futures::iter(ctx.accounts.iter())
        .map(|(id, name)| account(client, *id, Some(name), false, false))
        .buffer_unordered(8)
        .try_fold(0_u32, |count, _| async move {
            count.checked_add(1).ok_or(INPUT)
        });
    let (main, count) = tokio::try_join!(primary, legacy)?;
    if action == Action::Observe {
        observe(client).await?;
        todo(&main).await?;
        stream::message(&main).await?;
        observe(client).await?;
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
        after.health(ctx, count)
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

pub(super) struct Session<'a> {
    pub client: &'a Local<'a>,
    cookie: HeaderValue,
}

impl Session<'_> {
    pub fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .http
            .get(format!("http://{}{path}", self.client.listener))
            .header(COOKIE, self.cookie.clone())
    }
    async fn post(&self, path: &str, data: Value) -> Result<Value> {
        let response = self
            .client
            .http
            .post(format!("http://{}{path}", self.client.listener))
            .header(COOKIE, self.cookie.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(data.to_string())
            .send()
            .await
            .map_err(|_| TODO)?;
        local::body(response, TODO).await
    }
    async fn dictation(&self) -> Result<()> {
        let mut request = format!(
            "ws://{}{}",
            self.client.listener,
            core_wire::domains::dictation::PATH
        )
        .into_client_request()
        .map_err(|_| VOICE)?;
        request.headers_mut().insert(COOKIE, self.cookie.clone());
        // client_async validates the upgrade on this one connection. No
        // redirects, Start command, binary frame or microphone access.
        let socket = tokio::net::TcpStream::connect(self.client.listener)
            .await
            .map_err(|_| VOICE)?;
        let (mut ws, _) = tokio_tungstenite::client_async(request, socket)
            .await
            .map_err(|_| VOICE)?;
        ws.close(None).await.map_err(|_| VOICE)
    }
}

#[derive(Deserialize)]
struct Grant {
    session_id: String,
    token: String,
    expires_ms: i64,
    isolated: bool,
    observed_online: Vec<String>,
}

async fn account<'a>(
    client: &'a Local<'a>,
    wid: Uuid,
    directory: Option<&String>,
    hold: bool,
    write: bool,
) -> Result<Session<'a>> {
    let grant: Grant = client
        .call(
            "login",
            wid,
            json!({"directory":directory,"isolated":write}),
        )
        .await?;
    let token = Zeroizing::new(grant.token);
    require(
        !grant.session_id.is_empty()
            && grant.isolated == write
            && (1..=60_000).contains(&grant.expires_ms.saturating_sub(now()))
            && (16..=512).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
        AUTH,
    )?;
    let encoded = Zeroizing::new(format!("nex={}", token.as_str()));
    let mut cookie = HeaderValue::from_str(&encoded).map_err(|_| AUTH)?;
    cookie.set_sensitive(true);
    let s = Session { client, cookie };
    let auth: Value = local::body(
        s.get("/api/auth/status").send().await.map_err(|_| AUTH)?,
        AUTH,
    )
    .await?;
    require(
        auth["authenticated"] == true
            && auth["sessionId"] == grant.session_id
            && auth["expiresAt"].as_i64().is_some_and(|v| v > now()),
        AUTH,
    )?;
    let (todos, cli) =
        tokio::try_join!(s.get("/api/todos").send(), s.get("/api/cli-agents").send())
            .map_err(|_| ROUTE)?;
    if hold {
        require(todos.status() == 503 && cli.status() == 503, ROUTE)?;
    } else {
        todo_items(todos).await?;
        let view: Value = local::body(cli, CLI).await?;
        check_cli(&view, &grant.observed_online)?;
        if directory.is_some() {
            // Ask the local authorization layer for the login decision.
            // Never redeem a finance code or contact Stock.
            #[derive(Deserialize)]
            struct Decision {
                status: u16,
            }
            let decision: Decision = client
                .call("finance-login", wid, json!({"session_id":grant.session_id}))
                .await?;
            require(
                decision.status == 403,
                "unexpected legacy finance login result",
            )?;
            s.dictation().await?;
        }
    }
    #[derive(Deserialize)]
    struct Route {
        target: Traffic,
        session_id: String,
        reads: u64,
    }
    let route: Route = client
        .call("route", wid, json!({"session_id":grant.session_id}))
        .await?;
    let target = if hold {
        Traffic::Hold
    } else if directory.is_some() {
        Traffic::Node
    } else {
        client.ctx.traffic.unwrap_or(Traffic::Gateway)
    };
    require(
        route.session_id == grant.session_id && route.target == target && route.reads >= 2,
        ROUTE,
    )?;
    Ok(s)
}

fn check_cli(view: &Value, online: &[String]) -> Result<()> {
    let mut ids = BTreeSet::new();
    let mut actual = BTreeSet::new();
    for device in view["devices"].as_array().ok_or(CLI)? {
        let id = device["id"].as_str().ok_or(CLI)?;
        require(!id.is_empty() && ids.insert(id), CLI)?;
        if device["online"].as_bool().ok_or(CLI)? {
            actual.insert(id);
        }
    }
    require(
        actual.len() == online.len() && actual == online.iter().map(String::as_str).collect(),
        CLI,
    )?;
    let mut keys = BTreeSet::new();
    for item in view["sessions"].as_array().ok_or(CLI)? {
        let key = item["key"].as_str().ok_or(CLI)?;
        require(!key.is_empty() && keys.insert(key), CLI)?;
    }
    Ok(())
}

async fn todo_items(response: Response) -> Result<Vec<Value>> {
    #[derive(Deserialize)]
    struct Todos {
        items: Vec<Value>,
    }
    Ok(local::body::<Todos>(response, TODO).await?.items)
}
async fn todo(s: &Session<'_>) -> Result<()> {
    let id = s.client.marker();
    let absent = |items: &[Value]| items.iter().all(|v| v["id"] != id);
    let list = || async { todo_items(s.get("/api/todos").send().await.map_err(|_| TODO)?).await };
    require(absent(&list().await?), TODO)?;
    let saved = s
        .post(
            "/api/todos/save",
            json!({"id":id,"title":id,"version":0,"owner":"me","date":null,
        "description":"","priority":"低","steps":[]}),
        )
        .await?;
    let version = saved["version"].as_u64().filter(|v| *v > 0).ok_or(TODO)?;
    require(saved["id"] == id && saved["title"] == id, TODO)?;
    let items = list().await?;
    let mut matches = items.iter().filter(|v| v["id"] == id);
    let found = matches.next().ok_or(TODO)?;
    require(
        found["title"] == id && found["version"] == version && matches.next().is_none(),
        TODO,
    )?;
    let removed = s
        .post(
            "/api/todos/action",
            json!({"id":id,"version":version,"action":"delete"}),
        )
        .await?;
    require(removed["deleted"] == true && absent(&list().await?), TODO)
}
