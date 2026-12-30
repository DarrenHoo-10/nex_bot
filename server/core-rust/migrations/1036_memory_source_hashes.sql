-- convert_to is STABLE in general because it may look up a conversion.
-- A database's server encoding is fixed for its lifetime. UTF8 -> UTF8
-- takes the no-conversion path, independent of the client encoding,
-- search path and conversion catalog. Reject other databases up front
-- and keep the same invariant on schema restore (both columns NOT NULL).
DO $$
BEGIN
  IF pg_catalog.getdatabaseencoding() <> 'UTF8' THEN
    RAISE EXCEPTION 'memory source hashes require a UTF8 database';
  END IF;
END $$;

CREATE FUNCTION app.memory_source_hash(body text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
RETURN CASE WHEN pg_catalog.getdatabaseencoding() = 'UTF8' THEN
  pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(body,'UTF8')),'hex')
END;
REVOKE ALL ON FUNCTION app.memory_source_hash(text) FROM PUBLIC;

-- The rewrite computes existing rows without firing business triggers,
-- changing table OIDs (legacy sequence bindings) or relying on stable ctids.
-- Generated values follow BEFORE triggers, including legacy_seq on imports.
ALTER TABLE app.message ADD COLUMN content_hash text
  GENERATED ALWAYS AS (app.memory_source_hash(content)) STORED NOT NULL;

-- All five inputs are NOT NULL text. Preserve empty fields, line endings
-- and JSON spelling exactly as concat_ws(E'\n', ...) in SOURCES.body.
ALTER TABLE app.conversation_episodes ADD COLUMN content_hash text
  GENERATED ALWAYS AS (app.memory_source_hash(
    title || E'\n' || summary || E'\n' || open_items || E'\n' || refs_json || E'\n' || detail_json
  )) STORED NOT NULL;

-- PG executes generation expressions as the writer. Only workspace
-- writers need EXECUTE. A signup reuses an already provisioned shared role.
CREATE FUNCTION control.grant_memory_source_hash() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose IN ('runtime','import') AND EXISTS (
    SELECT FROM control.workspace w JOIN pg_roles r ON r.oid=NEW.role_oid AND r.rolname=NEW.login
    WHERE w.wid=NEW.wid AND w.legacy_key<>'edge'
  ) THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.memory_source_hash(text) TO %I',NEW.login);
  END IF;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.grant_memory_source_hash() FROM PUBLIC;
CREATE TRIGGER grant_memory_source_hash AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_memory_source_hash();
CREATE TRIGGER grant_memory_source_hash AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid))
  EXECUTE FUNCTION control.grant_memory_source_hash();

DO $$
DECLARE writer name;
BEGIN
  FOR writer IN
    SELECT DISTINCT r.rolname FROM (
      SELECT login,role_oid,wid FROM control.principal WHERE purpose IN ('runtime','import')
      UNION ALL
      SELECT login,role_oid,wid FROM control.shared_principal WHERE purpose='runtime'
    ) p JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
        JOIN control.workspace w ON w.wid=p.wid AND w.legacy_key<>'edge'
    -- A forward-only importer has no business tables and cannot generate
    -- either value. Keep its existing function allowlist intact.
    WHERE has_table_privilege(r.oid,'app.message','INSERT')
       OR has_table_privilege(r.oid,'app.conversation_episodes','INSERT')
  LOOP
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.memory_source_hash(text) TO %I',writer);
  END LOOP;
END $$;
