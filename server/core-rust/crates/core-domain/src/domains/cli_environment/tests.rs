use super::*;
use sessions::{Change, Handoff, Snapshot};
use uuid::Uuid;

#[test]
fn device_scoped_arguments_and_pi() {
    let skills = json!({"deviceId":"a","engine":"pi","cwd":"/repo","key":"a:pi:t"});
    let a = Operation::parse("skills", &skills).unwrap();
    assert_eq!(a.args, json!({"cwd":"/repo","engine":"pi","ref":"pi:t"}));
    for key in ["b:pi:t", "a:codex:t", "a:pi:../secret", "a:pi:ref:extra"] {
        let mut bad = skills.clone();
        bad["key"] = json!(key);
        assert!(Operation::parse("skills", &bad).is_err());
    }
    let v = json!({"deviceId":"b","engine":"pi","name":" PI ","accountId":"same"});
    assert_eq!(
        Operation::parse("accounts/upsert", &v).unwrap().args["name"],
        "PI"
    );
    assert_eq!(
        Operation::parse("models", &v).unwrap().args["accountId"],
        "same"
    );
    let mut up = Operation::parse("harnesses/upgrade", &v).unwrap();
    assert!(up.negotiate(&[]).is_err());
    up.negotiate(&["harnesses".into()]).unwrap();
    assert_eq!(up.deadline_ms, 120_000);
    let h = json!({"engine":"pi","installed":true,"canUpgrade":true,"running":0});
    let data = json!({"harness":h,"capability":{"engines":["pi"]}});
    assert_eq!(
        replies::result("b", "harness_install", Some("pi"), &data).unwrap(),
        h
    );
    assert!(replies::result("b", "harness_install", Some("codex"), &data).is_err());
}
#[test]
fn login_drops_secret_fields_and_untrusted_errors() {
    let mut flow = json!({"flowId":"f","accountId":"same","engine":"pi","method":"apikey","phase":"failed","updatedAt":10,
 "deviceId":"other","userCode":"PRIVATE","error":"PRIVATE","value":"PRIVATE","url":"https://host/?access_token=PRIVATE","errorCode":"invalid_key"});
    let clean = accounts::flow("a", &flow).unwrap();
    assert_eq!(clean["deviceId"], "a");
    assert_eq!(clean["errorCode"], "invalid_key");
    assert!(!clean.to_string().contains("PRIVATE"));
    flow["phase"] = json!("browser");
    assert!(accounts::flow("a", &flow).is_err());
    let value = json!({"deviceId":"a","value":"  PRIVATE  ","flowId":"f","apiKey":"untrusted"});
    let op = Operation::parse("auth/submit", &value).unwrap();
    assert_eq!(op.args, json!({"flowId":"f","value":"PRIVATE"}));
    assert!(accounts::upsert(&json!({"name":"x","engine":"codex","api":{"baseUrl":"https://user:pass@host","key":"k"}})).is_err());
    assert!(
        accounts::upsert(
            &json!({"name":"x","engine":"codex","api":{"baseUrl":"https://host","key":"k\r\nx"}})
        )
        .is_err()
    );
}
#[test]
fn alias_normalization_stable_live_before_stale() {
    assert_eq!(path_key(r"\\?\UNC\Server\Repo\"), "/server/repo");
    assert_eq!(path_key(r"\\?\C:\Repo\"), "c:/repo");
    assert_eq!(path_key("X:"), "x:/");
    assert!(absolute(&json!("//host")).is_err());
    let rows = vec![json!({"path":"C:/OLD"}), json!({"path":"C:/repo"})];
    let a = replies::aliases(
        rows.clone(),
        &json!([{"path":"c:\\REPO\\","branch":"main"}]),
        false,
    );
    assert_eq!(a[0]["branch"], "main");
    assert_eq!(a[1]["stale"], true);
    let truncated = replies::aliases(rows, &json!([{"path":"c:\\REPO\\","branch":"main"}]), true);
    assert!(truncated[0].get("stale").is_none());
    assert_eq!(truncated[1]["branch"], "main");
    let wide: Vec<Value> = (0..260)
        .map(|i| json!({"path": format!("/repo/wt-{i}"), "branch": format!("b-{i}")}))
        .collect();
    let parsed = replies::result(
        "d",
        "branches",
        None,
        &json!({"git":true,"branches":["main"],"worktrees":wide,"worktreesTruncated":true}),
    )
    .unwrap();
    assert_eq!(parsed["worktrees"].as_array().unwrap().len(), 260);
    assert_eq!(parsed["worktreesTruncated"], true);
}
fn board() -> Snapshot {
    Snapshot {
        key: "a:pi:s".into(),
        version: 1,
        external: false,
        busy: false,
        active_team: false,
        account: Some("old".into()),
        explicit: None,
        handoff: None,
    }
}
fn choices() -> Vec<Value> {
    vec![
        json!({"id":"new","deviceId":"b","engine":"pi","status":"ok","continuationKey":"dir"}),
        json!({"id":"old","deviceId":"a","engine":"pi","status":"ok","continuationKey":"dir"}),
        json!({"id":"new","deviceId":"a","engine":"pi","status":"ok","continuationKey":"other"}),
    ]
}
#[test]
fn switch_keeps_previous_account_and_refuses_unrelated_device() {
    let v = json!({"accountId":"new"});
    let mut rows = choices();
    assert!(sessions::plan(Uuid::from_u128(1), "a:pi:s", &v, board(), &rows[..2]).is_err());
    let plan = sessions::plan(Uuid::from_u128(1), "a:pi:s", &v, board(), &rows).unwrap();
    assert_eq!(plan.socket, Uuid::from_u128(1));
    let request = sessions::SwitchRequest {
        key: "a:pi:s",
        actor: "owner",
        socket: Uuid::from_u128(1),
        args: &v,
    };
    let mut link = sessions::Link {
        socket: Uuid::from_u128(2),
        features: vec!["accounts".into()],
        syncing: false,
    };
    assert!(request.plan(&link, board(), &rows).is_err());
    link.socket = request.socket;
    assert_eq!(
        request.plan(&link, board(), &rows).unwrap().socket,
        request.socket
    );
    assert!(
        request
            .plan(
                &link,
                Snapshot {
                    external: true,
                    ..board()
                },
                &rows
            )
            .is_err()
    );
    assert_eq!(plan.change, Change::Handoff);
    assert_eq!(plan.previous.unwrap()["id"], "old");
    assert!(
        sessions::plan(
            Uuid::from_u128(1),
            "a:pi:s",
            &v,
            Snapshot {
                busy: true,
                ..board()
            },
            &rows
        )
        .is_err()
    );
    assert!(
        sessions::plan(
            Uuid::from_u128(1),
            "a:pi:s",
            &v,
            Snapshot {
                active_team: true,
                ..board()
            },
            &rows
        )
        .is_err()
    );
    rows[2]["continuationKey"] = json!("dir");
    assert_eq!(
        sessions::plan(Uuid::from_u128(1), "a:pi:s", &v, board(), &rows)
            .unwrap()
            .change,
        Change::Native
    );
    assert!(sessions::plan(Uuid::from_u128(1), "b:pi:s", &v, board(), &rows).is_err());
}
#[test]
fn abandon_requires_exact_unknown_start_and_never_fails_compact_or_unrelated_deliveries() {
    let s = || Snapshot {
        handoff: Some(Handoff {
            unknown_finished: true,
            start_id: Some("op".into()),
            first_entry: Some("first".into()),
            ..Default::default()
        }),
        ..board()
    };
    let v = json!({"accountId":"new","forceStop":true,"expectedStartOpId":"op"});
    let mut wrong = v.clone();
    wrong["expectedStartOpId"] = json!("old");
    assert!(sessions::plan(Uuid::from_u128(1), "a:pi:s", &wrong, s(), &choices()).is_err());
    assert!(sessions::plan(Uuid::from_u128(1), "a:pi:s", &v, board(), &choices()).is_err());
    let p = sessions::plan(Uuid::from_u128(1), "a:pi:s", &v, s(), &choices()).unwrap();
    let entry = |id, seq, status, delivery| {
        p.fail_entry(&sessions::QueueEntry {
            id,
            seq,
            status,
            delivery,
            has_op: false,
        })
    };
    assert!(entry("first", 2, "uncertain", "send"));
    assert!(entry("x", 3, "pending", "steer"));
    assert!(!entry("x", 1, "uncertain", "send"));
    assert!(!entry("x", 1, "claimed", "steer"));
    assert!(!entry("x", 0, "pending", "send"));
}
#[test]
fn branch_depth_and_legacy_shape() {
    let v = json!({"requestId":"r","parentId":"p","title":" A "});
    let parent = |depth| sessions::Parent {
        id: "p".into(),
        device: "a".into(),
        depth,
    };
    let b = sessions::branch(&v).unwrap();
    assert_eq!(
        b.fingerprint(&parent(1)).unwrap(),
        r#"{"key":"p","delivery":"branch:fork","text":"A"}"#
    );
    assert!(b.fingerprint(&parent(2)).is_err());
}
#[test]
fn nex_calls_scope_replay_and_connection_generation() {
    let mut msg = json!({"type":"cli.memory.call","callId":"x","requestId":"r","ref":"pi:s","command":"recall","args":{"query":"q"}});
    let (key, h) = calls::Request::parse("a", &msg).unwrap().receipt();
    msg["callId"] = json!("y");
    let req = calls::Request::parse("a", &msg).unwrap();
    assert!(req.allowed());
    assert_eq!(key, req.receipt().0);
    assert!(h == req.receipt().1);
    assert_ne!(key, calls::Request::parse("b", &msg).unwrap().receipt().0);
    let socket = Uuid::new_v4();
    let live = calls::Live {
        group: calls::GroupScope::Personal,
        key: "a:pi:s".into(),
        socket,
        generation: Uuid::new_v4(),
        stopped: false,
        live_in: "background".into(),
        via: "rpc".into(),
        started_or_continued: true,
        project: None,
    };
    assert!(live.allows(&req.key, socket));
    assert!(!live.allows(&req.key, Uuid::new_v4()));
    assert!(!live.allows("b:pi:s", socket));
    msg["args"] = json!({"workspaceId":"bad"});
    assert!(!calls::Request::parse("a", &msg).unwrap().allowed());
    msg["args"] = json!({"__proto__":{}});
    assert!(calls::Request::parse("a", &msg).is_err());
    assert!(calls::Family::parse("cli.find.call").is_none());
}
#[test]
fn shanghai_midnight_rolls_calendar_and_owner_query() {
    let t = 1_735_660_800_000i64;
    assert_eq!(stats::date(t - 1, 1), "2024-12-31");
    assert_eq!(stats::date(t, 1), "2025-01-01");
    // Shanghai used daylight saving in July 1990.
    assert_eq!(stats::date(646845000000, 1), "1990-07-02");
    assert_eq!(stats::date(646845000000, 2), "1990-07-01");
    let args = json!({"range":"today","agent":"pi","deviceId":"b","tzOffsetMinutes":"-420","model":"p/x","limit":"101"});
    let devices = [json!({"id":"b","tokendanceInstallationId":"inst"})];
    let q = stats::Query::new(&args, &devices, t);
    assert_eq!(
        q.uri("hourly-distribution", true),
        "/api/internal/nex/hourly-distribution?range=custom&from=2025-01-01&to=2025-01-01&agent=pi&model=p%2Fx&installationId=inst&tzOffsetMinutes=-420"
    );
    assert!(!q.uri("breakdowns/models", true).contains("model="));
    assert!(q.uri("activity", false).ends_with("limit=50"));
    let raw = json!({"summary":{"metrics":{"outputTokens":{"value":"4"},"codeAddedLines":"6"}},"filter-options":{"agents":["pi"]}});
    let result = stats::combine(&q, "overview", &raw, &devices);
    assert_eq!(result["summary"]["outputTokens"], 4);
    assert_eq!(result["summary"]["generatedCodeLines"], 6);
    assert!(result["summary"].get("messageCount").is_none());
    let raw = json!({"summary":{"metrics":{
        "generatedCodeLines":{"value":"0"},"codeAddedLines":{"value":"6"},
        "messageCount":{"value":"0","supported":true},"userMessageCount":{"value":null,"supported":false},
        "activeDurationMs":{"value":"42000"}
    }}});
    let normalized = stats::combine(&q, "overview", &raw, &devices);
    assert_eq!(normalized["summary"]["generatedCodeLines"], 0);
    assert_eq!(normalized["summary"]["messageCount"], 0);
    assert!(normalized["summary"].get("userMessageCount").is_none());
    assert_eq!(normalized["summary"]["activeTimeMs"], 42000);
    assert_eq!(result["availableAgents"][0], "pi");
}
#[test]
fn terminal_never_restarts_an_unknown_or_unrelated_start() {
    use sessions::{LaunchAction, Link, PendingLaunch, StartState, terminal_plan};
    let pending = |state| PendingLaunch {
        generation: "gen".into(),
        version: 3,
        saved: json!({"permissions":"ask"}),
        dirty: false,
        state,
    };
    let link = Link {
        socket: Uuid::new_v4(),
        features: vec!["permissions".into()],
        syncing: false,
    };
    for opts in [json!({"model":"test"}), json!({"effort":"low"})] {
        assert!(
            terminal_plan(
                "a:codex:src",
                pending(StartState::Ready {
                    key: "a:codex:src".into(),
                    stopped: false,
                    managed: true,
                    permissions: None
                }),
                opts,
                &link
            )
            .is_err()
        );
    }
    let plan = |state| terminal_plan("a:codex:src", pending(state), json!({}), &link);
    assert!(plan(StartState::Unknown).is_err());
    assert!(
        plan(StartState::Missing {
            key: "b:codex:t".into(),
            syncing: false,
            first_in_flight: false
        })
        .is_err()
    );
    assert!(
        plan(StartState::Missing {
            key: "a:codex:t".into(),
            syncing: false,
            first_in_flight: true
        })
        .is_err()
    );
    let action = plan(StartState::Ready {
        key: "a:codex:t".into(),
        stopped: false,
        managed: true,
        permissions: Some("ask".into()),
    })
    .unwrap()
    .action;
    assert_eq!(action, LaunchAction::Reuse("a:codex:t".into()));
}

#[test]
fn nex_wire_commands_match_device_and_typed_provider() {
    use calls::{Command, Family, Todo};
    let cases = [
        (
            Family::Secret,
            "secret",
            "list show request ack reveal material put rename delete",
        ),
        (
            Family::Todo,
            "todo",
            "list show get create update done delete linux.command",
        ),
        (
            Family::Memory,
            "memory",
            "recall list show create update delete forget embed status",
        ),
        (
            Family::Kb,
            "kb",
            "list toc read search create-book create update links delete",
        ),
    ];
    for (family, wire, commands) in cases {
        for name in commands.split_whitespace() {
            let frame = json!({"type":format!("cli.{wire}.call"),"ref":"pi:s","callId":"c","command":name,"args":{}});
            let req = calls::Request::parse("a", &frame).unwrap();
            assert!(req.allowed());
            assert_eq!(req.command.family(), family);
            assert_eq!(req.actor(), "cli-session:a:pi:s");
            assert_eq!(
                req.command.wire_name(),
                if name == "get" { "show" } else { name }
            );
            assert_eq!(req.fail("error")["type"], format!("cli.{wire}.result"));
        }
    }
    assert_eq!(
        Command::parse(Family::Todo, "get"),
        Some(Command::Todo(Todo::Show))
    );
    assert!(Command::Todo(Todo::Delete).deletes_target());
    assert!(!Command::Todo(Todo::Create).read_only());
    assert!(!Command::Todo(Todo::Update).read_only());
    assert!(!Command::Todo(Todo::Done).read_only());
    assert!(!Command::Todo(Todo::Delete).read_only());
    let del_frame = json!({"type":"cli.todo.call","ref":"pi:s","callId":"c","command":"delete","args":{"todoId":"t1"}});
    let del_req = calls::Request::parse("a", &del_frame).unwrap();
    assert_eq!(del_req.confirmation_tool(), Some("nexbot:todo:confirm"));
    for (family, name) in [
        (Family::Memory, "save"),
        (Family::Secret, "run"),
        (Family::Memory, "material"),
        (Family::Kb, "linux.command"),
        (Family::Todo, "put"),
    ] {
        assert!(!family.accepts(name));
    }
}
#[test]
fn private_commands_require_current_group_and_project() {
    use calls::{GroupScope, Live, Request};
    let id = Uuid::new_v4();
    let live = |group, project: Option<&str>| Live {
        key: "a:pi:s".into(),
        socket: id,
        generation: id,
        live_in: "background".into(),
        via: "rpc".into(),
        stopped: false,
        started_or_continued: true,
        group,
        project: project.map(str::to_owned),
    };
    let internal = live(GroupScope::Internal, Some("one"));
    for (family, command) in [("memory", "recall"), ("memory", "show"), ("kb", "search")] {
        let frame = json!({"type":format!("cli.{family}.call"),"ref":"pi:s","command":command,"callId":"c","args":{}});
        let req = Request::parse("a", &frame).unwrap();
        assert!(internal.still_authorized(&internal, &req));
        for scope in [GroupScope::External, GroupScope::Deleted] {
            let now = live(scope, Some("one"));
            assert!(req.scope_error(&now).is_some());
            assert!(!now.still_authorized(&internal, &req));
        }
        assert!(!live(GroupScope::Internal, Some("two")).still_authorized(&internal, &req));
    }
    let mut create = json!({"type":"cli.memory.call","ref":"pi:s","command":"create","callId":"c","args":{"content":"note"}});
    let none = live(GroupScope::Personal, None);
    assert!(
        Request::parse("a", &create)
            .unwrap()
            .scope_error(&none)
            .is_some()
    );
    create["args"]["scope"] = json!("workspace");
    assert!(
        Request::parse("a", &create)
            .unwrap()
            .scope_error(&none)
            .is_none()
    );
    create["args"]["project"] = json!("project");
    assert!(!Request::parse("a", &create).unwrap().allowed());
}

#[test]
fn oauth_boolean_marker_and_fixed_errors_only() {
    let mut v = json!({"flowId":"f","method":"oauth","engine":"claude","accountId":"user","phase":"browser","updatedAt":1});
    for url in [
        "https://claude.ai/oauth/authorize?code=true&state=abc",
        "https://console.anthropic.com/oauth/authorize?code=true",
        "https://auth.openai.com/authorize",
        "https://accounts.google.com/o/oauth2/v2/auth?state=test",
    ] {
        v["url"] = json!(url);
        assert_eq!(accounts::flow("a", &v).unwrap()["url"], url);
    }
    for url in [
        "https://claude.ai/?code=false",
        "https://claude.ai/?code=token",
        "https://claude.ai/?code=true&code=value",
        "https://claude.ai/?%63ode=1",
        "https://claude.ai.bad.test/?code=true",
        "https://attacker.test/",
        "http://claude.ai/?code=true",
        "https://claude.ai:1234/",
        "https://claude.ai/?client_secret=x",
        "https://claude.ai/?code=true#token",
    ] {
        v["url"] = json!(url);
        assert!(accounts::flow("a", &v).is_err(), "{url}")
    }
    v["phase"] = json!("failed");
    v["error"] = json!("SYNTHETIC-INPUT");
    for (err, msg) in [
        ("invalid_key", "API Key 无效"),
        ("invalid_code", "授权码无效或已过期"),
        ("expired", "登录已超时，请重试"),
        ("timeout", "登录超时，请检查网络后重试"),
        ("device_code_disabled", "当前账号未开启设备码登录"),
        ("other", "登录失败，请重试"),
    ] {
        v["errorCode"] = json!(err);
        let public = accounts::flow("a", &v).unwrap();
        assert_eq!(public["error"], msg);
        assert!(public.get("url").is_none());
        assert!(!public.to_string().contains("SYNTHETIC"));
    }
}

#[test]
fn collector_binding_does_not_guess_an_installation_by_id() {
    let mut core = json!({"id":"same","name":"local","platform":"windows","online":true});
    let external = json!([{"installationId":"same","deviceName":"remote"}]);
    let rows = stats::devices(&[core.clone()], &external, &Value::Null);
    assert!(rows[0].get("deviceId").is_none());
    assert_eq!(rows[0]["deviceName"], "remote");
    core["collectorError"] = json!("unavailable");
    let rows = stats::devices(&[core], &Value::Null, &Value::Null);
    assert_eq!(rows[0]["deviceId"], "same");
}

#[test]
fn optional_probe_and_protocol_limits() {
    let probe = json!({"deviceId":"a","id":null,"accountId":null});
    assert_eq!(
        Operation::parse("accounts/probe", &probe).unwrap().args,
        json!({})
    );
    let mut git =
        json!({"source":"worktree","fingerprint":"a".repeat(64),"added":1000000,"removed":1000000});
    assert!(replies::result("a", "git", None, &git).is_ok());
    for (k, v) in [
        ("fingerprint", json!("a".repeat(63))),
        ("added", json!(1000001)),
        ("removed", json!(1000001)),
    ] {
        let original = git[k].clone();
        git[k] = v;
        assert!(replies::result("a", "git", None, &git).is_err());
        git[k] = original;
    }
    let msg =
        json!({"type":"cli.todo.call","callId":"test","ref":"pi:one","command":"list","args":{}});
    let req = calls::Request::parse("a", &msg).unwrap();
    let r = calls::Reply {
        text: None,
        data: None,
        error: Some("🥑".repeat(600)),
        undelivered: None,
    };
    assert_eq!(
        req.response(&r).unwrap()["error"]
            .as_str()
            .unwrap()
            .encode_utf16()
            .count(),
        1000
    );
}

#[test]
fn upgrade_diagnostics_never_include_device_strings() {
    for detail in [
        "alice@example.invalid",
        "~/hidden/config",
        "C:/Dev/worker/config",
        "/Library/Application Support/Example",
        r"\\server\share\details",
        "eyJhbGciOiJub25lIn0.eyJ1c2VyIjoidGVzdCJ9.demo",
        "shortKey123",
        "AIzaExampleOnly",
        "AKIAEXAMPLEONLY",
        "glpat-test",
        "xai-test",
    ] {
        for ok in [true, false] {
            let raw = json!({"engine":"pi","ok":ok,"upgraded":false,"error":format!("升级异常 {detail}"),"output":detail});
            let result = replies::result("a", "harness_upgrade", Some("pi"), &raw).unwrap();
            assert_eq!(result.get("error").is_some(), !ok);
            assert!(result.get("output").is_none());
            assert!(!result.to_string().contains(detail));
        }
    }
}
