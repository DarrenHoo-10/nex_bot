-- Keep the renewal deadline off the row locked by every writer. No deployed
-- authority rows exist yet. Only claim/renew may change the lease.
ALTER TABLE control.authority DROP COLUMN lease_until;
ALTER TABLE control.authority ADD CHECK(owner_boot IS NULL OR (phase='RUST_ACTIVE' AND epoch>0));
CREATE TABLE control.lease (
  wid uuid PRIMARY KEY REFERENCES control.authority, boot uuid NOT NULL,
  epoch bigint NOT NULL, lease_until timestamptz NOT NULL CHECK(isfinite(lease_until))
);
CREATE INDEX lease_expiry ON control.lease(lease_until);
-- Reference columns shared with D02/D06/D07/D08. Domains extend these tables
-- with their own fields instead of introducing a second identity namespace.
CREATE TABLE app.users (
  wid uuid REFERENCES control.workspace, id text CHECK(id<>''),
  status text NOT NULL CHECK(status IN ('active','disabled','deleted')),
  PRIMARY KEY(wid,id)
);
CREATE TABLE app.bots (
  wid uuid, id text CHECK(id<>''), owner_user_id text NOT NULL,
  status text NOT NULL CHECK(status IN ('active','archived','deleted')),
  PRIMARY KEY(wid,id), UNIQUE(wid,id,owner_user_id),
  FOREIGN KEY(wid,owner_user_id) REFERENCES app.users(wid,id)
);
CREATE TABLE app.conversations (
  wid uuid, id text CHECK(id<>''), bot_id text NOT NULL, owner_user_id text NOT NULL,
  next_input_seq bigint NOT NULL DEFAULT 1 CHECK(next_input_seq>0),
  status text NOT NULL CHECK(status IN ('open','archived','deleted')),
  PRIMARY KEY(wid,id), UNIQUE(wid,id,bot_id), UNIQUE(wid,id,bot_id,owner_user_id),
  FOREIGN KEY(wid,bot_id,owner_user_id) REFERENCES app.bots(wid,id,owner_user_id)
);
CREATE TABLE app.tasks (
  wid uuid, id text CHECK(id<>''), bot_id text NOT NULL, owner_user_id text NOT NULL,
  conversation_id text NOT NULL, status text NOT NULL CHECK(status IN
    ('queued','running','awaiting_approval','paused','needs_reconciliation','cancelling','succeeded','failed','cancelled')),
  result_summary text, run_generation bigint NOT NULL DEFAULT 0 CHECK(run_generation>=0),
  created_at bigint NOT NULL, deadline_at bigint NOT NULL, ended_at bigint,
  version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  PRIMARY KEY(wid,id), UNIQUE(wid,id,bot_id), UNIQUE(wid,id,conversation_id),
  FOREIGN KEY(wid,conversation_id,bot_id,owner_user_id)
    REFERENCES app.conversations(wid,id,bot_id,owner_user_id),
  CHECK(deadline_at>created_at),
  CHECK((status IN ('succeeded','failed','cancelled'))=(ended_at IS NOT NULL))
);
CREATE UNIQUE INDEX tasks_one_open ON app.tasks(wid,conversation_id) WHERE ended_at IS NULL;
CREATE INDEX tasks_scheduling ON app.tasks(wid,status,deadline_at);
CREATE TABLE app.inbox (
  wid uuid, bot_id text, owner_id text NOT NULL, active_task_id text,
  read_seq bigint NOT NULL DEFAULT 0 CHECK(read_seq>=0),
  next_seq bigint NOT NULL DEFAULT 1 CHECK(next_seq>read_seq),
  PRIMARY KEY(wid,bot_id), UNIQUE(wid,bot_id,owner_id),
  FOREIGN KEY(wid,bot_id,owner_id) REFERENCES app.bots(wid,id,owner_user_id),
  FOREIGN KEY(wid,active_task_id,bot_id) REFERENCES app.tasks(wid,id,bot_id)
);
CREATE TABLE app.message (
  wid uuid, id text CHECK(id<>''), bot_id text NOT NULL, owner_id text NOT NULL,
  seq bigint NOT NULL CHECK (seq>0), sender_bot_id text, task_id text, conversation_id text,
  role text NOT NULL CHECK(role IN ('user','assistant','peer','system')),
  kind text NOT NULL CHECK(kind IN ('message','request','result','activity','error')),
  source_key text NOT NULL CHECK(source_key<>''), content text NOT NULL,
  created_ms bigint NOT NULL, deleted_ms bigint,
  PRIMARY KEY(wid,id), UNIQUE(wid,source_key), UNIQUE(wid,bot_id,seq), UNIQUE(wid,id,bot_id),
  FOREIGN KEY(wid,bot_id,owner_id) REFERENCES app.inbox(wid,bot_id,owner_id),
  FOREIGN KEY(wid,sender_bot_id) REFERENCES app.bots(wid,id),
  FOREIGN KEY(wid,task_id) REFERENCES app.tasks(wid,id),
  FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id)
);
CREATE INDEX message_conversation ON app.message(wid,conversation_id,seq);

