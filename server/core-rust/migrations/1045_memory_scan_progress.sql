-- A bounded continuation for classes-v1 / topics-v1. It belongs to the
-- migration (including post-migration topic scans), never to a model job.
-- Older imports and the standalone D26 schema need no backfill.
ALTER TABLE IF EXISTS app.assistant_memory_migrations
    ADD COLUMN scan_progress jsonb;
