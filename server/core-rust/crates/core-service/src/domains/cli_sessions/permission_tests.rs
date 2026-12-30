use super::*;

#[tokio::test]
async fn damaged_launch_history_controls_continue_and_fork_frames() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let ctx = &h.0.job;
        let fence = ctx.claim(&h.0.store, &call()).await.unwrap();
        h.links().unwrap().get_mut("d").unwrap().cap = CliAgentsCapability::parse(&json!({
            "version":1,"engines":["claude","codex"],"forkEngines":["claude","codex"],
            "features":["permissions","permissionModes","launchOptions"],
            "terminal":{"name":"herdr-core","version":"1","ready":true}
        }))
        .unwrap();
        db.seed(&h.0.store,ctx,&fence,r#"
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            SELECT app.current_wid(),k,'d',k,'start',jsonb_build_object('permissions',mode,'effort','high')::text,'succeeded','user',1
            FROM (VALUES ('d:codex:r','readonly'),('d:claude:p','plan'),('d:claude:f','full'),('d:claude:e','edits')) x(k,mode);
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            SELECT app.current_wid(),k||'-bad','d',k,'continue','{','succeeded','user',2
            FROM (VALUES ('d:codex:r'),('d:claude:p'),('d:claude:f'),('d:claude:e'),('d:codex:n')) x(k)"#).await;
        let sessions = [
            ("codex", "r", Some("readonly")),
            ("claude", "p", Some("plan")),
            ("claude", "f", None),
            ("claude", "e", None),
            ("codex", "n", None),
        ];
        let rows = sessions
            .iter()
            .map(|(engine, id, _)| {
                json!({
                    "engine":engine,"nativeId":id,"cwd":"/demo","configDir":"","state":"stopped",
                    "title":"sample","lastActivityAt":2,"permissions":"full"
                })
            })
            .collect::<Vec<_>>();
        let mut directory =
            json!({"type":"cli.sessions","full":true,"seq":1,"removes":[],"upserts":rows});
        h.receive_frame(
            "d",
            socket,
            &mut IncomingFrames::new(Round::default()),
            &mut directory,
        )
        .await
        .unwrap();
        let (sender, mut frames) = mpsc::channel(4);
        h.0.test_frames.set(sender).unwrap();
        for (engine, id, mode) in sessions {
            let reference = format!("{engine}:{id}");
            let key = format!("d:{reference}");
            let listed = h.sessions(ctx, Some(&key)).await.unwrap();
            assert_eq!(listed[0]["permissions"].as_str(), mode);
            assert!(listed[0].get("permissionsUnknown").is_none());
            assert_eq!(
                h.links().unwrap()["d"].sessions[&key]["permissions"].as_str(),
                mode
            );
            for op in ["start", "continue"] {
                let mut body = if op == "start" {
                    json!({"deviceId":"d","engine":engine,"cwd":"/demo","forkFrom":key})
                } else {
                    json!({"key":key})
                };
                body["requestId"] = json!(format!("{op}-{id}"));
                if mode.is_none() {
                    assert!(matches!(
                        h.change(ctx, op, body.clone(), &call()).await,
                        Err(CoreError::Cli {
                            code: CliErrorCode::Invalid,
                            ..
                        })
                    ));
                    assert!(frames.try_recv().is_err());
                    body["permissions"] = json!("ask");
                }
                let request = async { h.change(ctx, op, body, &call()).await };
                let device = async {
                    let (_, current, frame) = frames.recv().await.unwrap();
                    assert_eq!(current, socket);
                    assert_eq!(frame["op"], op);
                    let source = if op == "start" { "forkFrom" } else { "ref" };
                    assert_eq!(frame["args"][source], reference);
                    assert_eq!(frame["args"]["permissions"], mode.unwrap_or("ask"));
                    if id != "n" {
                        assert_eq!(frame["args"]["effort"], "high");
                    }
                    let target = if op == "start" {
                        format!("{engine}:child-{id}")
                    } else {
                        reference.clone()
                    };
                    let mut reply = json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":{"ref":target}});
                    h.receive_frame(
                        "d",
                        socket,
                        &mut IncomingFrames::new(Round::default()),
                        &mut reply,
                    )
                    .await
                    .unwrap();
                };
                let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(request, device)
                })
                .await
                .unwrap();
                result.unwrap();
            }
        }
    }
    isolated(run).await;
}
