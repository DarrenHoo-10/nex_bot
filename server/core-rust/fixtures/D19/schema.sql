CREATE TABLE personal_feishu_apps (
 connector_id TEXT PRIMARY KEY,
 app_id TEXT NOT NULL UNIQUE, brand TEXT NOT NULL CHECK(brand IN ('feishu','lark')),
 app_secret TEXT NOT NULL, owner_open_id TEXT, bind_code TEXT, bind_expires_at INTEGER,
 bot_id TEXT NOT NULL, bot_open_id TEXT,
 user_token TEXT, user_scopes_json TEXT NOT NULL DEFAULT '[]', user_token_expires_at INTEGER,
 connection TEXT NOT NULL DEFAULT 'idle' CHECK(connection IN ('idle','connected','busy','disabled','error')),
 error TEXT, created_at INTEGER NOT NULL
, bot_name TEXT, bot_avatar TEXT, profile_revision INTEGER NOT NULL DEFAULT 0, profile_status TEXT) STRICT;
CREATE TABLE personal_feishu_outbound (
 source_key TEXT PRIMARY KEY, app_id TEXT NOT NULL, chat_id TEXT NOT NULL,
 message_id TEXT, created_at INTEGER NOT NULL
, job_id TEXT) STRICT;
CREATE TABLE personal_feishu_messages (message_id TEXT NOT NULL, app_id TEXT NOT NULL,
        chat_id TEXT NOT NULL,chat_type TEXT NOT NULL,sender_open_id TEXT NOT NULL,task_id TEXT,created_at INTEGER NOT NULL, inline INTEGER NOT NULL DEFAULT 0, trigger_reason TEXT, conversation_id TEXT, root_id TEXT, parent_id TEXT, thread_id TEXT, payload TEXT, state TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0, error TEXT,
        PRIMARY KEY(app_id,chat_id,message_id)) STRICT;
CREATE TABLE feishu_topic_aliases (app_id TEXT NOT NULL,chat_id TEXT NOT NULL,alias TEXT NOT NULL,
      conversation_id TEXT NOT NULL,root_id TEXT NOT NULL,job_id TEXT,PRIMARY KEY(app_id,chat_id,alias)) STRICT;
CREATE TABLE feishu_destinations (app_id TEXT NOT NULL,chat_id TEXT NOT NULL,chat_type TEXT NOT NULL,
      actor_open_id TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1,enabled INTEGER NOT NULL DEFAULT 1,
      PRIMARY KEY(app_id,chat_id)) STRICT;
CREATE TABLE feishu_subscription_receipts (call_id TEXT PRIMARY KEY,request_hash TEXT NOT NULL,result_json TEXT NOT NULL) STRICT;
CREATE TABLE feishu_subscriptions (id TEXT PRIMARY KEY,app_id TEXT NOT NULL,chat_id TEXT NOT NULL,
      instance_id TEXT NOT NULL,kinds_json TEXT NOT NULL,scenarios_json TEXT NOT NULL,audience TEXT NOT NULL,
      enabled INTEGER NOT NULL,version INTEGER NOT NULL,updated_at INTEGER NOT NULL,
      UNIQUE(app_id,chat_id,instance_id)) STRICT;
CREATE TABLE feishu_delivery_parts (id TEXT PRIMARY KEY,source_key TEXT NOT NULL,app_id TEXT NOT NULL,chat_id TEXT NOT NULL,
      conversation_id TEXT NOT NULL,root_id TEXT,job_id TEXT,content TEXT NOT NULL,part INTEGER NOT NULL,
      operation TEXT NOT NULL DEFAULT 'send',target_id TEXT,message_id TEXT,uuid TEXT NOT NULL,
      state TEXT NOT NULL DEFAULT 'pending',attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0,
      subscription_id TEXT,subscription_version INTEGER,content_kind TEXT,audience TEXT NOT NULL DEFAULT 'private',
      actor_open_id TEXT,created_at INTEGER NOT NULL, scenario TEXT NOT NULL DEFAULT 'proactive', first_post_at INTEGER, post_tracking_version INTEGER NOT NULL DEFAULT 0, error TEXT, inline INTEGER NOT NULL DEFAULT 0, msg_type TEXT NOT NULL DEFAULT 'interactive',UNIQUE(source_key,app_id,chat_id,part)) STRICT;
