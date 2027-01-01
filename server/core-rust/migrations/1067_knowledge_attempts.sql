-- The existing memory_work, memory_model_results and D22 requests are the
-- durable producer queues. Attempts carry no source material or credentials.
ALTER TABLE app.workspace_memory_settings
  ADD COLUMN allow_platform_muse boolean NOT NULL DEFAULT false;

-- A page containing a single oversized message advances by UTF-8 byte
-- offset, then by sequence once the final fragment is committed.
ALTER TABLE app.memory_episode_requests
  ADD COLUMN fragment_seq bigint NOT NULL DEFAULT 0 CHECK (fragment_seq>=0),
  ADD COLUMN fragment_offset bigint NOT NULL DEFAULT 0 CHECK (fragment_offset>=0),
  ADD COLUMN fragment_hash text NOT NULL DEFAULT '';
ALTER TABLE app.conversation_episodes ADD COLUMN fragment_start bigint NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX archive_last_part ON app.conversation_episodes(wid,conversation_id,last_entry,fragment_start);
DROP INDEX app.archive_last;

ALTER TABLE app.memory_work ADD COLUMN input_estimate bigint;
ALTER TABLE app.memory_model_results ADD COLUMN input_estimate bigint;

CREATE TABLE app.knowledge_attempts (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  lane text NOT NULL CHECK (lane IN ('memory','library')),
  source_id text NOT NULL,
  source_version bigint NOT NULL,
  bot_id text NOT NULL,
  settings_version bigint NOT NULL,
  privacy_epoch bigint NOT NULL,
  fingerprint text NOT NULL,
  executor text NOT NULL CHECK (executor IN ('custom','platform','muse')),
  profile_version bigint,
  worker_key text,
  status text NOT NULL CHECK (status IN ('running','received','completed','failed','unknown','cancelled','correcting')),
  estimated bigint NOT NULL CHECK (estimated>=0),
  created_at bigint NOT NULL,
  started_at bigint NOT NULL,
  due_at bigint NOT NULL,
  received_at bigint,
  finished_at bigint,
  commit_failures integer NOT NULL DEFAULT 0,
  envelope text,
  reply_digest text,
  PRIMARY KEY(wid,id),
  CHECK ((executor='muse') = (worker_key IS NOT NULL)),
  CHECK ((status='received') = (envelope IS NOT NULL)),
  CHECK ((received_at IS NULL) = (reply_digest IS NULL))
);
CREATE UNIQUE INDEX knowledge_one_live_source ON app.knowledge_attempts(wid,lane,source_id,source_version)
  WHERE status IN ('running','received');
CREATE INDEX knowledge_due ON app.knowledge_attempts(wid,status,due_at)
  WHERE status IN ('running','received','unknown');
CREATE INDEX knowledge_finished ON app.knowledge_attempts(wid,finished_at) WHERE status='completed';
CREATE INDEX knowledge_source_attempts ON app.knowledge_attempts(wid,lane,source_id,source_version);
CREATE INDEX knowledge_recent ON app.knowledge_attempts(wid,started_at);
SELECT control.register_bot_table('app.knowledge_attempts','清理','移除助手时清理整理尝试和暂存的加密结果。');
SELECT control.protect('app.knowledge_attempts'), control.guard('app.knowledge_attempts');
DO $$
DECLARE p record;
BEGIN
  FOR p IN
    SELECT DISTINCT r.rolname,a.purpose FROM (
      SELECT login,role_oid,purpose FROM control.principal
      UNION ALL SELECT login,role_oid,purpose FROM control.shared_principal
    ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    WHERE a.purpose IN ('runtime','shadow','import')
      AND has_table_privilege(r.oid,'app.memory_model_results','SELECT')
  LOOP
    EXECUTE format('GRANT SELECT ON app.knowledge_attempts TO %I',p.rolname);
    IF p.purpose IN ('runtime','import') THEN
      EXECUTE format('GRANT INSERT, UPDATE, DELETE ON app.knowledge_attempts TO %I',p.rolname);
    END IF;
  END LOOP;
  IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
    GRANT SELECT, MAINTAIN ON app.knowledge_attempts TO nex_controller;
  END IF;
  IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
    GRANT SELECT ON app.knowledge_attempts TO nex_return_reader;
  END IF;
END $$;
SELECT control.attach_bot_scope();
