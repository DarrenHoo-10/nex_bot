-- The approval FK includes the workspace, owner and argument digest.
-- Keep the service route and store scenarios on the same D07/D08 records.
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
    VALUES(app.current_wid(),'conv','b','local-owner','open');
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,
    storage_key,sdk_version,format_version,status,created_at)
    VALUES(app.current_wid(),'session','personal','local-owner','conv','b','fixture','1','1','active',1);
INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
    VALUES(app.current_wid(),'task','personal','b','local-owner','conv','awaiting_approval',1,9007199254740991);
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
    runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
    model_id,status,started_at)
    VALUES(app.current_wid(),'run','task','personal','local-owner','conv','b',
        'session',1,'worker','connection',1,'model','active',1);
INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
    bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,
    target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
    SELECT app.current_wid(),call_id,'task','run','personal','local-owner','conv',
        'b','session','entry',call_id,'device.exec','1','device','dev',
        '{"action":"device.exec","deviceId":"dev"}','{}',repeat('a',64),'awaiting_approval',2
    FROM unnest(ARRAY['request','call','cancel','expired','changed','current','sensitive',
                      'race','busy','invalid','ok']) AS calls(call_id);
