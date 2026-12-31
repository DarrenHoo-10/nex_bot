-- Existing users keep their provider choices. Platform use is opt-in.
ALTER TABLE app.workspace_memory_settings
    ADD COLUMN memory_model_source text NOT NULL DEFAULT 'custom'
    CHECK (memory_model_source IN ('custom','platform'));

-- One row per provider attempt. ID and wid already form the settlement key.
ALTER TABLE app.assistant_usage
    ADD COLUMN platform_profile text,
    ADD COLUMN platform_version bigint,
    ADD CONSTRAINT memory_platform_attribution CHECK (
      (platform_profile IS NULL AND platform_version IS NULL)
      OR (provider_source IS NOT DISTINCT FROM 'platform' AND call_source IS NOT DISTINCT FROM 'memory'
          AND platform_profile IS NOT NULL AND platform_profile <> ''
          AND platform_version IS NOT NULL AND platform_version > 0)
    );
CREATE INDEX assistant_usage_platform_memory_window ON app.assistant_usage(wid,created_at)
  WHERE provider_source='platform' AND call_source='memory';
