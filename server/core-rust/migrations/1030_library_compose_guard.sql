-- Guard composed chapter drafts against concurrent settings changes, source
-- deletions and privacy cuts without adding pessimistic locks. Legacy/import
-- rows keep settings_version and check_privacy_epoch NULL.
ALTER TABLE app.library_settings
  ADD CONSTRAINT library_settings_compose_version UNIQUE (wid, compose_enabled, version);

ALTER TABLE app.sync_head
  ADD CONSTRAINT sync_head_privacy_epoch UNIQUE (wid, privacy_epoch);

ALTER TABLE app.library_drafts
  ADD COLUMN settings_version bigint,
  ADD COLUMN settings_enabled boolean GENERATED ALWAYS AS (
    CASE WHEN settings_version IS NOT NULL THEN true END
  ) STORED,
  ADD COLUMN check_privacy_epoch bigint,
  ADD CONSTRAINT library_draft_settings FOREIGN KEY (wid, settings_enabled, settings_version)
    REFERENCES app.library_settings (wid, compose_enabled, version)
    DEFERRABLE INITIALLY DEFERRED,
  ADD CONSTRAINT library_draft_privacy FOREIGN KEY (wid, check_privacy_epoch)
    REFERENCES app.sync_head (wid, privacy_epoch);

-- Keep the immediate sync_head KEY SHARE check until commit, then clear the
-- transient epoch token so future unrelated privacy cuts never block on
-- unrelated drafts.
CREATE FUNCTION app.finish_library_draft_privacy() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  UPDATE app.library_drafts
  SET check_privacy_epoch = NULL
  WHERE wid = NEW.wid
    AND chapter_id = NEW.chapter_id
    AND check_privacy_epoch IS NOT NULL;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.finish_library_draft_privacy() FROM PUBLIC;
CREATE CONSTRAINT TRIGGER finish_library_draft_privacy
  AFTER INSERT OR UPDATE OF check_privacy_epoch ON app.library_drafts
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW WHEN (NEW.check_privacy_epoch IS NOT NULL)
  EXECUTE FUNCTION app.finish_library_draft_privacy();

-- A privacy cut runs after any concurrent composer holding KEY SHARE on
-- sync_head commits. Prune only drafts whose source inputs are now inactive,
-- missing, deleted, or pending forget. Use dynamic SQL for optional D27 tables
-- so D26-only fixtures without 0830..0845 remain valid.
CREATE FUNCTION app.library_prune_invalid_drafts() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid := NEW.wid;
BEGIN
  IF app.importing(w) THEN
    RETURN NULL;
  END IF;
  IF NOT EXISTS (SELECT FROM app.library_drafts WHERE wid = w) THEN
    RETURN NULL;
  END IF;
  IF pg_catalog.to_regclass('app.memory_documents') IS NOT NULL
     AND pg_catalog.to_regclass('app.memory_content') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'document:%'
        AND (
          EXISTS (
            SELECT FROM app.memory_documents doc
            LEFT JOIN app.memory_content c ON (c.wid, c.document_id) = (doc.wid, doc.id)
            WHERE doc.wid = $1 AND doc.id = pg_catalog.substr(i.source, 10)
              AND (doc.status <> 'active' OR c.document_id IS NULL
                   OR pg_catalog.octet_length(c.content) = 0)
          )
          OR (d.settings_version IS NOT NULL AND NOT EXISTS (
            SELECT FROM app.memory_documents doc
            WHERE doc.wid = $1 AND doc.id = pg_catalog.substr(i.source, 10)
          ))
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.assistant_memories') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'memory:%'
        AND (
          EXISTS (
            SELECT FROM app.assistant_memories m
            WHERE m.wid = $1 AND m.id = pg_catalog.substr(i.source, 8)
              AND (m.status <> 'active' OR pg_catalog.octet_length(m.content) = 0)
          )
          OR (d.settings_version IS NOT NULL AND NOT EXISTS (
            SELECT FROM app.assistant_memories m
            WHERE m.wid = $1 AND m.id = pg_catalog.substr(i.source, 8)
          ))
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.workspace_memories') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'note:%'
        AND (
          EXISTS (
            SELECT FROM app.workspace_memories n
            WHERE n.wid = $1 AND n.id = pg_catalog.substr(i.source, 6)
              AND n.status <> 'active'
          )
          OR (d.settings_version IS NOT NULL AND NOT EXISTS (
            SELECT FROM app.workspace_memories n
            WHERE n.wid = $1 AND n.id = pg_catalog.substr(i.source, 6)
          ))
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.bots') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'bot:%'
        AND EXISTS (
          SELECT FROM app.bots b
          WHERE b.wid = $1 AND b.id = pg_catalog.substr(i.source, 5)
            AND b.status <> 'active'
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.message') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'message:%'
        AND EXISTS (
          SELECT FROM app.message m
          WHERE m.wid = $1 AND m.id = pg_catalog.substr(i.source, 9)
            AND m.deleted_ms IS NOT NULL
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.conversations') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i
      WHERE d.wid = $1 AND i.wid = $1 AND d.chapter_id = i.chapter_id
        AND i.source LIKE 'conversation:%'
        AND EXISTS (
          SELECT FROM app.conversations c
          WHERE c.wid = $1 AND c.id = pg_catalog.substr(i.source, 14)
            AND c.status = 'deleted'
        )
    $sql$ USING w;
  END IF;
  IF pg_catalog.to_regclass('app.memory_pending_targets') IS NOT NULL THEN
    EXECUTE $sql$
      DELETE FROM app.library_drafts d
      USING app.library_inputs i, app.memory_pending_targets p
      WHERE d.wid = $1 AND i.wid = $1 AND p.wid = $1 AND d.chapter_id = i.chapter_id
        AND (
          (i.source LIKE 'document:%' AND p.kind IN ('documents', 'mirrors')
            AND p.target_id = pg_catalog.substr(i.source, 10))
          OR (i.source LIKE 'memory:%' AND p.kind = 'memories'
            AND p.target_id = pg_catalog.substr(i.source, 8))
          OR (i.source LIKE 'note:%' AND p.kind = 'workspaceMemories'
            AND p.target_id = pg_catalog.substr(i.source, 6))
          OR (i.source LIKE 'bot:%' AND p.kind = 'bots'
            AND p.target_id = pg_catalog.substr(i.source, 5))
          OR (i.source LIKE 'message:%' AND p.kind = 'messages'
            AND p.target_id = pg_catalog.substr(i.source, 9))
          OR (i.source LIKE 'episode:%' AND p.kind = 'episodes'
            AND p.target_id = pg_catalog.substr(i.source, 9))
          OR (i.source LIKE 'conversation:%' AND p.kind = 'conversations'
            AND p.target_id = pg_catalog.substr(i.source, 14))
        )
    $sql$ USING w;
  END IF;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.library_prune_invalid_drafts() FROM PUBLIC;
CREATE TRIGGER library_prune_invalid_drafts
  AFTER UPDATE OF privacy_epoch ON app.sync_head
  FOR EACH ROW WHEN (OLD.privacy_epoch IS DISTINCT FROM NEW.privacy_epoch)
  EXECUTE FUNCTION app.library_prune_invalid_drafts();