-- Bot and topic share a key. A queued topic already has a message but may
-- have no task. A conversation key has a separate namespace.
CREATE TABLE app.input_receipt (
  wid uuid, scope text CHECK(scope IN ('bot','conversation')), scope_id text CHECK(scope_id<>''),
  client_id text CHECK(client_id<>''), request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
  task_id text, conversation_id text NOT NULL, message_id text,
  bot_id text GENERATED ALWAYS AS (CASE WHEN scope='bot' THEN scope_id END) STORED,
  PRIMARY KEY(wid,scope,scope_id,client_id),
  CHECK(scope<>'conversation' OR (scope_id=conversation_id AND task_id IS NOT NULL)),
  CHECK(task_id IS NOT NULL OR message_id IS NOT NULL),
  FOREIGN KEY(wid,bot_id) REFERENCES app.inbox(wid,bot_id),
  FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id),
  FOREIGN KEY(wid,conversation_id,bot_id) REFERENCES app.conversations(wid,id,bot_id),
  FOREIGN KEY(wid,task_id,conversation_id) REFERENCES app.tasks(wid,id,conversation_id),
  FOREIGN KEY(wid,message_id) REFERENCES app.message(wid,id),
  FOREIGN KEY(wid,message_id,bot_id) REFERENCES app.message(wid,id,bot_id)
);
CREATE TABLE app.inbound_receipt (
  wid uuid REFERENCES control.workspace, source text CHECK(source<>''), event_key text CHECK(event_key<>''),
  request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32), receipt_id text NOT NULL CHECK(receipt_id<>''),
  PRIMARY KEY(wid,source,event_key), UNIQUE(wid,receipt_id)
);
CREATE TABLE app.sync_head (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  cursor_value bigint NOT NULL DEFAULT 0 CHECK(cursor_value BETWEEN 0 AND 9007199254740991),
  privacy_epoch bigint NOT NULL DEFAULT 0 CHECK(privacy_epoch>=0),
  revision bigint NOT NULL DEFAULT 0 CHECK(revision>=0), boot_id uuid NOT NULL
);
CREATE TABLE app.sync_event (
  wid uuid REFERENCES app.sync_head, seq bigint CHECK(seq BETWEEN 1 AND 9007199254740991),
  kind text NOT NULL CHECK(kind<>''), created_ms bigint NOT NULL,
  PRIMARY KEY(wid,seq)
);
CREATE TABLE app.removal (
  wid uuid, seq bigint, kind text CHECK(kind IN ('agent','group')), removed_id text CHECK(removed_id<>''),
  privacy_epoch bigint NOT NULL CHECK(privacy_epoch>0),
  PRIMARY KEY(wid,seq,kind,removed_id),
  FOREIGN KEY(wid,seq) REFERENCES app.sync_event(wid,seq) ON DELETE CASCADE
);
CREATE TABLE app.outbox (
  wid uuid REFERENCES control.workspace, effect_key text CHECK(effect_key<>''), kind text NOT NULL CHECK(kind<>''),
  payload_ref text NOT NULL CHECK(payload_ref<>''), state text NOT NULL CHECK(state IN
    ('ready','claimed','sending','sent','unknown','cancelled','failed')),
  due_at timestamptz NOT NULL, claim_until timestamptz, claim_epoch bigint CHECK(claim_epoch>0),
  attempt_id uuid, receipt_ref text, attempts integer NOT NULL DEFAULT 0 CHECK(attempts>=0),
  PRIMARY KEY(wid,effect_key),
  CHECK((state IN ('claimed','sending'))=(claim_until IS NOT NULL)),
  CHECK((claim_epoch IS NULL)=(attempt_id IS NULL)),
  CHECK(state NOT IN ('claimed','sending','sent','unknown') OR attempt_id IS NOT NULL),
  CHECK(state<>'ready' OR attempt_id IS NULL),
  CHECK(state<>'sent' OR nullif(receipt_ref,'') IS NOT NULL)
);
CREATE INDEX due_outbox ON app.outbox(wid,due_at,effect_key) WHERE state='ready';
CREATE INDEX expired_outbox ON app.outbox(wid,claim_until) WHERE state IN ('claimed','sending');

