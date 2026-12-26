CREATE TABLE app.personal_feishu_apps (
  wid uuid NOT NULL REFERENCES control.workspace,
  connector_id text NOT NULL,
  app_id text NOT NULL,
  brand text NOT NULL,
  app_secret text NOT NULL,
  owner_open_id text,
  bind_code text,
  bind_expires_at bigint,
  bot_id text NOT NULL,
  bot_open_id text,
  user_token text,
  user_scopes_json text NOT NULL DEFAULT '[]',
  user_token_expires_at bigint,
  refresh_state text, refresh_attempt uuid, refresh_epoch bigint, refresh_at bigint,
  connection text NOT NULL DEFAULT 'idle',
  error text,
  created_at bigint NOT NULL,
  bot_name text,
  bot_avatar text,
  profile_revision bigint NOT NULL DEFAULT 0,
  profile_status text,
  UNIQUE(wid,app_id),CHECK(brand IN ('feishu','lark')),
  PRIMARY KEY(wid,connector_id)
);
-- Safe connector identity only. Never place shared credentials in W.
CREATE TABLE app.feishu_shared_apps(
 wid uuid REFERENCES control.workspace, connector_id text, app_id text NOT NULL, brand text NOT NULL,
 bot_id text NOT NULL, bot_open_id text, created_at bigint NOT NULL,
 PRIMARY KEY(wid,connector_id), UNIQUE(wid,app_id)
);
CREATE TABLE app.personal_feishu_outbound (
  wid uuid NOT NULL REFERENCES control.workspace,
  source_key text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  message_id text,
  created_at bigint NOT NULL,
  job_id text,
  PRIMARY KEY(wid,source_key)
);
CREATE TABLE app.personal_feishu_messages (
  client_id text,
  wid uuid NOT NULL REFERENCES control.workspace,
  message_id text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  chat_type text NOT NULL,
  sender_open_id text NOT NULL,
  task_id text,
  created_at bigint NOT NULL,
  inline bigint NOT NULL DEFAULT 0,
  trigger_reason text,
  conversation_id text,
  root_id text,
  parent_id text,
  thread_id text,
  payload text,
  state text NOT NULL DEFAULT 'pending',
  attempts bigint NOT NULL DEFAULT 0,
  next_at bigint NOT NULL DEFAULT 0,
  error text,
  legacy_seq bigint NOT NULL, UNIQUE(wid,legacy_seq),
  binding jsonb,
  PRIMARY KEY(wid,app_id,chat_id,message_id)
);
CREATE TABLE app.feishu_topic_aliases (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  alias text NOT NULL,
  conversation_id text NOT NULL,
  root_id text NOT NULL,
  job_id text,
  PRIMARY KEY(wid,app_id,chat_id,alias)
);
CREATE TABLE app.feishu_destinations (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  chat_type text NOT NULL,
  actor_open_id text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  enabled bigint NOT NULL DEFAULT 1,
  binding jsonb,
  PRIMARY KEY(wid,app_id,chat_id)
);
CREATE TABLE app.feishu_subscription_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  call_id text NOT NULL,
  request_hash text NOT NULL,
  result_json text NOT NULL,
  PRIMARY KEY(wid,call_id)
);
CREATE TABLE app.feishu_subscriptions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  instance_id text NOT NULL,
  kinds_json text NOT NULL,
  scenarios_json text NOT NULL,
  audience text NOT NULL,
  enabled bigint NOT NULL,
  version bigint NOT NULL,
  updated_at bigint NOT NULL,
  UNIQUE(wid,app_id,chat_id,instance_id),
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_delivery_parts (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  source_key text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  conversation_id text NOT NULL,
  root_id text,
  job_id text,
  content text NOT NULL,
  part bigint NOT NULL,
  operation text NOT NULL DEFAULT 'send',
  target_id text,
  message_id text,
  uuid text NOT NULL,
  state text NOT NULL DEFAULT 'pending',
  attempts bigint NOT NULL DEFAULT 0,
  next_at bigint NOT NULL DEFAULT 0,
  subscription_id text,
  subscription_version bigint,
  content_kind text,
  audience text NOT NULL DEFAULT 'private',
  actor_open_id text,
  created_at bigint NOT NULL,
  scenario text NOT NULL DEFAULT 'proactive',
  first_post_at bigint,
  post_tracking_version bigint NOT NULL DEFAULT 0,
  error text,
  inline bigint NOT NULL DEFAULT 0,
  msg_type text NOT NULL DEFAULT 'interactive',
  UNIQUE(wid,source_key,app_id,chat_id,part),
  attempt uuid, claim_epoch bigint, started_at bigint, binding jsonb,
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_delivery_reconciliations (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  part_id text NOT NULL,
  action text NOT NULL,
  actor text NOT NULL,
  evidence text NOT NULL,
  message_id text,
  previous_uuid text NOT NULL,
  first_post_at bigint,
  recorded_at bigint NOT NULL,
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_reply_cursors (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  seq bigint NOT NULL,
  PRIMARY KEY(wid,bot_id)
);
CREATE TABLE app.feishu_reply_waiting (
  next_at bigint NOT NULL DEFAULT 0, reason text NOT NULL DEFAULT 'placeholder',
  wid uuid NOT NULL REFERENCES control.workspace,
  message_id text NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,message_id)
);
CREATE TABLE app.feishu_group_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  name text,
  kind text NOT NULL DEFAULT 'group',
  members bigint,
  trigger text NOT NULL DEFAULT 'topic',
  session text NOT NULL DEFAULT 'new-topic',
  context text NOT NULL DEFAULT '',
  conversation_id text,
  in_group bigint NOT NULL DEFAULT 1,
  version bigint NOT NULL DEFAULT 1,
  refreshed_at bigint,
  updated_at bigint NOT NULL,
  avatar_url text,
  reply_in_thread bigint NOT NULL DEFAULT 0,
  jev_config_json text NOT NULL DEFAULT '{}',
  CHECK(kind IN ('group','topic')),CHECK(trigger IN ('always','topic','ambient','never','jev')),
  PRIMARY KEY(wid,app_id,chat_id)
);
CREATE TABLE app.feishu_jev_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  config_json text NOT NULL DEFAULT '{}',
  version bigint NOT NULL DEFAULT 1,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_users (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  open_id text NOT NULL,
  name text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,app_id,open_id)
);
CREATE TABLE app.feishu_chat_history (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  message_id text NOT NULL,
  sender_open_id text NOT NULL,
  sender_name text NOT NULL DEFAULT '',
  is_bot bigint NOT NULL DEFAULT 0,
  msg_type text NOT NULL DEFAULT 'text',
  text_content text NOT NULL DEFAULT '',
  parent_id text,
  root_id text,
  thread_id text,
  mentions_json text NOT NULL DEFAULT '[]',
  image_key text,
  file_key text,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL, UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,app_id,chat_id,message_id)
);
CREATE TABLE app.feishu_task_actions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  task_id text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  action text NOT NULL,
  message_id text,
  detail_json text NOT NULL DEFAULT '{}',
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_stickers (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  name text NOT NULL,
  tags_json text NOT NULL DEFAULT '[]',
  usage_hint text NOT NULL DEFAULT '',
  source_kind text NOT NULL DEFAULT 'local_image',
  local_path text,
  mime text NOT NULL DEFAULT 'image/png',
  content_hash text,
  use_count bigint NOT NULL DEFAULT 0,
  last_used_at bigint,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.feishu_sticker_keys (
  wid uuid NOT NULL REFERENCES control.workspace,
  sticker_id text NOT NULL,
  app_id text NOT NULL,
  sticker_file_key text,
  image_key text,
  updated_at bigint NOT NULL,
  FOREIGN KEY(wid,sticker_id) REFERENCES app.feishu_stickers ON DELETE CASCADE,
  PRIMARY KEY(wid,sticker_id,app_id)
);
CREATE TABLE app.feishu_jev_decisions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  app_id text NOT NULL,
  chat_id text NOT NULL,
  message_id text NOT NULL,
  sender_name text NOT NULL DEFAULT '',
  preview text NOT NULL DEFAULT '',
  outcome text NOT NULL,
  reason text NOT NULL,
  named double precision,
  followup double precision,
  banter double precision,
  error text,
  created_at bigint NOT NULL,
  interaction_json text,
  legacy_seq bigint NOT NULL, UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);

