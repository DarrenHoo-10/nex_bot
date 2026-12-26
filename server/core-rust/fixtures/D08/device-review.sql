-- Synthetic device review referencing the D08 test proposal named call.
INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
 VALUES(app.current_wid(),'d','personal','fixture','local','windows','1','bound','{}',1,1);
INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
 VALUES(app.current_wid(),'d','l','personal','fixture',1,'{}','active',1);
INSERT INTO app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,local_policy_version,scope_json,status,created_at,expires_at,version)
 VALUES(app.current_wid(),'g','personal','fixture','b','d','l',1,'{}','active',1,100,1);
INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,version,result_in_tool)
 VALUES(app.current_wid(),'call','personal','fixture','b','device','d','g','l',1,1,'unknown',1,1,100,1,1,false);
INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,argument_hash,read_only)
 SELECT wid,id,target_id,'credential',gen_random_uuid(),gen_random_uuid(),1,1,task_id,conversation_id,tool_name,argument_hash,false
 FROM app.tool_calls WHERE id='call';
INSERT INTO app.device_receipt_reviews(wid,call_id,device_id,argument_hash,source_cut,source_epoch,recorded_at)
 SELECT wid,id,device_id,argument_hash,cut_id,cut_epoch,2 FROM app.device_dispatch WHERE id='call';