-- D10 reference read model. The owning domains add the remaining columns
-- and write-side rules in subsequent migrations.
CREATE TABLE app.todos (
  wid uuid, id text, workspace_id text NOT NULL CHECK(workspace_id='personal'),
  owner_user_id text NOT NULL, title text NOT NULL, description text NOT NULL DEFAULT '',
  bot_id text, due_date text NOT NULL DEFAULT '', undated boolean NOT NULL DEFAULT false,
  priority text NOT NULL CHECK(priority IN ('高','普通','低')),
  status text NOT NULL CHECK(status IN ('todo','running','review','done')),
  steps_json text NOT NULL DEFAULT '[]' CHECK(json_typeof(steps_json::json)='array'), task_id text,
  version bigint NOT NULL DEFAULT 1 CHECK(version BETWEEN 1 AND 9007199254740991),
  created_at bigint NOT NULL CHECK(abs(created_at)<=9007199254740991),
  updated_at bigint NOT NULL CHECK(abs(updated_at)<=9007199254740991), deleted_at bigint,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,owner_user_id) REFERENCES app.users(wid,id),
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id),
  FOREIGN KEY(wid,task_id) REFERENCES app.tasks(wid,id)
);
CREATE INDEX todos_live ON app.todos(wid,owner_user_id,created_at DESC) WHERE deleted_at IS NULL;
CREATE TABLE app.todo_events (
  wid uuid, id bigint, todo_id text NOT NULL, label text NOT NULL, created_at bigint NOT NULL,
  PRIMARY KEY(wid,id), FOREIGN KEY(wid,todo_id) REFERENCES app.todos(wid,id)
);
CREATE INDEX todo_log ON app.todo_events(wid,todo_id,id DESC);
CREATE TABLE app.chat_attachments (
  wid uuid REFERENCES control.workspace, id text, name text NOT NULL, mime text NOT NULL,
  size bigint NOT NULL CHECK(size BETWEEN 0 AND 9007199254740991), PRIMARY KEY(wid,id)
);
CREATE TABLE app.todo_attachments (
  wid uuid, todo_id text, attachment_id text, sort_order bigint NOT NULL DEFAULT 0, created_at bigint NOT NULL,
  PRIMARY KEY(wid,todo_id,attachment_id),
  FOREIGN KEY(wid,todo_id) REFERENCES app.todos(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.memory_forgotten_tasks (
  wid uuid REFERENCES control.workspace, task_id text, PRIMARY KEY(wid,task_id)
);
CREATE TABLE app.user_preferences (
  wid uuid REFERENCES control.workspace, key text, value_json text NOT NULL,
  version bigint NOT NULL DEFAULT 1 CHECK(version BETWEEN 1 AND 9007199254740991),
  updated_at bigint NOT NULL CHECK(updated_at BETWEEN -9007199254740991 AND 9007199254740991),
  PRIMARY KEY(wid,key)
);
