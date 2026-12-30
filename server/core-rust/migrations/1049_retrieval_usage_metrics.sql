-- Retrieval (embed / rerank) telemetry on app.assistant_usage: latency,
-- provider origin ('default' | 'custom'), caller source, and recall
-- degradation flag. Metadata-only instant DDL; older rows stay valid with
-- NULLs / degraded=false.
ALTER TABLE IF EXISTS app.assistant_usage
    ADD COLUMN IF NOT EXISTS duration_ms bigint,
    ADD COLUMN IF NOT EXISTS provider_source text,
    ADD COLUMN IF NOT EXISTS call_source text,
    ADD COLUMN IF NOT EXISTS degraded boolean NOT NULL DEFAULT false;
