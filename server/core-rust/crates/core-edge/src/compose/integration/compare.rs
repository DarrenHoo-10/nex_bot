//! Explicit opt-in. The child runs old sources at the pinned fixture revision
//! with a fresh synthetic SQLite directory. Never reuse a running server.
use super::*;
use std::{path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

pub(super) struct Peer {
    pub(super) origin: String,
    pub(super) external: String,
    version: i64,
    updated_at: i64,
}

impl Peer {
    pub(super) async fn seed(
        &self,
        db: &Database,
        ctx: &core_domain::access::WorkspaceContext,
        fence: &core_domain::access::WriteFence,
    ) {
        if !self.external.is_empty() {
            db.seed(&db.other,ctx,fence,"INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'team','personal','local-owner','active','Team fixture');
                INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind)
                VALUES(app.current_wid(),'r','team','Fixture','x','daily','10:00','Asia/Shanghai',0,NULL,1,1,'report');
                INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
                VALUES(app.current_wid(),'o','r',1,1792137600000,'skipped',1,'Fixture','x','report','schedule',0,5);
                INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
                VALUES(app.current_wid(),'room','Room','{}',1,0,0,1);
                INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'room','team',1,0);
                INSERT INTO app.personal_connectors(wid,id,name,kind,transport,url,created_at) VALUES(app.current_wid(),'local-mcp','Fixture','mcp','http','https://example.invalid/mcp',1);
                INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,name,kind,transport,url,created_at) VALUES(app.current_wid(),'local-wecom','personal','local-owner','Local','wecom','http','https://example.invalid',1);
                INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,name,bot_id,connection,created_at) VALUES(app.current_wid(),'local-wecom','offline','unused','Local','team','connected',1);
                INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at) VALUES
                (app.current_wid(),'approve','team','dev:pi:approve','Offline','needs_user',1,1,1),
                (app.current_wid(),'cancel','team','dev:pi:cancel','Offline','running',1,1,1)").await;
            db.seed(&db.other, ctx, fence, "INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,default_model,status,enabled,created_at)
                VALUES(app.current_wid(),'compose','personal','local-owner','Compose','openai','https://example.invalid/v1','demo','disabled',false,1)").await;
        }
        // Import the daily-panel projection of the fresh SQLite fixture.
        db.seed(
            &db.other,
            ctx,
            fence,
            &format!(
                r#"INSERT INTO app.user_preferences(wid,key,value_json,version,updated_at)
            VALUES(app.current_wid(),'todo.dailyPanel','{{"enabled":true,"shownOn":""}}',{},{})"#,
                self.version, self.updated_at
            ),
        )
        .await;
    }
}

pub(super) const FIXTURE_TOKEN: &str = "synthetic-desktop-token";

#[tokio::test]
#[ignore = "explicit comparison requires Node 24, Git and local Node dependencies"]
async fn legacy_round_trip() {
    run_legacy(false).await;
}

#[tokio::test]
#[ignore = "requires both local-compose binaries, Node 24, Git and local Node dependencies"]
async fn standalone_route_statuses() {
    run_legacy(true).await;
}

