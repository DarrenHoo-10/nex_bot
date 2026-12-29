use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{domains::runtime::media::MAX_PHONE_SCREENSHOT_BYTES, legacy_digest::hash};

fn media_read_frame(attachment_ref: &str, offset: u64, limit: u32) -> RunEvent {
    RunEvent::Message(Frame {
        v: core_wire::runner::v1::VERSION,
        seq: 1,
        request_id: Some("req-media".into()),
        run: "run-1".into(),
        generation: 1,
        message: Message::MediaRead {
            attachment_ref: attachment_ref.into(),
            offset,
            limit,
        },
    })
}

async fn read_all_chunks(
    d: &Driver,
    run: &Run,
    attachment_ref: &str,
    chunk_size: u32,
    cache: &mut MediaCache,
) -> std::result::Result<Vec<u8>, FailureCode> {
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let cmd = d
            .process_with_cache(
                run,
                media_read_frame(attachment_ref, offset, chunk_size),
                &call(),
                cache,
            )
            .await
            .unwrap()
            .unwrap();
        match cmd.message {
            Message::MediaChunk {
                offset: got,
                data,
                eof,
            } => {
                assert_eq!(got, offset);
                let bytes = STANDARD.decode(&data).unwrap();
                assert!(bytes.len() <= chunk_size as usize);
                out.extend_from_slice(&bytes);
                offset += bytes.len() as u64;
                if eof {
                    return Ok(out);
                }
            }
            Message::Failure { code } => return Err(code),
            _ => panic!("expected a media chunk or failure"),
        }
    }
}

fn owner_media_seed() -> String {
    let until = now() + 300_000;
    format!(
        r#"
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
INSERT INTO app.user_sessions VALUES
    (app.current_wid(),'sess-owner','personal','local-owner','native-v1',{until},NULL,1),
    (app.current_wid(),'sess-phone','personal','local-owner','native-v1',{until},NULL,1);
INSERT INTO app.client_sessions VALUES
    (app.current_wid(),'sess-owner','OwnerMac',NULL),
    (app.current_wid(),'sess-phone','OwnerAndroid',NULL);
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES
    (app.current_wid(),'b','personal','local-owner','active'),
    (app.current_wid(),'b2','personal','local-owner','active');
INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq) VALUES
    (app.current_wid(),'b','local-owner','personal',5),
    (app.current_wid(),'b2','local-owner','personal',1);
INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version) VALUES
    (app.current_wid(),'b','personal','local-owner','{{"inheritDefaults":true}}','ask',1),
    (app.current_wid(),'b2','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq) VALUES
    (app.current_wid(),'c','b','local-owner','open','personal',2),
    (app.current_wid(),'c2','b','local-owner','open','personal',2);
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at) VALUES
    (app.current_wid(),'r','personal','local-owner','c','b','r','1','1','active',100);
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id) VALUES
    (app.current_wid(),'t','b','local-owner','c','running',100,{until},'personal',1,'sess-owner');
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at) VALUES
    (app.current_wid(),'run-1','t','personal','local-owner','c','b','r',1,'w','conn',1,'model','active',100);
INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
    (app.current_wid(),'t','b','owner','owner-task:t');
INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at) VALUES
    (app.current_wid(),'in-1','personal','local-owner','b','c','t','sess-owner','client-1',1,'start','{{"text":"看图"}}',repeat('a',64),'accepted',100);
INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,session_id,created_at,version) VALUES
    (app.current_wid(),'dev-pc','personal','local-owner','Mac','macos','dcp/1','bound','["device.read","device.computer"]','sess-owner',1,1),
    (app.current_wid(),'dev-phone','personal','local-owner','Phone','android','dcp/1','bound','["device.info","device.phone"]','sess-phone',1,1);
INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at) VALUES
    (app.current_wid(),'dev-pc','shared','personal','local-owner',1,'{{"root":"shared","info":true,"read":true,"exec":true,"computer":true}}','active',1),
    (app.current_wid(),'dev-phone','shared','personal','local-owner',1,'{{"root":"shared","info":true,"read":false,"exec":false,"computer":false,"phone":true}}','active',1);
INSERT INTO app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,local_policy_version,scope_json,status,created_at,expires_at,version) VALUES
    (app.current_wid(),'grant-pc','personal','local-owner','b','dev-pc','shared',1,'{{}}','active',1,{until},1),
    (app.current_wid(),'grant-phone','personal','local-owner','b','dev-phone','shared',1,'{{}}','active',1,{until},1);
"#
    )
}

fn active_run() -> Run {
    Run {
        id: "run-1".into(),
        generation: 1,
        task: Some("t".into()),
        bot: "b".into(),
        conversation: "c".into(),
        runtime: "r".into(),
        deadline: now() + 300_000,
        through: 0,
    }
}

#[test]
fn bounded_media_cache_enforces_entry_and_byte_caps() {
    let mut cache = MediaCache::new();
    // Entry count cap (4): inserting 5 entries evicts the oldest.
    for i in 0..5 {
        cache.insert(&format!("c-{i}"), 0, "h", vec![i as u8; 1024]);
    }
    assert_eq!(cache.entries.len(), MEDIA_CACHE_MAX_ENTRIES);
    assert!(cache.get("c-0", 0, "h").is_none());
    assert!(cache.get("c-1", 0, "h").is_some());
    assert!(cache.get("c-4", 0, "h").is_some());

    // Byte budget cap (16 MiB): three 6 MiB entries cannot all fit; oldest is evicted.
    let mut sized = MediaCache::new();
    sized.insert("big-1", 0, "h1", vec![1; 6 * 1024 * 1024]);
    sized.insert("big-2", 0, "h2", vec![2; 6 * 1024 * 1024]);
    sized.insert("big-3", 0, "h3", vec![3; 6 * 1024 * 1024]);
    assert!(sized.total_bytes <= MEDIA_CACHE_MAX_BYTES);
    assert!(sized.get("big-1", 0, "h1").is_none());
    assert!(sized.get("big-2", 0, "h2").is_some());
    assert!(sized.get("big-3", 0, "h3").is_some());

    // Oversized single entry (> 16 MiB) is not inserted and does not violate cap.
    sized.insert("huge", 0, "hh", vec![9; MEDIA_CACHE_MAX_BYTES + 1]);
    assert!(sized.total_bytes <= MEDIA_CACHE_MAX_BYTES);
    assert!(sized.get("huge", 0, "hh").is_none());

    // Hash mismatch misses, and explicit evict frees bytes.
    assert!(sized.get("big-2", 0, "wrong-hash").is_none());
    sized.evict("big-2", 0);
    assert!(sized.get("big-2", 0, "h2").is_none());
    assert_eq!(sized.total_bytes, 6 * 1024 * 1024);
}

