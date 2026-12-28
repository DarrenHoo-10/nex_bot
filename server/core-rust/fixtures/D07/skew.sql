-- Fixed PG17 review distribution. Bound, real import role, all triggers on.
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,legacy_seq)
  VALUES(app.current_wid(),'b','personal','fixture','active',1);
INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq)
  VALUES(app.current_wid(),'b','fixture','personal',500001);
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,status,legacy_seq)
  SELECT app.current_wid(),CASE i WHEN 0 THEN 'c_main' ELSE 'c_t'||i END,'b','fixture','personal','open',1+i
  FROM generate_series(0,900) i;
INSERT INTO app.assistant_conversations VALUES(app.current_wid(),'b','c_main');
INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
  SELECT app.current_wid(),'c_t'||n,'b','private','{}',1 FROM generate_series(1,740) n;
INSERT INTO app.native_groups VALUES(app.current_wid(),'g','name','{}',1,0,0,1,'b',NULL);
INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
-- page 210000
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,workspace_id,conversation_id,status,created_at,deadline_at,ended_at,legacy_seq)
  SELECT app.current_wid(),'t'||n,'b','fixture','personal',
    CASE WHEN n<=120000 THEN 'c_main' ELSE 'c_t'||(1+(n-120001)/100) END,
    'succeeded',n,n+2,n+1,n FROM generate_series(@start,@end) n;
-- page 170000
INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,
    sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
  SELECT app.current_wid(),'i'||n,'personal','fixture','b',
    CASE WHEN n<=120000 THEN 'c_main' ELSE 'c_t'||(1+(n-120001)/100) END,
    't'||n,'s','client'||n,n,'start','{"text":"probe"}',repeat('a',64),'accepted',n FROM generate_series(@start,@end) n;
-- page 500000
INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id,task_id,legacy_seq)
  SELECT app.current_wid(),'m'||n,'personal','b','fixture',n,'user','message','notice-'||n,
    CASE WHEN n<=120000 THEN 'agent-input:b:client'||n
         WHEN n=315000 THEN 'agent-input:b:client121701' ELSE 'legacy:src'||n END,n,
    CASE WHEN n<=300000 THEN 'c_main' WHEN n>315000 THEN 'c_t'||(1+(n-315001)/250) END,
    CASE WHEN n<=120000 THEN 't'||n WHEN n BETWEEN 300001 AND 310000 THEN 't'||(n-300000) END,n
    FROM generate_series(@start,@end) n;
-- page 10000
INSERT INTO app.group_messages(wid,seq,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
  SELECT app.current_wid(),n,'group'||n,'g','root','owner','text','[]','direct','',n,0 FROM generate_series(@start,@end) n;
INSERT INTO app.group_task_origins
  SELECT app.current_wid(),'t'||(200000+n),'root','g',1 FROM generate_series(@start,@end) n;
INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt,legacy_seq)
  SELECT app.current_wid(),'d'||n,'g','root','group'||n,'b','respond','done','','t'||(200000+n),0,1,n FROM generate_series(@start,@end) n;
INSERT INTO app.context_checkpoints
  SELECT app.current_wid(),'k'||n,'b','t'||n,CASE WHEN n=1 THEN 'c_main' ELSE 'other'||n END,'summary','a','b',10,10 FROM generate_series(@start,@end) n;
-- page 1
INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms) VALUES
  (app.current_wid(),'c_main',0,'root',NULL,1,'session_start','{"model":"test"}',0),
  (app.current_wid(),'c_t18',0,'other',NULL,1,'session_start','{"model":"test"}',0),
  (app.current_wid(),'c_t18',1,'cold','other',1,'notice','{"role":"user","content":[]}',1);
-- page 20000
INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms)
  SELECT app.current_wid(),'c_main',n,'e'||n,CASE WHEN n=1 THEN 'root' ELSE 'e'||(n-1) END,1,
     CASE WHEN n=5 THEN 'branch' WHEN n%400=0 THEN 'summary' ELSE 'notice' END,
     CASE WHEN n=5 THEN '{"branch_id":"branch","from_event_id":"e4"}'::jsonb
          WHEN n%400=0 THEN jsonb_build_object('from',0,'through',n-1,'history_through',n-1,'content','[]'::jsonb)
          ELSE '{"role":"user","content":[]}'::jsonb END,
     CASE WHEN n%400<>0 AND n<>5 THEN 'message:m'||n END,n FROM generate_series(@start,@end) n;
-- page 1
INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
  VALUES(app.current_wid(),'c_main',20000,'e20000','test','{}'),(app.current_wid(),'c_t18',1,'cold','test','{}');
