INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.memberships(wid,workspace_id,user_id,status)
 VALUES(app.current_wid(),'personal','local-owner','active');
INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
 VALUES(app.current_wid(),'owner','personal','local-owner','native-v1',9007199254740991,1);
INSERT INTO app.client_sessions(wid,session_id,name)
 VALUES(app.current_wid(),'owner','client');
INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
 VALUES(app.current_wid(),'b','personal','local-owner','{}','ask',1);
INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
 VALUES(app.current_wid(),'dev','personal','local-owner','fixture','macos','1','bound','[]',1,1);
INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
 VALUES(app.current_wid(),'dev','shared','personal','local-owner',3,'{}','active',1);
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
 VALUES(app.current_wid(),'conv','b','local-owner','open','personal');
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,
    storage_key,sdk_version,format_version,status,created_at,legacy_seq)
 VALUES(app.current_wid(),'session','personal','local-owner','conv','b','fixture','1','1','active',1,1);
INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,initiated_by_session_id,authorized_session_id)
 VALUES(app.current_wid(),'task','personal','b','local-owner','conv','awaiting_approval',1,9007199254740991,'owner','owner');
INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
 VALUES(app.current_wid(),'task','b','owner','owner-task:task');
INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,
    client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
 VALUES(app.current_wid(),'source','personal','local-owner','b','conv','task','owner',
    'human',1,'start','{"role":"user"}',repeat('a',64),'accepted',1);
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
    runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
    model_id,status,started_at)
 VALUES(app.current_wid(),'run','task','personal','local-owner','conv','b',
    'session',1,'worker','connection',1,'model','active',1);