#[tokio::test]
async fn device_read_streams_large_image_via_bounded_cache_and_strips_video_bytes() {
    isolated(|db| async move {
        let d = seeded_driver(&db, &owner_media_seed()).await;
        let run = active_run();

        let big_png: Vec<u8> = (0..(640 * 1024)).map(|i| (i % 251) as u8).collect();
        let big_b64 = STANDARD.encode(&big_png);
        assert!(big_b64.len() > 512 * 1024);
        let img_json = json!({
            "path": "shots/screen.png",
            "mime": "image/png",
            "size": big_png.len(),
            "images": [{"type": "image", "mimeType": "image/png", "data": big_b64}]
        })
        .to_string();
        let img_hash = hash(&img_json);
        let arg_hash = hash(r#"{"action":"device.read","deviceId":"dev-pc","path":"shots/screen.png"}"#);

        let big_video_b64 = STANDARD.encode(vec![0x11_u8; 640 * 1024]);
        let video_json = json!({
            "path": "clips/demo.mp4",
            "mime": "video/mp4",
            "size": 640 * 1024,
            "videos": [{"type": "video", "mimeType": "video/mp4", "data": big_video_b64}]
        })
        .to_string();
        let video_hash = hash(&video_json);
        let video_arg_hash = hash(r#"{"action":"device.read","deviceId":"dev-pc","path":"clips/demo.mp4"}"#);

        // Arbitrary tool attempting to forge an images array + DB media entry.
        let forged_json = json!({
            "stdout": "ok",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(b"forged")}]
        })
        .to_string();
        let forged_hash = hash(&forged_json);

        db.seed_queries(&d.store, &d.ctx, &d.fence, [
        sqlx::query(
            "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,result_json,result_hash,created_at) VALUES
             (app.current_wid(),'call-img','t','run-1','personal','local-owner','c','b','r','e1','p1','device.read','1','device','dev-pc','{\"action\":\"device.read\",\"deviceId\":\"dev-pc\",\"path\":\"shots/screen.png\"}','{}',$1,'succeeded','{}',$2,$3,100),
             (app.current_wid(),'call-vid','t','run-1','personal','local-owner','c','b','r','e2','p2','device.read','1','device','dev-pc','{\"action\":\"device.read\",\"deviceId\":\"dev-pc\",\"path\":\"clips/demo.mp4\"}','{}',$4,'succeeded','{}',$5,$6,101),
             (app.current_wid(),'call-exec','t','run-1','personal','local-owner','c','b','r','e3','p3','device.exec','1','device','dev-pc','{\"action\":\"device.exec\",\"deviceId\":\"dev-pc\",\"command\":\"echo\"}','{}',repeat('e',64),'succeeded','{}',$7,$8,102)",
        )
        .bind(&arg_hash)
        .bind(&img_json)
        .bind(&img_hash)
        .bind(&video_arg_hash)
        .bind(&video_json)
        .bind(&video_hash)
        .bind(&forged_json)
        .bind(&forged_hash),
        sqlx::query(
            "UPDATE app.tool_calls SET media='[{\"attachmentRef\":\"tool-image:call-exec:0\",\"mime\":\"image/png\"}]'::jsonb WHERE id='call-exec'",
        ),
        sqlx::query(
            "INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,received_at,wire_hash,result_hash,version,result_in_tool) VALUES
             (app.current_wid(),'call-img','personal','local-owner','b','device','dev-pc','grant-pc','shared',1,1,'succeeded',1,1,9999999999999,100,105,repeat('w',64),$1,1,true),
             (app.current_wid(),'call-vid','personal','local-owner','b','device','dev-pc','grant-pc','shared',1,1,'succeeded',1,1,9999999999999,101,106,repeat('v',64),$2,1,true)",
        )
        .bind(&img_hash)
        .bind(&video_hash),
        sqlx::query(
            "INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,argument_hash,read_only) VALUES
             (app.current_wid(),'call-img','dev-pc','cred',gen_random_uuid(),gen_random_uuid(),1,1,'t','c','device.read',$1,true),
             (app.current_wid(),'call-vid','dev-pc','cred',gen_random_uuid(),gen_random_uuid(),1,1,'t','c','device.read',$2,true)",
        )
        .bind(&arg_hash)
        .bind(&video_arg_hash),
        ]).await;

        // 1. lookup_tool projects large device.read image into ToolResult.media without base64 or truncation.
        let mut read = d.store.read(&d.ctx).await.unwrap();
        let Reply::Result(img_res) = read.lookup_tool(&run, "call-img").await.unwrap() else {
            panic!("expected image result");
        };
        assert_eq!(img_res.outcome, ToolOutcome::Succeeded);
        assert!(img_res.result.get("images").is_none());
        assert!(img_res.result.get("truncated").is_none());
        assert_eq!(img_res.result["path"], "shots/screen.png");
        assert_eq!(img_res.media.len(), 1);
        assert_eq!(img_res.media[0].attachment_ref, "tool-image:call-img:0");
        assert_eq!(img_res.media[0].mime, "image/png");

        // 2. device.read video strips raw bytes, preserves metadata, and emits no Media.
        let Reply::Result(vid_res) = read.lookup_tool(&run, "call-vid").await.unwrap() else {
            panic!("expected video result");
        };
        assert!(vid_res.media.is_empty());
        assert!(vid_res.result.get("videos").is_none());
        assert!(vid_res.result.get("truncated").is_none());
        assert_eq!(vid_res.result["path"], "clips/demo.mp4");
        assert_eq!(vid_res.result["mime"], "video/mp4");
        assert_eq!(vid_res.result["size"], 640 * 1024);

        // 3. Arbitrary tool cannot forge ToolResult.media.
        let Reply::Result(exec_res) = read.lookup_tool(&run, "call-exec").await.unwrap() else {
            panic!("expected exec result");
        };
        assert!(exec_res.media.is_empty());
        drop(read);

        // 4. Chunked MediaRead streams full 640 KiB image (3 chunks of 256 KiB): 1 miss + 2 cache hits.
        let mut cache = MediaCache::new();
        let streamed = read_all_chunks(&d, &run, "tool-image:call-img:0", 256 * 1024, &mut cache)
            .await
            .unwrap();
        assert_eq!(streamed, big_png);
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 2);

        // 5. Forged tool MediaRead and cross-conversation/cross-bot reads fail closed.
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-exec:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
        let wrong_conv = Run {
            conversation: "c2".into(),
            ..run.clone()
        };
        assert_eq!(
            read_all_chunks(&d, &wrong_conv, "tool-image:call-img:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
        let wrong_bot = Run {
            bot: "b2".into(),
            ..run.clone()
        };
        assert_eq!(
            read_all_chunks(&d, &wrong_bot, "tool-image:call-img:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );

        // 6. Retention pruning invalidates even a hot cached entry immediately.
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.tool_calls SET retention_stage=1 WHERE id='call-img'",
        )
        .await;
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-img:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
    })
    .await;
}

#[tokio::test]
async fn attachment_read_streams_large_image_and_stops_immediately_on_revocation_or_forgetting() {
    isolated(|db| async move {
        let d = seeded_driver(&db, &owner_media_seed()).await;
        let run = active_run();

        let mut big_png = b"\x89PNG\r\n\x1a\n".to_vec();
        big_png.resize(600 * 1024, 0x55);
        let att_json = json!({
            "name": "photo.png",
            "mime": "image/png",
            "size": big_png.len(),
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(&big_png)}]
        })
        .to_string();
        let att_hash = hash(&att_json);

        db.seed_queries(&d.store, &d.ctx, &d.fence, [
        sqlx::query(
            "INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms) VALUES
             (app.current_wid(),'m-att','b','local-owner',1,'user','message','k-att','see [photo.png](/api/attachments/att-1)','t',100)",
        ),
        sqlx::query(
            "INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
             (app.current_wid(),'att-1','b','sess-owner','photo.png','image/png',$1,100,'m-att')",
        )
        .bind(big_png.len() as i64),
        sqlx::query(
            "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,result_json,result_hash,created_at) VALUES
             (app.current_wid(),'call-att','t','run-1','personal','local-owner','c','b','r','e-att','p-att','attachment.read','1','connector','b','{\"action\":\"attachment.read\",\"attachmentId\":\"att-1\"}','{}',repeat('f',64),'succeeded','{}',$1,$2,100)",
        )
        .bind(&att_json)
        .bind(&att_hash),
        ]).await;

        let mut read = d.store.read(&d.ctx).await.unwrap();
        let Reply::Result(res) = read.lookup_tool(&run, "call-att").await.unwrap() else {
            panic!("expected attachment.read result");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded);
        assert!(res.result.get("images").is_none());
        assert_eq!(res.result["name"], "photo.png");
        assert_eq!(res.media.len(), 1);
        assert_eq!(res.media[0].attachment_ref, "tool-image:call-att:0");
        assert_eq!(res.media[0].mime, "image/png");
        drop(read);

        let mut cache = MediaCache::new();
        let streamed = read_all_chunks(&d, &run, "tool-image:call-att:0", 256 * 1024, &mut cache)
            .await
            .unwrap();
        assert_eq!(streamed, big_png);
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 2);

        // Maintenance run (no active task) cannot stream attachment images.
        let maintain = Run {
            task: None,
            ..run.clone()
        };
        assert_eq!(
            read_all_chunks(&d, &maintain, "tool-image:call-att:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );

        // Deleting/revoking the attachment stops reads immediately even when cached.
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "DELETE FROM app.chat_attachments WHERE id='att-1'",
        )
        .await;
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-att:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
    })
    .await;
}

