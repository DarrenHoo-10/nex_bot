-- D22. Hold only immutable source locators, versions, digests and scheduling
-- metadata. Material and generated answers never enter these tables.
CREATE TABLE app.organizer_state (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  serial bigint NOT NULL DEFAULT 0,
  waiting_since bigint,
  gather_at bigint,
  failures bigint NOT NULL DEFAULT 0,
  rest_until bigint NOT NULL DEFAULT 0
);
CREATE TABLE app.organizer_tasks (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL CHECK(id ~ '^[0-9a-f]{12}$'),
  bot_id text NOT NULL,
  created_at bigint NOT NULL,
  first_at bigint, last_at bigint NOT NULL,
  is_read boolean NOT NULL DEFAULT false,
  position bigint NOT NULL DEFAULT 0,
  errors text[] NOT NULL DEFAULT '{}',
  outcome text CHECK(outcome IN ('done','missed','quiet','overdue','dropped')),
  -- memory.organizer.task, subject external_bot / bot_id
  report jsonb,
  PRIMARY KEY(wid,id),
  UNIQUE(wid,id,bot_id),
  CHECK ((outcome IS NULL) = (report IS NULL)),
  CHECK (cardinality(errors) <= 5)
);
CREATE TRIGGER organizer_task_closed BEFORE UPDATE OR DELETE ON app.organizer_tasks
 FOR EACH ROW WHEN (OLD.outcome IS NOT NULL) EXECUTE FUNCTION app.immutable();
CREATE UNIQUE INDEX organizer_one_task ON app.organizer_tasks(wid) WHERE outcome IS NULL;
CREATE TABLE app.organizer_requests (
  wid uuid NOT NULL REFERENCES control.workspace,
  serial bigint NOT NULL,
  bot_id text NOT NULL,
  domain text NOT NULL CHECK(domain IN ('library','memory')),
  source_id text NOT NULL CHECK(length(source_id) BETWEEN 1 AND 128),
  version bigint NOT NULL CHECK(version>=0),
  material_hash text NOT NULL CHECK(length(material_hash)=64),
  instruction_hash text NOT NULL CHECK(length(instruction_hash)=64),
  parts integer NOT NULL CHECK(parts>=0),
  tokens bigint NOT NULL CHECK(tokens>=0),
  status text NOT NULL CHECK(status IN ('waiting','open','accepted','skipped','failed','dropped')),
  task_id text,
  item integer CHECK(item BETWEEN 1 AND 10),
  tries integer NOT NULL DEFAULT 0 CHECK(tries BETWEEN 0 AND 3),
  answer_hash text CHECK(length(answer_hash)=64),
  PRIMARY KEY(wid,domain,source_id,version),
  UNIQUE(wid,serial),
  UNIQUE(wid,task_id,item),
  FOREIGN KEY(wid,task_id,bot_id) REFERENCES app.organizer_tasks(wid,id,bot_id),
  CHECK (status NOT IN ('open','accepted','skipped') OR task_id IS NOT NULL),
  CHECK (status <> 'waiting' OR task_id IS NULL),
  CHECK ((task_id IS NULL) = (item IS NULL)),
  CHECK ((status='accepted') = (answer_hash IS NOT NULL))
);
CREATE TRIGGER organizer_request_closed BEFORE UPDATE OR DELETE ON app.organizer_requests
 FOR EACH ROW WHEN (OLD.status NOT IN ('waiting','open')) EXECUTE FUNCTION app.immutable();
CREATE INDEX organizer_waiting ON app.organizer_requests(wid,serial) WHERE status='waiting';
CREATE INDEX organizer_outstanding ON app.organizer_requests(wid,bot_id) WHERE status IN ('waiting','open');

-- Only a protocol acknowledgement is replayable. It contains no answer.
CREATE TABLE app.organizer_receipts (
  wid uuid NOT NULL,
  task_id text NOT NULL,
  request_hash text NOT NULL CHECK(length(request_hash)=64),
  input_hash text NOT NULL CHECK(length(input_hash)=64),
  ack jsonb NOT NULL,
  PRIMARY KEY(wid,task_id,request_hash),
  FOREIGN KEY(wid,task_id) REFERENCES app.organizer_tasks(wid,id)
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.organizer_state','app.organizer_tasks',
    'app.organizer_requests','app.organizer_receipts']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
  END LOOP;
END $$;
CREATE TRIGGER organizer_receipt_immutable BEFORE UPDATE OR DELETE ON app.organizer_receipts
 FOR EACH ROW EXECUTE FUNCTION app.immutable();

SELECT control.register_bot_table('app.organizer_tasks','清理','D22 取消未完成任务，终态只留无正文审计');
SELECT control.register_bot_table('app.organizer_requests','清理','D22 释放未完成请求，不留材料');
