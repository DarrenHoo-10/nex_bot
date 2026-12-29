-- Minimal synthetic source schema with the v141 column names and key order.
CREATE TABLE users(id TEXT PRIMARY KEY,status TEXT);
CREATE TABLE bots(id TEXT PRIMARY KEY,workspace_id TEXT,owner_user_id TEXT,status TEXT);
CREATE TABLE a2a_messages (
  id TEXT,
  call_id TEXT,
  parent_task_id TEXT,
  sender_bot_id TEXT,
  receiver_bot_id TEXT,
  child_conversation_id TEXT,
  child_task_id TEXT,
  root_task_id TEXT,
  depth INTEGER,
  status TEXT,
  payload TEXT,
  result TEXT,
  created_at INTEGER,
  finished_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE agent_inboxes (
  bot_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  active_task_id TEXT,
  read_seq INTEGER,
  next_seq INTEGER,
  PRIMARY KEY (bot_id)
);
CREATE TABLE agent_input_receipts (
  bot_id TEXT,
  client_message_id TEXT,
  request_hash TEXT,
  task_id TEXT,
  conversation_id TEXT,
  PRIMARY KEY (bot_id, client_message_id)
);
CREATE TABLE agent_journal (
  task_id TEXT,
  bot_id TEXT,
  objective TEXT,
  result TEXT,
  created_at INTEGER,
  PRIMARY KEY (task_id)
);
CREATE TABLE agent_messages (
  id TEXT,
  bot_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  seq INTEGER,
  role TEXT,
  kind TEXT,
  sender_bot_id TEXT,
  task_id TEXT,
  content TEXT,
  source_key TEXT,
  created_at INTEGER,
  conversation_id TEXT,
  deleted_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE agent_topic_children (
  conversation_id TEXT,
  root_conversation_id TEXT,
  PRIMARY KEY (conversation_id)
);
CREATE TABLE agent_topic_edits (
  bot_id TEXT,
  client_id TEXT,
  request_hash TEXT,
  PRIMARY KEY (bot_id, client_id)
);
CREATE TABLE agent_topic_inputs (
  position INTEGER PRIMARY KEY AUTOINCREMENT,
  bot_id TEXT,
  client_id TEXT,
  request_hash TEXT,
  conversation_id TEXT,
  message_id TEXT,
  content TEXT,
  session_id TEXT,
  task_id TEXT,
  status TEXT,
  model_selection_json TEXT
);
CREATE TABLE agent_topics (
  conversation_id TEXT,
  bot_id TEXT,
  audience TEXT,
  source_context TEXT,
  read_seq INTEGER,
  created_at INTEGER,
  PRIMARY KEY (conversation_id)
);
CREATE TABLE assistant_conversations (
  bot_id TEXT,
  conversation_id TEXT,
  PRIMARY KEY (bot_id)
);
CREATE TABLE conversation_inputs (
  id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  bot_id TEXT,
  conversation_id TEXT,
  task_id TEXT,
  sender_session_id TEXT,
  client_message_id TEXT,
  input_seq INTEGER,
  input_kind TEXT,
  content_json TEXT,
  request_hash TEXT,
  status TEXT,
  discarded_reason TEXT,
  created_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE conversation_note_counters (
  conversation_id TEXT,
  bot_id TEXT,
  next_seq INTEGER,
  PRIMARY KEY (conversation_id)
);
CREATE TABLE conversation_note_item_history (
  id TEXT,
  conversation_id TEXT,
  item_id TEXT,
  bot_id TEXT,
  kind TEXT,
  text TEXT,
  source TEXT,
  task_id TEXT,
  edited_by_task_id TEXT,
  created_at INTEGER,
  archived_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE conversation_note_items (
  conversation_id TEXT,
  id TEXT,
  seq INTEGER,
  bot_id TEXT,
  kind TEXT,
  text TEXT,
  source TEXT,
  task_id TEXT,
  created_at INTEGER,
  updated_at INTEGER,
  deleted_at INTEGER,
  delete_reason TEXT,
  deleted_by_task_id TEXT,
  delete_source TEXT,
  PRIMARY KEY (conversation_id, id)
);
CREATE TABLE conversations (
  id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  bot_id TEXT,
  title TEXT,
  status TEXT,
  legacy_thread_id TEXT,
  next_input_seq INTEGER,
  created_at INTEGER,
  version INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE message_deletion_jobs (
  id TEXT,
  bot_id TEXT,
  group_id TEXT,
  message_ids TEXT,
  cursor INTEGER,
  document_cursor INTEGER,
  ledger_cursor INTEGER,
  created_at INTEGER,
  next_attempt INTEGER,
  attempts INTEGER,
  completed_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE message_forward_receipts (
  id TEXT,
  request_hash TEXT,
  PRIMARY KEY (id)
);
CREATE TABLE transcript (
  id TEXT,
  conversation_id TEXT,
  task_id TEXT,
  role TEXT,
  content TEXT,
  source_key TEXT,
  created_at INTEGER,
  stream_progress TEXT,
  PRIMARY KEY (id)
);
CREATE TABLE runtime_sessions (
  id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  conversation_id TEXT,
  bot_id TEXT,
  storage_key TEXT,
  sdk_version TEXT,
  format_version TEXT,
  status TEXT,
  created_at INTEGER,
  version INTEGER,
  PRIMARY KEY (id)
);
INSERT INTO users VALUES('fixture','active');
INSERT INTO bots VALUES('b','personal','fixture','active');
INSERT INTO agent_inboxes VALUES('b','personal','fixture',NULL,0,4);
INSERT INTO conversations VALUES('c','personal','fixture','b','fixture','open',NULL,1,100,1);
INSERT INTO runtime_sessions VALUES('r','personal','fixture','c','b','r','1','pi-public-v1','active',100,1);
INSERT INTO transcript(rowid,id,conversation_id,role,content,source_key,created_at)
 VALUES(7,'z','c','user','先','t1',42),(8,'a','c','assistant','后','t2',42);
INSERT INTO agent_messages(rowid,id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,source_key,created_at,conversation_id)
 VALUES(6,'x','b','personal','fixture',1,'user','message','测试中文','input:x',42,'c'),
 (7,'z','b','personal','fixture',2,'assistant','message','汉字_%ABC','answer:a',42,'c'),
 (8,'a','b','personal','fixture',3,'assistant','message','汉字abc','answer:z',42,'c');
INSERT INTO agent_topics(conversation_id,bot_id,audience,source_context,read_seq,created_at)
 VALUES('c','b','private','{}',0,42);
INSERT INTO agent_topic_inputs(position,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status)
 VALUES(91,'b','client-x','hx','c','x','测试中文','s','pending'),
       (104,'b','client-z','hz','c','z','汉字_%ABC','s','cancelled');