#[tokio::test]
async fn device_phone_screenshot_requires_authorized_private_chat_valid_receipt_and_revocation_checks()
 {
    isolated(|db| async move {
        let d = seeded_driver(&db, &owner_media_seed()).await;
        let run = active_run();

        let mut shot_jpg = b"\xff\xd8\xff\xe0".to_vec();
        shot_jpg.resize(620 * 1024, 0x33);
        let shot_json = json!({
            "text": "已截屏",
            "images": [{"type": "image", "mimeType": "image/jpeg", "data": STANDARD.encode(&shot_jpg)}]
        })
        .to_string();
        let shot_hash = hash(&shot_json);
        let shot_arg_hash = hash(r#"{"action":"device.phone","deviceId":"dev-phone","operation":"screenshot"}"#);

        let state_arg_hash = hash(r#"{"action":"device.phone","deviceId":"dev-phone","operation":"get_state"}"#);
        let over_jpg = vec![0xff_u8; MAX_PHONE_SCREENSHOT_BYTES + 1];
        let over_json = json!({
            "text": "过大截屏",
            "images": [{"type": "image", "mimeType": "image/jpeg", "data": STANDARD.encode(&over_jpg)}]
        })
        .to_string();
        let over_hash = hash(&over_json);

        let priv_snap = r#"{"private":true,"public":false,"channel":null,"policyVersion":1}"#;

        db.seed_queries(&d.store, &d.ctx, &d.fence, [
        sqlx::query(
            "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,result_json,result_hash,created_at) VALUES
             (app.current_wid(),'call-phone-ok','t','run-1','personal','local-owner','c','b','r','ep1','pp1','device.phone','1','device','dev-phone','{\"action\":\"device.phone\",\"deviceId\":\"dev-phone\",\"operation\":\"screenshot\"}','{}',$1,'succeeded',$2,$3,$4,100),
             (app.current_wid(),'call-phone-state','t','run-1','personal','local-owner','c','b','r','ep2','pp2','device.phone','1','device','dev-phone','{\"action\":\"device.phone\",\"deviceId\":\"dev-phone\",\"operation\":\"get_state\"}','{}',$5,'succeeded',$2,$3,$4,101),
             (app.current_wid(),'call-phone-big','t','run-1','personal','local-owner','c','b','r','ep3','pp3','device.phone','1','device','dev-phone','{\"action\":\"device.phone\",\"deviceId\":\"dev-phone\",\"operation\":\"screenshot\"}','{}',$1,'succeeded',$2,$6,$7,102)",
        )
        .bind(&shot_arg_hash)
        .bind(priv_snap)
        .bind(&shot_json)
        .bind(&shot_hash)
        .bind(&state_arg_hash)
        .bind(&over_json)
        .bind(&over_hash),
        sqlx::query(
            "INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,received_at,wire_hash,result_hash,version,result_in_tool) VALUES
             (app.current_wid(),'call-phone-ok','personal','local-owner','b','device','dev-phone','grant-phone','shared',1,1,'succeeded',1,1,9999999999999,100,105,repeat('p',64),$1,1,true),
             (app.current_wid(),'call-phone-state','personal','local-owner','b','device','dev-phone','grant-phone','shared',1,1,'succeeded',1,1,9999999999999,101,106,repeat('q',64),$1,1,true),
             (app.current_wid(),'call-phone-big','personal','local-owner','b','device','dev-phone','grant-phone','shared',1,1,'succeeded',1,1,9999999999999,102,107,repeat('r',64),$2,1,true)",
        )
        .bind(&shot_hash)
        .bind(&over_hash),
        sqlx::query(
            "INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,operation,argument_hash,read_only) VALUES
             (app.current_wid(),'call-phone-ok','dev-phone','cred',gen_random_uuid(),gen_random_uuid(),1,1,'t','c','device.phone','screenshot',$1,true),
             (app.current_wid(),'call-phone-state','dev-phone','cred',gen_random_uuid(),gen_random_uuid(),1,1,'t','c','device.phone','get_state',$2,true),
             (app.current_wid(),'call-phone-big','dev-phone','cred',gen_random_uuid(),gen_random_uuid(),1,1,'t','c','device.phone','screenshot',$1,true)",
        )
        .bind(&shot_arg_hash)
        .bind(&state_arg_hash),
        ]).await;

        // 1. Authorized private-chat screenshot succeeds and streams via bounded cache.
        let mut read = d.store.read(&d.ctx).await.unwrap();
        let Reply::Result(ok_res) = read.lookup_tool(&run, "call-phone-ok").await.unwrap() else {
            panic!("expected phone screenshot result");
        };
        assert!(ok_res.result.get("images").is_none());
        assert_eq!(ok_res.media.len(), 1);
        assert_eq!(ok_res.media[0].attachment_ref, "tool-image:call-phone-ok:0");
        assert_eq!(ok_res.media[0].mime, "image/jpeg");

        // 2. Non-screenshot phone operation (`get_state`) never emits Media and strips base64.
        let Reply::Result(state_res) = read.lookup_tool(&run, "call-phone-state").await.unwrap()
        else {
            panic!("expected get_state result");
        };
        assert!(state_res.result.get("images").is_none());
        assert!(state_res.media.is_empty());

        // 3. Screenshot > 2,000,000 bytes never emits Media and strips base64.
        let Reply::Result(big_res) = read.lookup_tool(&run, "call-phone-big").await.unwrap() else {
            panic!("expected oversized phone result");
        };
        assert!(big_res.result.get("images").is_none());
        assert!(big_res.media.is_empty());
        drop(read);

        let mut cache = MediaCache::new();
        let streamed =
            read_all_chunks(&d, &run, "tool-image:call-phone-ok:0", 256 * 1024, &mut cache)
                .await
                .unwrap();
        assert_eq!(streamed, shot_jpg);
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 2);

        // Non-screenshot and oversized refs fail closed on MediaRead.
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-phone-state:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-phone-big:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );

        // 4. Revoking the phone's local grant policy version immediately blocks even cached reads.
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.device_local_grants SET policy_version=2 WHERE device_id='dev-phone'",
        )
        .await;
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-phone-ok:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );

        // Restore grant policy version, then revoke owner's native session -> blocked.
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.device_local_grants SET policy_version=1 WHERE device_id='dev-phone';
             UPDATE app.user_sessions SET revoked_at=100 WHERE id='sess-owner';",
        )
        .await;
        assert_eq!(
            read_all_chunks(&d, &run, "tool-image:call-phone-ok:0", 64 * 1024, &mut cache).await,
            Err(FailureCode::MediaUnavailable)
        );
    })
    .await;
}