async fn run_legacy(standalone: bool) {
    let temp = Folder::new();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../..")
        .canonicalize()
        .unwrap();
    let deps = std::env::var_os("CORE_LEGACY_DEPENDENCIES")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.clone());
    assert!(
        deps.join("node_modules").is_dir(),
        "set CORE_LEGACY_DEPENDENCIES to a checkout with dependencies"
    );
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/compose/legacy-fixture.mjs");
    // Protocol replay is pinned independently from the public route inventory.
    let revision = "07652835c15ac09e11d71a28e20c0e3b7bb128ba";
    let mut command = Command::new("node");
    command
        .env_clear()
        .env("HOME", &temp.0)
        .env("USERPROFILE", &temp.0);
    for name in [
        "PATH",
        "SystemRoot",
        "SystemDrive",
        "COMSPEC",
        "PATHEXT",
        "TMP",
        "TEMP",
        "TZ",
    ] {
        if let Some(v) = std::env::var_os(name) {
            command.env(name, v);
        }
    }
    let mut child = command
        .kill_on_drop(true)
        .current_dir(&temp.0)
        .arg("--no-warnings")
        .arg(script)
        .arg(&repo)
        .arg(deps)
        .arg(revision)
        .arg(if standalone { "routes" } else { "compare" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let legacy = timeout(Duration::from_secs(150), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(data) = line.strip_prefix("READY ") {
                let meta: Value = serde_json::from_str(data).unwrap();
                let origin = meta["origin"].as_str().unwrap();
                let port = origin
                    .strip_prefix("http://127.0.0.1:")
                    .unwrap()
                    .parse::<u16>()
                    .unwrap();
                assert_ne!(port, 0);
                let pref = &meta["pref"];
                let value: Value =
                    serde_json::from_str(pref["value_json"].as_str().unwrap()).unwrap();
                assert_eq!(value, json!({"enabled":true,"shownOn":""}));
                return Peer {
                    origin: format!("http://127.0.0.1:{port}"),
                    external: if standalone {
                        std::fs::read_to_string(temp.0.join("external.fixture")).unwrap()
                    } else {
                        String::new()
                    },
                    version: pref["version"].as_i64().unwrap(),
                    updated_at: pref["updated_at"].as_i64().unwrap(),
                };
            }
        }
        panic!("legacy fixture failed before listening");
    })
    .await
    .unwrap();
    let end = if standalone {
        End::Processes(legacy)
    } else {
        End::Compare(legacy)
    };
    isolated(|db| scenario(db, end)).await;
    drop(child.stdin.take());
    assert!(
        timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

fn difference(left: &Value, right: &Value, path: &str, errors: &mut Vec<String>) {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a
                .keys()
                .chain(b.keys())
                .collect::<std::collections::BTreeSet<_>>()
            {
                let field = format!("{path}.{key}");
                match (a.get(key), b.get(key)) {
                    (Some(l), Some(r)) => difference(l, r, &field, errors),
                    (None, _) => errors.push(format!("{field} is Rust-only")),
                    (_, None) => errors.push(format!("{field} missing from Rust")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                errors.push(format!("{path} size differs"));
            }
            for (i, (l, r)) in a.iter().zip(b).enumerate() {
                difference(l, r, &format!("{path}[{i}]"), errors)
            }
        }
        _ if left != right => errors.push(format!("{path} differs")),
        _ => {}
    }
}

async fn exchange(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let url = format!("{origin}{path}");
    let req = if let Some(body) = body {
        client.post(url).json(body)
    } else {
        client.get(url)
    };
    let response = req.bearer_auth(token).send().await.unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

pub(super) async fn replay(client: &reqwest::Client, legacy: &str, rust: &str, token: &str) {
    let mut errors = Vec::new();
    for path in [
        "/api/todos",
        "/api/agents/skills",
        "/api/cli-agents/auto-approval/history",
    ] {
        let (l, r) = tokio::join!(
            exchange(client, legacy, FIXTURE_TOKEN, path, None),
            exchange(client, rust, token, path, None)
        );
        eprintln!("GET {path} Node {} Rust {}", l.0, r.0);
        if l.0 != r.0 || l.0 != 200 {
            errors.push(format!("{path} status {} / {}", l.0, r.0));
        }
        difference(&l.1, &r.1, path, &mut errors);
    }
    let subscribe = |base: &str, t: &str| {
        client
            .get(format!("{base}/api/events"))
            .bearer_auth(t)
            .send()
    };
    let (l, r) = tokio::join!(subscribe(legacy, FIXTURE_TOKEN), subscribe(rust, token));
    let (mut l, mut r) = (
        l.unwrap().error_for_status().unwrap(),
        r.unwrap().error_for_status().unwrap(),
    );
    let (mut lb, mut rb) = (vec![], vec![]);
    let (mut lc, mut rc) = tokio::join!(
        change_cursor(&mut l, &mut lb),
        change_cursor(&mut r, &mut rb)
    );
    for action in ["disable", "enable"] {
        let path = "/api/todos/daily-panel";
        let body = json!({"action":action});
        let (left, right) = tokio::join!(
            exchange(client, legacy, FIXTURE_TOKEN, path, Some(&body)),
            exchange(client, rust, token, path, Some(&body))
        );
        eprintln!("POST {path} {action} Node {} Rust {}", left.0, right.0);
        if left.0 != right.0 || left.0 != 200 {
            errors.push(format!("{path} status {} / {}", left.0, right.0));
            break;
        }
        difference(&left.1, &right.1, path, &mut errors);
        // The two databases have independent cursor origins. Require one
        // committed revision after each identical write and before the next.
        async fn advanced(stream: &mut reqwest::Response, buf: &mut Vec<u8>, previous: i64) -> i64 {
            loop {
                let next = change_cursor(stream, buf).await;
                assert!(next >= previous);
                if next > previous {
                    return next;
                }
            }
        }
        (lc, rc) = tokio::join!(advanced(&mut l, &mut lb, lc), advanced(&mut r, &mut rb, rc));
        eprintln!("SSE change after {action} Node {lc} Rust {rc}");
    }
    assert!(errors.is_empty(), "compatibility differences: {errors:?}");
}
