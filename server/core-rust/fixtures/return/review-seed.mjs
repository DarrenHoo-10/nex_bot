import {seedQueues} from './seed.mjs';

export function owner(s,issuer) {
  s.run("INSERT INTO external_identities VALUES('owner','local-owner','native-v1',?,'boss','active',1,NULL)",issuer);
  s.run("INSERT INTO identity_provider VALUES(1,'nex-user',?,'Fixture','owner',1,1)",issuer);
}
export function binding(s,issuer) {
  s.run("INSERT INTO feishu_account_bindings VALUES('app','tenant','open',?,'boss',1,1)",issuer);
}
export function permissions(s) {
  s.run("INSERT INTO agent_approval_settings VALUES('b','full',1)");
  s.run("INSERT INTO agent_approval_rules VALUES('rule','b','device','d','file',1,1,1)");
  s.run("INSERT INTO auto_approval_settings VALUES(1,1,NULL,NULL,'',1)");
}
export function jobs(s) {
  seedQueues(s);
  s.run("INSERT INTO cli_agent_abandoned_starts VALUES('op','bench','session','d',0,1)");
  s.run("INSERT INTO agent_task_links VALUES('j','b','job','job')");
  s.run("UPDATE agent_jobs SET origin_task_id='r' WHERE id='job'");
  s.run("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at) VALUES('we','personal','local-owner','WeCom','','http','wecom',1)");
  s.run("INSERT INTO personal_wecom_apps(connector_id,wecom_bot_id,bot_secret,bot_id,owner_userid,connection,created_at) VALUES('we','wc',?,'b','sender','connected',1)",s.encrypt('test'));
  s.run("INSERT INTO personal_wecom_task_origins VALUES('r','we','b',1,'chat','single','sender')");
  s.run("INSERT INTO agent_messages VALUES('report','b','personal','local-owner',8,'assistant','result',NULL,'j','ok','job-report:rep',1,'c',NULL)");
  s.run("UPDATE agent_job_reports SET message_id='report', state='ready',waiting_for=NULL WHERE task_id='j'");
  s.run("INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at,ended_at) VALUES('late','personal','local-owner','c','b','s','s','done','failed',1,1,1,99,5,6)");
  s.run("INSERT INTO agent_task_links VALUES('late','b','job','late')");
}
export function projection(s,runtime) {
  s.run("INSERT INTO runtime_sessions(id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at) VALUES('rt','personal','local-owner','c','b','rt','v',1,'closed',1)");
  runtime.db.exec("INSERT INTO projections VALUES('rt','private'); INSERT INTO projection_entries VALUES('rt',1,'e','private')");
}
export function group(s) {
  s.db.exec(`INSERT INTO native_groups(id,name,rules,updated_at) VALUES('group','test','{}',1);
    INSERT INTO group_roots(id,session_id) VALUES('root','s');
    INSERT INTO group_messages(id,group_id,root_id,author,content,mentions,route,created_at) VALUES('g','group','root','person','private','[]','{}',1);
    INSERT INTO group_conversations VALUES('group','b','c',12);
    INSERT INTO bot_cli_dispatches(id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_message_id,shots_dir,shots_json)
      VALUES('dispatch','b','session','test','accepted',1,1,1,'group','g','private','[]');`);
}
export function message(s) {
  s.db.exec(`INSERT INTO agent_messages VALUES('m','b','personal','local-owner',2,'user','message',NULL,NULL,'private','m',1,'c',NULL);
    INSERT INTO chat_attachments VALUES('file','b','s','private.txt','text/plain',42,'',1,'m');
    INSERT INTO assistant_working_notes VALUES('b','private','j',1,1);
    INSERT INTO assistant_memories(id,bot_id,kind,title,content,refs_json,created_at,updated_at)
      VALUES('memo','b','fact','title','private','[{"id":"m"}]',1,1);`);
  s.run("UPDATE chat_attachments SET ciphertext=? WHERE id='file'",s.encrypt('test'));
}
