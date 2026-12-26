-- Channel ownership is scoped to one app and one live Core write epoch.
ALTER TABLE control.shared_feishu_apps ADD COLUMN ws_generation uuid, ADD COLUMN ws_epoch bigint;
ALTER TABLE control.feishu_router_inbox ADD COLUMN skip_reason text, ADD COLUMN parent_id text;
CREATE INDEX feishu_cut_skips ON control.feishu_router_inbox(wid,app_id,skip_reason) WHERE skip_reason IS NOT NULL;
ALTER TABLE control.feishu_handoffs
 ADD COLUMN unprocessed_count bigint NOT NULL DEFAULT 0,
 ADD COLUMN missing_version_count bigint NOT NULL DEFAULT 0;
ALTER TABLE control.feishu_sends ADD COLUMN replacements jsonb NOT NULL DEFAULT '[]'::jsonb;

CREATE INDEX feishu_handoff_recent ON control.feishu_handoffs(wid,app_id,authenticated_at DESC);
