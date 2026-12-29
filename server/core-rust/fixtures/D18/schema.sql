CREATE TABLE personal_feishu_apps (
 connector_id TEXT PRIMARY KEY,
 app_id TEXT NOT NULL UNIQUE, brand TEXT NOT NULL CHECK(brand IN ('feishu','lark')),
 app_secret TEXT NOT NULL, owner_open_id TEXT, bind_code TEXT, bind_expires_at INTEGER,
 bot_id TEXT NOT NULL, bot_open_id TEXT,
 user_token TEXT, user_scopes_json TEXT NOT NULL DEFAULT '[]', user_token_expires_at INTEGER,
 connection TEXT NOT NULL DEFAULT 'idle' CHECK(connection IN ('idle','connected','busy','disabled','error')),
 error TEXT, created_at INTEGER NOT NULL
,bot_name TEXT,bot_avatar TEXT,profile_revision INTEGER NOT NULL DEFAULT 0,profile_status TEXT) STRICT;
CREATE TABLE IF NOT EXISTS feishu_account_bindings(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,open_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,version INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,open_id),UNIQUE(app_id,tenant_key,issuer,subject)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_account_codes(code_hash TEXT PRIMARY KEY,app_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,expires_at INTEGER NOT NULL,consumed_at INTEGER) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_group_claims(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,actor_open_id TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,chat_id)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_group_members(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,open_id TEXT NOT NULL,seen_at INTEGER NOT NULL,PRIMARY KEY(app_id,tenant_key,chat_id,open_id)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_router_inbox(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,message_id TEXT NOT NULL,chat_id TEXT NOT NULL,payload TEXT NOT NULL,state TEXT NOT NULL DEFAULT 'pending',target_issuer TEXT,target_subject TEXT,binding_version INTEGER,actor_open_id TEXT,PRIMARY KEY(app_id,tenant_key,chat_id,message_id)) STRICT;
