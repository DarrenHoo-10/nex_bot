CREATE TABLE app.inbox (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL, owner_id text NOT NULL,
  next_seq bigint NOT NULL CHECK (next_seq > 0),
  PRIMARY KEY (wid,bot_id), UNIQUE (wid,bot_id,owner_id)
);
CREATE TABLE app.message (
  wid uuid NOT NULL, id text NOT NULL, bot_id text NOT NULL,
  owner_id text NOT NULL, seq bigint NOT NULL CHECK (seq > 0),
  source_key text NOT NULL, content text NOT NULL,
  created_ms bigint NOT NULL, deleted_ms bigint,
  PRIMARY KEY (wid,id), UNIQUE (wid,source_key), UNIQUE (wid,bot_id,seq),
  FOREIGN KEY (wid,bot_id,owner_id) REFERENCES app.inbox(wid,bot_id,owner_id)
);
CREATE TABLE app.input_receipt (
  wid uuid NOT NULL, bot_id text NOT NULL, client_id text NOT NULL,
  request_hash text NOT NULL, task_id text NOT NULL, conversation_id text NOT NULL,
  PRIMARY KEY (wid,bot_id,client_id),
  FOREIGN KEY (wid,bot_id) REFERENCES app.inbox(wid,bot_id)
);
CREATE TABLE app.sync_head (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  cursor_value bigint NOT NULL, privacy_epoch bigint NOT NULL,
  revision bigint NOT NULL, boot_id uuid NOT NULL
);
CREATE TABLE app.sync_event (
  wid uuid NOT NULL REFERENCES app.sync_head, seq bigint NOT NULL,
  kind text NOT NULL, created_ms bigint NOT NULL,
  PRIMARY KEY (wid,seq)
);
CREATE TABLE app.outbox (
  wid uuid NOT NULL REFERENCES control.workspace,
  effect_key text NOT NULL, kind text NOT NULL, payload_ref text NOT NULL,
  state text NOT NULL CHECK (state IN
    ('ready','claimed','sending','sent','unknown','cancelled','failed')),
  due_at timestamptz NOT NULL, claim_until timestamptz,
  claim_epoch bigint, attempt_id uuid, receipt_ref text,
  PRIMARY KEY (wid,effect_key)
);
CREATE INDEX due_outbox ON app.outbox(wid,due_at,effect_key) WHERE state='ready';
