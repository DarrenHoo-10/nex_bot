-- D15. Cross-domain FKs after integration: (wid,workspace_id,owner_user_id)
-- to memberships, (wid,bot_id) on settings/usage to bots, (wid,task_id)
-- on task_model_selections to tasks. Revoked credentials deliberately disappear.
CREATE TABLE app.model_connections (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  display_name text NOT NULL,
  provider_id text NOT NULL,
  endpoint text NOT NULL,
  credential_ref text,
  default_model text NOT NULL,
  status text NOT NULL,
  created_at bigint NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  enabled boolean NOT NULL DEFAULT true,
  is_default boolean NOT NULL DEFAULT false,
  sort_order bigint NOT NULL DEFAULT 0,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY (wid,id),
  UNIQUE(wid,legacy_seq), UNIQUE(wid,id,workspace_id,owner_user_id),
  CHECK (version > 0 AND status IN ('active','disabled','revoked')),
  CHECK (status <> 'active' OR credential_ref IS NOT NULL)
);
SELECT control.protect('app.model_connections'), control.guard('app.model_connections');
SELECT control.attach_legacy_seq('app.model_connections','legacy_seq');

CREATE TABLE app.model_options (
  wid uuid NOT NULL REFERENCES control.workspace,
  connection_id text NOT NULL,
  model text NOT NULL,
  image_input boolean,
  reasoning_levels_json text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  PRIMARY KEY (wid,connection_id,model),
  FOREIGN KEY(wid,connection_id) REFERENCES app.model_connections(wid,id) DEFERRABLE INITIALLY DEFERRED, CHECK(version>0)
);
SELECT control.protect('app.model_options'), control.guard('app.model_options');

CREATE TABLE app.model_display_names (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  model text NOT NULL,
  display_name text NOT NULL,
  PRIMARY KEY (wid,provider,endpoint,model)
);
SELECT control.protect('app.model_display_names'), control.guard('app.model_display_names');

-- Imported names remain the fallback until the first live listing. Publish
-- each provider's directory atomically without 10k guarded row writes.
CREATE TABLE app.model_directory_names (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  names jsonb NOT NULL CHECK(jsonb_typeof(names)='object'),
  PRIMARY KEY(wid,provider,endpoint)
);
SELECT control.protect('app.model_directory_names'),control.guard('app.model_directory_names');

CREATE TABLE app.model_limit_overrides (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  model text NOT NULL,
  context_window bigint,
  max_output_tokens bigint,
  context_budget bigint,
  PRIMARY KEY (wid,provider,endpoint,model)
);
SELECT control.protect('app.model_limit_overrides'), control.guard('app.model_limit_overrides');

CREATE TABLE app.model_visibility (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  models_json text,
  version bigint NOT NULL,
  PRIMARY KEY (wid,provider,endpoint)
);
SELECT control.protect('app.model_visibility'), control.guard('app.model_visibility');

CREATE TABLE app.image_models (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  name text NOT NULL,
  endpoint text NOT NULL,
  model text NOT NULL,
  ciphertext text NOT NULL,
  version bigint NOT NULL,
  PRIMARY KEY (wid,id)
);
SELECT control.protect('app.image_models'), control.guard('app.image_models');
CREATE TRIGGER image_models_state AFTER INSERT OR UPDATE OR DELETE ON app.image_models FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.image_model_selections (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  models_json text NOT NULL,
  version bigint NOT NULL,
  PRIMARY KEY (wid,provider,endpoint)
);
SELECT control.protect('app.image_model_selections'), control.guard('app.image_model_selections');
CREATE TRIGGER image_model_selections_state AFTER INSERT OR UPDATE OR DELETE ON app.image_model_selections FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.model_calibration (
  wid uuid NOT NULL REFERENCES control.workspace,
  provider text NOT NULL,
  endpoint text NOT NULL,
  model text NOT NULL,
  ratio double precision NOT NULL,
  samples bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY (wid,provider,endpoint,model)
);
SELECT control.protect('app.model_calibration'), control.guard('app.model_calibration');

CREATE TABLE app.agent_model_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  provider text NOT NULL,
  endpoint text NOT NULL,
  model text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  reasoning text,
  PRIMARY KEY (wid,bot_id,provider,endpoint)
);
SELECT control.protect('app.agent_model_settings'), control.guard('app.agent_model_settings');

CREATE TABLE app.task_model_selections (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  selection_json text NOT NULL,
  PRIMARY KEY (wid,task_id)
);
SELECT control.protect('app.task_model_selections'), control.guard('app.task_model_selections');

CREATE TABLE app.assistant_usage (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  task_id text,
  purpose text NOT NULL,
  model text NOT NULL,
  status text NOT NULL,
  reserved_tokens bigint NOT NULL,
  input_tokens bigint,
  cache_read bigint,
  cache_write bigint,
  output_tokens bigint,
  created_at bigint NOT NULL,
  finished_at bigint,
  conversation_id text,
  owner_boot uuid,
  PRIMARY KEY (wid,id)
);
SELECT control.protect('app.assistant_usage'), control.guard('app.assistant_usage');

CREATE INDEX assistant_usage_running ON app.assistant_usage(wid,id) WHERE status='running';
CREATE INDEX assistant_usage_bank ON app.assistant_usage(wid,bot_id,created_at);
CREATE INDEX assistant_usage_maintain ON app.assistant_usage(wid,conversation_id,purpose,created_at);
CREATE INDEX model_connection_address ON app.model_connections(wid,provider_id,endpoint) WHERE status <> 'revoked';

-- Last successfully validated models.dev document, separate from provider credentials.
CREATE TABLE app.model_catalog (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  updated_at bigint NOT NULL, etag text, providers text NOT NULL
);
SELECT control.protect('app.model_catalog'), control.guard('app.model_catalog');

-- D08 receipts not billed to assistant_usage still require deduplication.
CREATE TABLE app.model_sample_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  request_id text NOT NULL, PRIMARY KEY (wid,request_id)
);
SELECT control.protect('app.model_sample_receipts'), control.guard('app.model_sample_receipts');

-- Owner acknowledgement is not evidence about execution. Keep the immutable
-- outbox outcome for deduplication and record closure separately.
CREATE TABLE app.model_unknown_closures(
  wid uuid NOT NULL REFERENCES control.workspace,
  kind text NOT NULL CHECK(kind IN ('usage','image','list','refresh')),
  operation_id text NOT NULL,
  actor text NOT NULL CHECK(actor<>''),
  closed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY(wid,kind,operation_id)
);
SELECT control.protect('app.model_unknown_closures'),control.guard('app.model_unknown_closures');
CREATE TRIGGER model_closure_immutable BEFORE UPDATE OR DELETE ON app.model_unknown_closures
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER model_closure_state AFTER INSERT ON app.model_unknown_closures
  FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX model_usage_unknown ON app.assistant_usage(wid,id) WHERE status='unknown';
CREATE INDEX model_effects_unknown ON app.outbox(wid,attempt_id) WHERE state='unknown' AND kind LIKE 'models.%';
