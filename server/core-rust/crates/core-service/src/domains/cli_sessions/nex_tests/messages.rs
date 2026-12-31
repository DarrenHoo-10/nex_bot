use super::*;
use core_wire::domains::teams::TeamCall;

pub(super) const OTHER: &str = "d:pi:other";

fn message(id: &str, text: &str) -> TeamCall {
    serde_json::from_value(json!({
        "type":"cli.team.call","callId":id,"requestId":id,"command":"message",
        "ref":"pi:n","args":{"target":"target","text":text}
    }))
    .unwrap()
}

#[tokio::test]
async fn direct_instruction_skips_only_one_matching_card() {
    async fn run(db: Database) {
        let (h, _, device, socket) = prepare(&db).await;
        let user = secret_cards::owner_context(db.wid, "POST", "/api/cli-agents/answer").await;
        let gateway = crate::domains::devices::tests::cli_reader_gateway(user.clone());
        h.bind(&gateway).unwrap();
        let mut other = session();
        other["nativeId"] = json!("other");
        {
            let mut links = h.links().unwrap();
            let l = links.get_mut("d").unwrap();
            l.observe(OTHER, &other);
            l.sessions.insert(OTHER.into(), other.clone());
        }
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_directory("d", &json!({"full":false,"upserts":[other],"removes":[]}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let f = h.0.job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store,&h.0.job,&f,"
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'launch2','d','d:pi:other','start','{}','succeeded','user',1);
            INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,title,created_at,updated_at)
            VALUES(app.current_wid(),'target','d:pi:other','d','pi','Target',1,1);").await;

        let mut input = json!({"text":"请给 target 发消息：原文","actor":"user",
            "delivery":"queue","requestId":"owner-input","clientMessageId":"client"});
        assert!(h.message_instruction(&device, KEY, &input).is_none());
        assert!(h.message_instruction(&h.0.job, KEY, &input).is_none());
        let direct = h.message_instruction(&user, KEY, &input).unwrap();
        input["pasteRanges"] = json!([{"start":0,"length":16}]);
        assert!(h.message_instruction(&user, KEY, &input).is_none());
        input["pasteRanges"] = json!([{"start":3,"length":6},{"start":14,"length":2}]);
        assert_eq!(
            h.message_instruction(&user, KEY, &input),
            Some(direct.clone())
        );
        input.as_object_mut().unwrap().remove("pasteRanges");
        input["ownerMessage"] = json!(direct);
        let c = &h.0.cipher;
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        let sender = tx.cli_message_peer(KEY).await.unwrap();
        let mut draft = input.clone();
        draft["text"] = json!("给 target 发消息：初稿");
        draft["ownerMessage"] = json!(h.message_instruction(&user, KEY, &draft).unwrap());
        let (entry, _) = tx.cli_submit_once(KEY, &draft, c).await.unwrap();
        tx.cli_edit_with_instruction(
            "queue/edit",
            &json!({"entryId":entry["messageId"],"expectedVersion":entry["version"],
                "text":input["text"],"ownerMessage":"untrusted"}),
            c,
            |key, body| h.message_instruction(&user, key, body),
        )
        .await
        .unwrap();
        let op = tx
            .cli_claim(KEY, socket, Some("rpc"), c)
            .await
            .unwrap()
            .unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,
            "result":{"started":true,"turn":1,"delivery":"confirmed"}}),
            c,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // A changed body cannot consume the instruction. A rolled back
        // enqueue must leave it available to the original request.
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        assert!(
            !tx.cli_take_message_instruction(&sender, &["unrelated".into()], "different", c)
                .await
                .unwrap()
        );
        let proof = input["ownerMessage"].as_str().unwrap().to_owned();
        assert!(
            tx.cli_take_message_instruction(&sender, &[proof], "rollback", c)
                .await
                .unwrap()
        );
        drop(tx);

        let mut events = h.0.events.subscribe();
        for id in ["direct", "direct"] {
            let sent = tokio::time::timeout(
                Duration::from_secs(5),
                h.session_message(&device, "d", socket, &message(id, "原文"), &call()),
            )
            .await
            .unwrap();
            assert_eq!(sent["ok"], true, "{sent}");
        }
        // A new request with the very same text now requires confirmation.
        for (id, text, decision) in [("repeat", "原文", "deny"), ("own", "自主消息", "allow")]
        {
            let frame = message(id, text);
            let limit = call();
            let respond = async {
                let visible = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let event = events.recv().await.unwrap();
                        if event["type"] == "requests"
                            && event["requests"][0]["tool"] == SESSION_MESSAGE_TOOL
                        {
                            break event["requests"][0].clone();
                        }
                    }
                })
                .await
                .unwrap();
                assert!(visible.to_string().contains(text));
                let answer = json!({"id":visible["id"],"decision":decision});
                assert!(h.answer_nex(&device, &answer, &call()).await.is_err());
                let mut always = answer.clone();
                always["always"] = json!(true);
                assert!(h.answer_nex(&user, &always, &call()).await.is_err());
                assert!(
                    h.answer_nex(&user, &answer, &call())
                        .await
                        .unwrap()
                        .is_some()
                );
            };
            let (task, ()) = tokio::join!(
                h.session_message(&device, "d", socket, &frame, &limit),
                respond
            );
            assert_eq!(task["ok"], decision == "allow", "{task}");
        }
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        let queue = tx.cli_queue(OTHER, c).await.unwrap();
        assert_eq!(queue["entries"].as_array().unwrap().len(), 2);
        for (i, text) in ["原文", "自主消息"].into_iter().enumerate() {
            assert!(
                queue["entries"][i]["text"]
                    .as_str()
                    .unwrap()
                    .ends_with(text)
            );
        }
    }
    isolated(run).await
}