CREATE TABLE feishu_delivery_reconciliations (
      id TEXT PRIMARY KEY,part_id TEXT NOT NULL,action TEXT NOT NULL,actor TEXT NOT NULL,
      evidence TEXT NOT NULL,message_id TEXT,previous_uuid TEXT NOT NULL,first_post_at INTEGER,
      recorded_at INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_reply_cursors (bot_id TEXT PRIMARY KEY,seq INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_reply_waiting (message_id TEXT PRIMARY KEY,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_group_settings (app_id TEXT NOT NULL,chat_id TEXT NOT NULL,
        name TEXT,kind TEXT NOT NULL DEFAULT 'group' CHECK(kind IN ('group','topic')),members INTEGER,
        trigger TEXT NOT NULL DEFAULT 'topic' CHECK(trigger IN ('always','topic','ambient','never','jev')),
        session TEXT NOT NULL DEFAULT 'new-topic' CHECK(session IN ('chat-topic','chat','new-topic')),
        context TEXT NOT NULL DEFAULT '',conversation_id TEXT,in_group INTEGER NOT NULL DEFAULT 1,
        version INTEGER NOT NULL DEFAULT 1,refreshed_at INTEGER,updated_at INTEGER NOT NULL,
        avatar_url TEXT,reply_in_thread INTEGER NOT NULL DEFAULT 0,jev_config_json TEXT NOT NULL DEFAULT '{}',
        PRIMARY KEY(app_id,chat_id)) STRICT;
CREATE TABLE feishu_jev_settings (
      id INTEGER PRIMARY KEY CHECK(id = 1),
      config_json TEXT NOT NULL DEFAULT '{}',
      version INTEGER NOT NULL DEFAULT 1,
      updated_at INTEGER NOT NULL
    ) STRICT;
CREATE TABLE feishu_users (
      app_id TEXT NOT NULL,
      open_id TEXT NOT NULL,
      name TEXT NOT NULL,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY(app_id, open_id)
    ) STRICT;
CREATE TABLE feishu_chat_history (
      app_id TEXT NOT NULL,
      chat_id TEXT NOT NULL,
      message_id TEXT NOT NULL,
      sender_open_id TEXT NOT NULL,
      sender_name TEXT NOT NULL DEFAULT '',
      is_bot INTEGER NOT NULL DEFAULT 0,
      msg_type TEXT NOT NULL DEFAULT 'text',
      text_content TEXT NOT NULL DEFAULT '',
      parent_id TEXT,
      root_id TEXT,
      thread_id TEXT,
      mentions_json TEXT NOT NULL DEFAULT '[]',
      image_key TEXT,
      file_key TEXT,
      created_at INTEGER NOT NULL,
      PRIMARY KEY(app_id, chat_id, message_id)
    ) STRICT;
CREATE TABLE feishu_task_actions (
      id TEXT PRIMARY KEY,
      task_id TEXT NOT NULL,
      app_id TEXT NOT NULL,
      chat_id TEXT NOT NULL,
      action TEXT NOT NULL,
      message_id TEXT,
      detail_json TEXT NOT NULL DEFAULT '{}',
      created_at INTEGER NOT NULL
    ) STRICT;
CREATE TABLE feishu_stickers (
      id TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      tags_json TEXT NOT NULL DEFAULT '[]',
      usage_hint TEXT NOT NULL DEFAULT '',
      source_kind TEXT NOT NULL DEFAULT 'local_image' CHECK(source_kind IN ('feishu_sticker','local_image')),
      local_path TEXT,
      mime TEXT NOT NULL DEFAULT 'image/png',
      content_hash TEXT,
      use_count INTEGER NOT NULL DEFAULT 0,
      last_used_at INTEGER,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    ) STRICT;
CREATE TABLE feishu_sticker_keys (
      sticker_id TEXT NOT NULL REFERENCES feishu_stickers(id) ON DELETE CASCADE,
      app_id TEXT NOT NULL,
      sticker_file_key TEXT,
      image_key TEXT,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY(sticker_id, app_id)
    ) STRICT;
CREATE TABLE feishu_jev_decisions (
      id TEXT PRIMARY KEY,
      app_id TEXT NOT NULL,
      chat_id TEXT NOT NULL,
      message_id TEXT NOT NULL,
      sender_name TEXT NOT NULL DEFAULT '',
      preview TEXT NOT NULL DEFAULT '',
      outcome TEXT NOT NULL,
      reason TEXT NOT NULL,
      named REAL,
      followup REAL,
      banter REAL,
      error TEXT,
      created_at INTEGER NOT NULL
    , interaction_json TEXT) STRICT;