-- Local object table. Never dereference a path from the old database at runtime.
CREATE TABLE app.feishu_images (
 wid uuid REFERENCES control.workspace, sticker_id text, bytes bytea NOT NULL,
 PRIMARY KEY(wid,sticker_id), FOREIGN KEY(wid,sticker_id) REFERENCES app.feishu_stickers ON DELETE CASCADE
);
CREATE TABLE app.feishu_limits(wid uuid PRIMARY KEY REFERENCES control.workspace);
CREATE TABLE app.feishu_receipts(
 wid uuid REFERENCES control.workspace, source_key text, digest text NOT NULL, receipt_id text NOT NULL,
 response jsonb, PRIMARY KEY(wid,source_key)
);
CREATE TABLE app.feishu_nonce(
 wid uuid REFERENCES control.workspace, nonce text, deadline bigint NOT NULL, PRIMARY KEY(wid,nonce)
);
CREATE TABLE app.feishu_flows(
 wid uuid REFERENCES control.workspace, kind text, generation uuid NOT NULL, stage text NOT NULL,
 owner_id text NOT NULL, payload text, scan_cipher text, scan_digest text, url text, expires_at bigint,
 next_at bigint NOT NULL DEFAULT 0, error text, PRIMARY KEY(wid,kind)
);
CREATE INDEX feishu_pending_msgs ON app.personal_feishu_messages(wid,next_at,created_at,legacy_seq) WHERE state IN ('pending','retry') AND payload IS NOT NULL;
CREATE INDEX feishu_task_msg ON app.personal_feishu_messages(wid,task_id,created_at DESC,legacy_seq DESC);
CREATE INDEX feishu_queue ON app.feishu_delivery_parts(wid,next_at,created_at,part,id) WHERE state='pending';
CREATE INDEX feishu_unknown ON app.feishu_delivery_parts(wid,started_at) WHERE state='sending';
CREATE INDEX feishu_first_post ON app.feishu_delivery_parts(wid,first_post_at) WHERE state='pending' AND first_post_at IS NOT NULL;
CREATE INDEX feishu_deliveries ON app.feishu_delivery_parts(wid,created_at DESC,source_key,part,id);
CREATE INDEX feishu_evidence ON app.feishu_delivery_reconciliations(wid,part_id,recorded_at,id);
CREATE INDEX feishu_waiting ON app.feishu_reply_waiting(wid,next_at,created_at,message_id);
CREATE INDEX feishu_hist ON app.feishu_chat_history(wid,app_id,chat_id,created_at DESC,legacy_seq DESC);
CREATE INDEX feishu_jev_recent ON app.feishu_jev_decisions(wid,app_id,chat_id,created_at DESC,legacy_seq DESC);
CREATE INDEX feishu_jev_all ON app.feishu_jev_decisions(wid,app_id,created_at DESC,legacy_seq DESC);
CREATE INDEX feishu_actions ON app.feishu_task_actions(wid,task_id);
CREATE INDEX feishu_avatars ON app.feishu_group_settings(wid,app_id,COALESCE(refreshed_at,updated_at) DESC,chat_id);
CREATE INDEX feishu_subscriptions_list ON app.feishu_subscriptions(wid,updated_at DESC,id);
CREATE INDEX feishu_subscriber ON app.feishu_subscriptions(wid,instance_id,id) WHERE enabled=1;
CREATE INDEX feishu_stickers_list ON app.feishu_stickers(wid,use_count DESC,created_at DESC,id);
CREATE INDEX feishu_stickers_hash ON app.feishu_stickers(wid,content_hash);
CREATE INDEX feishu_nonce_expiry ON app.feishu_nonce(wid,deadline);
CREATE INDEX feishu_approval_chat ON app.feishu_destinations(wid,app_id,actor_open_id) WHERE enabled=1 AND chat_type='p2p';

DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY[
   'app.personal_feishu_apps',
   'app.feishu_shared_apps',
   'app.personal_feishu_outbound',
   'app.personal_feishu_messages',
   'app.feishu_topic_aliases',
   'app.feishu_destinations',
   'app.feishu_subscription_receipts',
   'app.feishu_subscriptions',
   'app.feishu_delivery_parts',
   'app.feishu_delivery_reconciliations',
   'app.feishu_reply_cursors',
   'app.feishu_reply_waiting',
   'app.feishu_group_settings',
   'app.feishu_jev_settings',
   'app.feishu_users',
   'app.feishu_chat_history',
   'app.feishu_task_actions',
   'app.feishu_stickers',
   'app.feishu_sticker_keys',
   'app.feishu_jev_decisions',
   'app.feishu_images',
   'app.feishu_limits',
   'app.feishu_receipts',
   'app.feishu_nonce',
   'app.feishu_flows']::regclass[]
 LOOP
   PERFORM control.protect(t);
   PERFORM control.guard(t);
   EXECUTE format('CREATE TRIGGER feishu_changed AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
SELECT control.attach_legacy_seq('app.personal_feishu_messages','legacy_seq');
SELECT control.attach_legacy_seq('app.feishu_chat_history','legacy_seq',true);
SELECT control.attach_legacy_seq('app.feishu_jev_decisions','legacy_seq');
-- Deferred FKs: personal_feishu_apps(wid,connector_id) -> personal_connectors(wid,id) ON DELETE CASCADE, (wid,bot_id) -> bots(wid,id).
CREATE INDEX feishu_client_msg ON app.personal_feishu_messages(wid,client_id) WHERE client_id IS NOT NULL;
CREATE INDEX feishu_private_order ON app.personal_feishu_apps(wid,created_at,connector_id);
CREATE INDEX feishu_profiles ON app.personal_feishu_apps(wid,created_at,connector_id) WHERE profile_status='pending';
CREATE INDEX feishu_card_receipt ON app.feishu_delivery_parts(wid,app_id,chat_id,message_id) WHERE state='sent';
CREATE INDEX feishu_lookup ON app.feishu_delivery_parts(wid,next_at,id) WHERE state='unknown' AND binding IS NOT NULL;
CREATE INDEX feishu_group_recent ON app.feishu_group_settings(wid,app_id,refreshed_at DESC) WHERE in_group=1;

SELECT control.register_bot_table('app.personal_feishu_apps','清理','D19 停止收发，断开专属绑定');
SELECT control.register_bot_table('app.feishu_shared_apps','清理','D19 撤销目标和订阅，删除或改绑本地映射');
SELECT control.register_bot_table('app.feishu_reply_cursors','清理','D19 删除该 Bot 的回复游标');
