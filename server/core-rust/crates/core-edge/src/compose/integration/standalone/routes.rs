//! Compare raw HTTP status on isolated child processes. Only emit a method,
//! synthetic route and status codes. No URLs, bodies or credentials.
use super::*;
mod cli;
mod domains;
use reqwest::{Client, Method};
use tokio::{net::TcpStream, process::Child, time::sleep};

async fn listening(child: &mut Child, addr: SocketAddr) {
    timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "fixture exited before serving"
            );
            if TcpStream::connect(addr).await.is_ok() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("fixture failed to start");
}

async fn login(client: &Client, origin: &str) -> String {
    let mut challenge = client
        .post(format!("{origin}/api/auth/start"))
        .json(&json!({"account":"owner@example.org"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    challenge["password"] = json!("temporary");
    let login = client
        .post(format!("{origin}/api/auth/respond"))
        .json(&challenge)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    login["token"].as_str().unwrap().to_owned()
}

async fn status(
    client: &Client,
    origin: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (u16, bool) {
    let mut request = client.request(
        Method::from_bytes(method.as_bytes()).unwrap(),
        format!("{origin}{path}"),
    );
    if let Some(t) = token {
        request = request.bearer_auth(t);
    }
    if method != "GET" {
        request = request.json(&json!({}));
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let named = status == 503
        && response
            .json::<Value>()
            .await
            .is_ok_and(|v| v["code"] == "domain_unavailable");
    (status, named)
}

struct Pair<'a> {
    client: Client,
    legacy: &'a str,
    rust: &'a str,
    failures: Vec<String>,
}
impl Pair<'_> {
    async fn compare(&mut self, method: &str, path: &str, tokens: (&str, &str), expected: u16) {
        let (old_public, new_public, old, new) = tokio::join!(
            status(&self.client, self.legacy, method, path, None),
            status(&self.client, self.rust, method, path, None),
            status(&self.client, self.legacy, method, path, Some(tokens.0)),
            status(&self.client, self.rust, method, path, Some(tokens.1)),
        );
        eprintln!(
            "ROUTE {method} {path} {} {} {} {}",
            old_public.0, new_public.0, old.0, new.0
        );
        if old_public.0 != 401
            || new_public.0 != 401
            || new.0 != expected
            || (expected == 503 && !new.1)
            || (expected == 200 && old.0 != new.0)
        {
            self.failures.push(format!("{method} {path}"));
        }
    }
}
// Drive the real W listener with the selected template and the synthetic
// identity from this fixture. G still validates the return call. The wrong
// sibling must fail before either a handler or a named 503 can run.
struct WorkspaceProbe {
    endpoint: SocketAddr,
    key: Key,
    wid: Uuid,
    session: Session,
}
impl WorkspaceProbe {
    async fn check(&self, client: &Client, method: &str, path: &str, template: &str) {
        use core_domain::domains::identity::envelope;
        let external = path.starts_with("/api/ext/");
        for route in [path, template] {
            let mut env = envelope(
                RouteTarget {
                    wid: self.wid,
                    target: Target::Workspace,
                },
                1,
                Uuid::new_v4(),
                (!external).then_some(&self.session),
                format!("{method} {route}"),
                path,
            )
            .unwrap();
            if external {
                let (salt, uri) = env.nonce.split_once('.').unwrap();
                let digest = core_domain::legacy_digest::hash("nbext_fixture");
                env.nonce = format!("{salt}~ext~{digest}~1.{uri}");
            }
            let (raw, signature) = self.key.sign(&env).unwrap().encode();
            let request = client
                .request(
                    method.parse().unwrap(),
                    format!("http://{}{path}", self.endpoint),
                )
                .header(ENVELOPE, raw)
                .header(SIGNATURE, signature);
            let request = if external {
                request.bearer_auth("nbext_fixture")
            } else {
                request
            };
            let response = request.json(&json!({})).send().await.unwrap();
            let status = response.status().as_u16();
            let value: Value = response.json().await.unwrap();
            if route == path {
                // Only an explicit session failure can return 401. An invalid
                // internal proof must not reach an unavailable domain either.
                assert_eq!(status, 503, "wrong template for {method} {path}");
                assert!(value["code"].is_null());
            } else {
                eprintln!("WORKSPACE {method} {path} {status}");
                if external {
                    assert_eq!(status, expected_external(path));
                    if status == 503 {
                        assert_eq!(value["code"], "domain_unavailable");
                    }
                } else {
                    assert_eq!(status, 400);
                    assert_eq!(value["error"], "附件不存在或不可访问");
                }
            }
        }
    }
}

impl Programs {
    pub(in crate::compose::integration) async fn compare(
        mut self,
        peer: &compare::Peer,
        public: SocketAddr,
        internal: SocketAddr,
        cfg: &Settings,
        db: &Database,
    ) {
        let workspace = cfg.workspace;
        let mut worker = self.worker.spawn().unwrap();
        listening(&mut worker, workspace).await;
        let mut edge = self.edge.spawn().unwrap();
        listening(&mut edge, internal).await;
        listening(&mut edge, public).await;
        let origin = format!("http://{public}");
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let token = login(&client, &origin).await;
        let (id, version): (String, i64) = sqlx::query_as(
            "SELECT id,version FROM control.user_sessions WHERE wid=$1 AND revoked_at IS NULL",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let probe = WorkspaceProbe {
            endpoint: workspace,
            key: Key::load(&cfg.g_to_w).unwrap(),
            wid: cfg.primary,
            session: Session {
                id,
                version: version.try_into().unwrap(),
            },
        };
        let mut pair = Pair {
            client,
            legacy: &peer.origin,
            rust: &origin,
            failures: vec![],
        };
        let owner = (compare::FIXTURE_TOKEN, token.as_str());
        for path in [
            "/api/todos",
            "/api/feishu/accounts",
            "/api/agents/skills",
            "/api/cli-agents",
            "/api/cli-agents/auto-approval/history",
            "/api/cli-agents/auto-approval",
        ] {
            pair.compare("GET", path, owner, 200).await;
        }
        for (method, path) in [
            ("POST", "/api/cli-agents/teams/run1/pause"),
            ("POST", "/api/cli-agents/teams/run1/resume"),
            ("POST", "/api/cli-agents/teams/run1/cancel"),
            ("POST", "/api/cli-agents/teams/run1/workers/worker1/stop"),
            ("POST", "/api/cli-agents/teams/run1/workers/worker1/retry"),
            ("GET", "/api/memory/items"),
            ("GET", "/api/memory/library/book"),
        ] {
            let expected = if path.starts_with("/api/cli-agents/teams/") {
                // Node checks the retry request id first. D23 checks that the run exists first.
                404
            } else {
                503
            };
            pair.compare(method, path, owner, expected).await;
        }
        pair.compare("GET", "/api/cli-agents", owner, 200).await;
        pair.compare("POST", "/api/cli-agents/hide", owner, 400)
            .await;
        pair.compare("GET", "/api/jobs/detail", owner, 400).await;
        pair.compare("GET", "/api/routines/occurrence", owner, 400)
            .await;
        pair.compare("GET", "/api/cli-agents/supervision", owner, 200)
            .await;
        pair.compare("PUT", "/api/cli-agents/supervision", owner, 400)
            .await;
        pair.compare("POST", "/api/attachments/archive", owner, 400)
            .await;
        pair.compare("GET", "/api/cli-agents/accounts", owner, 400)
            .await;
        pair.compare("GET", "/api/finance/models", owner, 404).await;
        pair.compare("GET", "/api/wecom", owner, 200).await;
        // Use a paired, local-only Bot on the old server. The G fixture has
        // a matching resource grant and W checks the live external bot digest.
        let ext = (peer.external.as_str(), "nbext_fixture");
        let mut count = 0;
        for (method, path) in workspace::workspace_routes() {
            if method != "GET" || !path.starts_with("/api/ext/v1/") || path == "/api/ext/v1/signal"
            {
                continue;
            }
            let mut concrete = path.to_owned();
            for field in ["{id}", "{book}", "{page}", "{file}"] {
                concrete = concrete.replace(field, "fixture");
            }
            pair.compare("GET", &concrete, ext, expected_external(&concrete))
                .await;
            count += 1;
        }
        assert!(count >= 20);
        for path in [
            "/api/ext/v1/cli/sessions/start",
            "/api/ext/v1/secrets/request",
        ] {
            pair.compare("POST", path, ext, 400).await;
        }
        // Require G and W to agree on the parameter template. Also exercise
        // the W listener independently with the expected and wrong templates.
        for (method, path, template, tokens) in [
            (
                "GET",
                "/api/ext/v1/cli/sessions/start",
                "/api/ext/v1/cli/sessions/{id}",
                ext,
            ),
            (
                "PATCH",
                "/api/ext/v1/memory/recall",
                "/api/ext/v1/memory/{id}",
                ext,
            ),
            (
                "PATCH",
                "/api/ext/v1/secrets/request",
                "/api/ext/v1/secrets/{id}",
                ext,
            ),
            (
                "DELETE",
                "/api/ext/v1/secrets/request",
                "/api/ext/v1/secrets/{id}",
                ext,
            ),
            (
                "GET",
                "/api/attachments/archive",
                "/api/attachments/{id}",
                owner,
            ),
        ] {
            let (old_public, new_public, old, new) = tokio::join!(
                status(&pair.client, pair.legacy, method, path, None),
                status(&pair.client, pair.rust, method, path, None),
                status(&pair.client, pair.legacy, method, path, Some(tokens.0)),
                status(&pair.client, pair.rust, method, path, Some(tokens.1)),
            );
            eprintln!(
                "COLLISION {method} {path} {} {} {} {}",
                old_public.0, new_public.0, old.0, new.0
            );
            assert_eq!(new_public.0, 401);
            assert_eq!(old_public.0, 401);
            if path.starts_with("/api/ext/") {
                let code = expected_external(path);
                assert_eq!(new, (code, code == 503), "{method} {path}");
            } else {
                assert_eq!((old.0, new.0), (400, 400), "{method} {path}");
            }
            probe.check(&pair.client, method, path, template).await;
        }
        pair.domains(owner, db, probe.wid, &probe.session.id).await;
        edge.kill().await.unwrap();
        worker.kill().await.unwrap();
        assert!(
            pair.failures.is_empty(),
            "status discrepancies: {:?}",
            pair.failures
        );
    }
}

#[tokio::test]
#[ignore = "requires the two local-compose binaries, PostgreSQL and Node 24"]
async fn four_workspace_flows() {
    isolated(|db| scenario(db, End::Flows)).await
}

impl Programs {
    pub(in crate::compose::integration) async fn tools(
        mut self,
        public: SocketAddr,
        internal: SocketAddr,
        workspace: SocketAddr,
        db: &Database,
    ) {
        let script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runner/test/broker.ts");
        let mut worker = self.worker.env("CORE_PI_RUNNER", script).spawn().unwrap();
        listening(&mut worker, workspace).await;
        let mut edge = self.edge.spawn().unwrap();
        listening(&mut edge, internal).await;
        listening(&mut edge, public).await;
        let origin = format!("http://{public}");
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap();
        let token = login(&client, &origin).await;
        let post = |path: &str| client.post(format!("{origin}{path}")).bearer_auth(&token);
        let get = |path: &str| client.get(format!("{origin}{path}")).bearer_auth(&token);
        let bot = post("/api/bots")
            .json(&json!({"name":"Standalone","instructions":"Reply to messages"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let bot = bot["id"].as_str().unwrap();

        post("/api/bots/approval-mode")
            .json(&json!({"id":bot,"version":0,"mode":"standard"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let input = post("/api/agents/input")
            .json(&json!({"botId":bot,"text":"Broker workflow","clientId":"tool-round-1"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let task = input["taskId"].as_str().unwrap();
        let approval=timeout(Duration::from_secs(45),async {
            loop {
                let pending:Option<(String,String)>=sqlx::query_as("SELECT a.id,a.argument_hash FROM app.approvals a JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id) JOIN app.tasks t ON (c.wid,c.task_id)=(t.wid,t.id)
                    WHERE t.id=$1 AND c.tool_name='skill.delete' AND a.status='pending' AND t.status='awaiting_approval'")
                    .bind(task).fetch_optional(&db.admin).await.unwrap();
                if let Some(row)=pending{break row}
                sleep(Duration::from_millis(200)).await;
            }
        }).await;
        let ledger = || async {
            sqlx::query_as::<_, (String, String)>(
                "SELECT tool_name,status FROM app.tool_calls WHERE task_id=$1 ORDER BY legacy_seq",
            )
            .bind(task)
            .fetch_all(&db.admin)
            .await
            .unwrap()
        };
        let (id, hash) = match approval {
            Ok(row) => row,
            Err(_) => panic!("missing approval, ledger {:?}", ledger().await),
        };
        let count = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.bot_skills WHERE bot_id=$1 AND title='Approval target'",
            )
            .bind(bot)
            .fetch_one(&db.admin)
            .await
            .unwrap()
        };
        assert_eq!(count().await, 1);
        let todos = get("/api/todos")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            todos["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["title"] == "Broker check")
                .count(),
            1
        );
        let approve = || post("/api/approvals").json(&json!({"id":id,"hash":hash,"allow":true}));
        assert_eq!(approve().send().await.unwrap().status(), 200);
        assert!(approve().send().await.unwrap().status().is_client_error());
        let done=timeout(Duration::from_secs(45),async{
            loop{
                let found:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.message WHERE task_id=$1 AND role='assistant' AND content='broker approval complete')").bind(task).fetch_one(&db.admin).await.unwrap();
                if found {break}
                sleep(Duration::from_millis(200)).await;
            }
        }).await;
        assert!(done.is_ok(), "resume failed {:?}", ledger().await);
        assert_eq!(count().await, 0);
        let calls = ledger().await;
        assert_eq!(calls.len(), 4);
        assert!(calls.iter().all(|(_, s)| s == "succeeded"), "{calls:?}");
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.approvals a JOIN app.tool_calls c ON (a.wid,a.tool_call_id)=(c.wid,c.id) JOIN app.outbox o ON (o.wid,o.effect_key)=(c.wid,c.effect_key) WHERE c.task_id=$1 AND a.status='consumed' AND o.state='sent' AND o.attempts=1").bind(task).fetch_one(&db.admin).await.unwrap(),1);
        edge.kill().await.unwrap();
        worker.kill().await.unwrap();
    }
    pub(in crate::compose::integration) async fn flows(
        mut self,
        public: SocketAddr,
        internal: SocketAddr,
        workspace: SocketAddr,
    ) {
        let script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runner/test/substitute.ts");
        let mut worker = self.worker.env("CORE_PI_RUNNER", script).spawn().unwrap();
        listening(&mut worker, workspace).await;
        let mut edge = self.edge.spawn().unwrap();
        listening(&mut edge, internal).await;
        listening(&mut edge, public).await;
        let origin = format!("http://{public}");
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap();
        let token = login(&client, &origin).await;
        let post = |path: &str| client.post(format!("{origin}{path}")).bearer_auth(&token);
        let get = |path: &str| client.get(format!("{origin}{path}")).bearer_auth(&token);
        let bot = post("/api/bots")
            .json(&json!({"name":"Standalone","instructions":"Reply to messages"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let bot = bot["id"].as_str().unwrap();
        let clients = get("/api/clients")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(clients["devices"].is_array());
        assert!(!clients.to_string().contains("client_instance_hash"));
        eprintln!("FLOW login ok");
        let upload = post("/api/attachments")
            .json(&json!({"name":"ping.txt","botId":bot,"data":"cGluZw=="}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let id = upload["id"].as_str().unwrap();
        let file = get(&format!("/api/attachments/{id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(file.bytes().await.unwrap().as_ref(), b"ping");
        eprintln!("FLOW attachment ok");
        let mut events = get("/api/events")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let mut pending = Vec::new();
        let before = change_cursor(&mut events, &mut pending).await;
        let todo=post("/api/todos/save").json(&json!({"id":"exercise","version":0,"title":"Observe event","priority":"普通","owner":"me","date":null,"steps":[]}))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_eq!(todo["id"], "exercise");
        timeout(Duration::from_secs(10), async {
            while change_cursor(&mut events, &mut pending).await <= before {}
        })
        .await
        .unwrap();
        let list = get("/api/todos")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(
            list["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "exercise")
        );
        eprintln!("FLOW todo and SSE ok");
        let send = post("/api/agents/input")
            .json(&json!({"botId":bot,"text":"Fixture message","clientId":"flow-1"}))
            .send()
            .await
            .unwrap();
        assert_eq!(send.status(), 202);
        let submitted = send.json::<Value>().await.unwrap();
        assert!(submitted["taskId"].is_string());
        timeout(Duration::from_secs(30), async {
            loop {
                let history = get(&format!("/api/agents/messages?bot={bot}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                if history["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["role"] == "assistant" && v["content"] == "stub after start")
                {
                    break;
                }
                sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("runner reply unavailable");
        eprintln!("FLOW message and runner reply ok");
        edge.kill().await.unwrap();
        worker.kill().await.unwrap();
    }
}

fn expected_external(path: &str) -> u16 {
    let path = path.strip_prefix("/api/ext/v1/").unwrap();
    match path {
        // D13 gives non-members the same denial for missing and inaccessible rooms.
        p if p.starts_with("groups/") => 403,
        p if p.starts_with("memory") || p.starts_with("kb/") => 503,
        "devices" | "bots" | "groups" | "inbox" | "me" | "todos" | "cli/sessions" | "secrets" => {
            200
        }
        p if p.starts_with("attachments/")
            || p.starts_with("todos/")
            || p.starts_with("secrets/") =>
        {
            400
        }
        _ => 404,
    }
}

#[tokio::test]
#[ignore = "requires the two local-compose binaries, PostgreSQL and Node 24"]
async fn broker_todo_and_one_approved_delete() {
    isolated(|db| scenario(db, End::ToolFlow)).await
}
