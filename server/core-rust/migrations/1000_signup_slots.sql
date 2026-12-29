-- R447 signup slots: single-email reserved G+W pairs with one-shot atomic
-- subject binding, global subject uniqueness, old-account exclusion, and
-- post-deletion non-reuse. Existing nxc1 / site / legacy workspaces are
-- unaffected.

CREATE TABLE control.signup_slot (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  runtime_wid uuid NOT NULL UNIQUE REFERENCES control.workspace,
  slot text COLLATE "C" NOT NULL UNIQUE
    CHECK (slot ~ '^[0-9]{4}$' AND slot BETWEEN '0001' AND '0999'),
  email_sha256 text COLLATE "C" NOT NULL UNIQUE
    CHECK (email_sha256 ~ '^[0-9a-f]{64}$'),
  state text NOT NULL DEFAULT 'reserved'
    CHECK (state IN ('reserved', 'registered', 'bound')),
  issuer text COLLATE "C",
  subject text COLLATE "C",
  external_identity_id text,
  register_effect_id text,
  registered_at bigint,
  bound_at bigint,
  CHECK (runtime_wid <> wid),
  CHECK (registered_at IS NULL OR registered_at > 0),
  CHECK (state <> 'registered' OR registered_at IS NOT NULL),
  CHECK (
    (state = 'bound'
      AND issuer IS NOT NULL AND issuer <> ''
      AND subject IS NOT NULL AND subject <> ''
      AND external_identity_id IS NOT NULL AND external_identity_id <> ''
      AND registered_at IS NOT NULL AND registered_at > 0
      AND bound_at IS NOT NULL AND bound_at > 0)
    OR
    (state <> 'bound'
      AND issuer IS NULL
      AND subject IS NULL
      AND external_identity_id IS NULL
      AND bound_at IS NULL)
  ),
  UNIQUE (issuer, subject),
  UNIQUE (subject),
  FOREIGN KEY (wid, external_identity_id) REFERENCES control.external_identities(wid, id)
);

REVOKE ALL ON TABLE control.signup_slot FROM PUBLIC;
SELECT control.protect('control.signup_slot', ARRAY['edge']);
SELECT control.guard('control.signup_slot');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.signup_slot
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE TRIGGER no_truncate_signup_slot BEFORE TRUNCATE ON control.signup_slot
  FOR EACH STATEMENT EXECUTE FUNCTION app.immutable();

-- Internal non-RLS exclusion registry so cross-workspace old/existing/deleted
-- subjects cannot be claimed by any signup slot even under FORCE RLS.
CREATE TABLE control.signup_subject_registry (
  issuer text COLLATE "C" NOT NULL,
  subject text COLLATE "C" NOT NULL,
  wid uuid NOT NULL REFERENCES control.workspace,
  origin text NOT NULL
    CHECK (origin IN ('external_identity', 'legacy_identity', 'deleted_subject', 'signup_slot')),
  PRIMARY KEY (issuer, subject, wid, origin)
);
CREATE INDEX signup_subject_registry_subject ON control.signup_subject_registry (subject);
REVOKE ALL ON TABLE control.signup_subject_registry FROM PUBLIC;

INSERT INTO control.signup_subject_registry (issuer, subject, wid, origin)
  SELECT issuer, subject, wid, 'external_identity' FROM control.external_identities
ON CONFLICT DO NOTHING;
INSERT INTO control.signup_subject_registry (issuer, subject, wid, origin)
  SELECT issuer, subject, wid, 'legacy_identity' FROM control.identity
ON CONFLICT DO NOTHING;
INSERT INTO control.signup_subject_registry (issuer, subject, wid, origin)
  SELECT issuer, subject, wid, 'deleted_subject' FROM control.deleted_subjects
ON CONFLICT DO NOTHING;

CREATE FUNCTION control.record_signup_subject() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  INSERT INTO control.signup_subject_registry (issuer, subject, wid, origin)
    VALUES (NEW.issuer, NEW.subject, NEW.wid, TG_ARGV[0])
  ON CONFLICT DO NOTHING;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.record_signup_subject() FROM PUBLIC;

CREATE TRIGGER signup_track_external_identity AFTER INSERT ON control.external_identities
  FOR EACH ROW EXECUTE FUNCTION control.record_signup_subject('external_identity');
CREATE TRIGGER signup_track_legacy_identity AFTER INSERT ON control.identity
  FOR EACH ROW EXECUTE FUNCTION control.record_signup_subject('legacy_identity');
CREATE TRIGGER signup_track_deleted_subject AFTER INSERT ON control.deleted_subjects
  FOR EACH ROW EXECUTE FUNCTION control.record_signup_subject('deleted_subject');

CREATE FUNCTION control.guard_signup_slot() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'signup slot immutable' USING ERRCODE = '42501';
  END IF;

  IF NOT EXISTS (
    SELECT FROM control.workspace w
    WHERE w.wid = NEW.wid
      AND w.status = 'active'
      AND w.legacy_key = 'signup-edge:' || NEW.slot
  ) OR NOT EXISTS (
    SELECT FROM control.workspace w
    WHERE w.wid = NEW.runtime_wid
      AND w.status = 'active'
      AND w.legacy_key = 'signup-work:' || NEW.slot
  ) THEN
    RAISE EXCEPTION 'invalid signup slot workspace' USING ERRCODE = '42501';
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF NEW.state <> 'reserved'
      OR EXISTS (SELECT FROM control.external_identities e WHERE e.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
      OR EXISTS (
        SELECT FROM control.identity_provider p
        WHERE p.wid = NEW.wid
          AND (p.connected OR p.external_identity_id IS NOT NULL OR p.version <> 1)
      )
      OR EXISTS (
        SELECT FROM control.users u
        WHERE u.wid = NEW.wid AND u.id = 'local-owner' AND u.email IS NOT NULL
      )
    THEN
      RAISE EXCEPTION 'invalid initial signup slot state' USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
  END IF;

  IF (NEW.wid, NEW.runtime_wid, NEW.slot, NEW.email_sha256)
     IS DISTINCT FROM
     (OLD.wid, OLD.runtime_wid, OLD.slot, OLD.email_sha256)
  THEN
    RAISE EXCEPTION 'signup slot key immutable' USING ERRCODE = '42501';
  END IF;

  IF OLD.state = 'reserved' THEN
    IF NEW.state = 'reserved' THEN
      IF NEW IS DISTINCT FROM OLD THEN
        RAISE EXCEPTION 'invalid signup slot update' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    ELSIF NEW.state = 'registered' THEN
      IF NEW.registered_at IS NULL OR NEW.registered_at <= 0
        OR NEW.issuer IS NOT NULL OR NEW.subject IS NOT NULL
        OR NEW.external_identity_id IS NOT NULL OR NEW.bound_at IS NOT NULL
        OR EXISTS (SELECT FROM control.external_identities e WHERE e.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
        OR NOT EXISTS (
          SELECT FROM control.identity_provider p
          WHERE p.wid = NEW.wid AND p.id = 1
            AND NOT p.connected AND p.external_identity_id IS NULL AND p.version = 1
        )
      THEN
        RAISE EXCEPTION 'invalid signup slot registration transition' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'invalid signup slot transition' USING ERRCODE = '42501';
  ELSIF OLD.state = 'registered' THEN
    IF NEW.state = 'registered' THEN
      IF NEW.registered_at IS DISTINCT FROM OLD.registered_at
        OR (OLD.register_effect_id IS NOT NULL
            AND NEW.register_effect_id IS DISTINCT FROM OLD.register_effect_id)
        OR NEW.issuer IS NOT NULL OR NEW.subject IS NOT NULL
        OR NEW.external_identity_id IS NOT NULL OR NEW.bound_at IS NOT NULL
      THEN
        RAISE EXCEPTION 'invalid signup slot update' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    ELSIF NEW.state = 'bound' THEN
      IF NEW.registered_at IS DISTINCT FROM OLD.registered_at
        OR (OLD.register_effect_id IS NOT NULL
            AND NEW.register_effect_id IS DISTINCT FROM OLD.register_effect_id)
        OR NEW.issuer IS NULL OR NEW.issuer = ''
        OR NEW.subject IS NULL OR NEW.subject = ''
        OR NEW.external_identity_id IS NULL OR NEW.external_identity_id = ''
        OR NEW.bound_at IS NULL OR NEW.bound_at <= 0
      THEN
        RAISE EXCEPTION 'invalid signup slot bind fields' USING ERRCODE = '42501';
      END IF;

      -- Serialize concurrent subject claims across all workspaces.
      PERFORM pg_advisory_xact_lock(hashtextextended('signup_subject:' || NEW.subject, 0));

      IF EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
        OR NOT EXISTS (
          SELECT FROM control.external_identities e
          WHERE e.wid = NEW.wid
            AND e.id = NEW.external_identity_id
            AND e.user_id = 'local-owner'
            AND e.protocol = 'native-v1'
            AND e.issuer = NEW.issuer
            AND e.subject = NEW.subject
            AND e.status = 'active'
            AND e.revoked_at IS NULL
        )
        OR EXISTS (
          SELECT FROM control.external_identities e
          WHERE e.wid = NEW.wid AND e.id <> NEW.external_identity_id
        )
        OR NOT EXISTS (
          SELECT FROM control.identity_provider p
          WHERE p.wid = NEW.wid AND p.id = 1
            AND p.connected
            AND p.external_identity_id = NEW.external_identity_id
            AND p.base_url = NEW.issuer
            AND p.version = 1
        )
      THEN
        RAISE EXCEPTION 'invalid signup slot bind state' USING ERRCODE = '42501';
      END IF;

      IF EXISTS (
        SELECT FROM control.signup_subject_registry r
        WHERE r.subject = NEW.subject
          AND (r.origin IN ('legacy_identity', 'deleted_subject') OR r.wid <> NEW.wid)
      ) OR EXISTS (
        SELECT FROM control.deleted_subjects d WHERE d.subject = NEW.subject
      ) OR EXISTS (
        SELECT FROM control.identity i WHERE i.subject = NEW.subject
      ) OR EXISTS (
        SELECT FROM control.external_identities e
        WHERE e.subject = NEW.subject AND e.wid <> NEW.wid
      ) THEN
        RAISE EXCEPTION 'subject excluded from signup slot' USING ERRCODE = '42501';
      END IF;

      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'invalid signup slot transition' USING ERRCODE = '42501';
  END IF;

  RAISE EXCEPTION 'signup slot bound immutable' USING ERRCODE = '42501';
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_slot() FROM PUBLIC;

CREATE TRIGGER guard_signup_slot BEFORE INSERT OR UPDATE OR DELETE ON control.signup_slot
  FOR EACH ROW EXECUTE FUNCTION control.guard_signup_slot();

CREATE FUNCTION control.record_signup_slot_subject() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  INSERT INTO control.signup_subject_registry (issuer, subject, wid, origin)
    VALUES (NEW.issuer, NEW.subject, NEW.wid, 'signup_slot')
  ON CONFLICT DO NOTHING;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.record_signup_slot_subject() FROM PUBLIC;

CREATE TRIGGER record_signup_slot_subject AFTER UPDATE ON control.signup_slot
  FOR EACH ROW WHEN (OLD.state = 'registered' AND NEW.state = 'bound')
  EXECUTE FUNCTION control.record_signup_slot_subject();

-- Defense-in-depth guards scoped strictly to signup-edge/signup-work workspaces.
CREATE FUNCTION control.guard_signup_identity() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF EXISTS (
    SELECT FROM control.workspace w
    WHERE w.wid IN (NEW.wid, NEW.target_wid)
      AND w.legacy_key ~ '^signup-(edge|work):(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  ) THEN
    RAISE EXCEPTION 'legacy identity forbidden on signup slot' USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_identity() FROM PUBLIC;
CREATE TRIGGER guard_signup_identity BEFORE INSERT ON control.identity
  FOR EACH ROW EXECUTE FUNCTION control.guard_signup_identity();

CREATE FUNCTION control.guard_signup_external_identity() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF NOT EXISTS (
    SELECT FROM control.workspace x
    WHERE x.wid = w
      AND x.legacy_key ~ '^signup-edge:(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  ) THEN
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
  END IF;

  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'signup slot external identity immutable' USING ERRCODE = '42501';
  END IF;

  IF NOT EXISTS (
    SELECT FROM control.signup_slot s WHERE s.wid = NEW.wid AND s.state = 'registered'
  ) OR NEW.user_id <> 'local-owner'
    OR NEW.protocol <> 'native-v1'
    OR NEW.status <> 'active'
    OR NEW.revoked_at IS NOT NULL
    OR EXISTS (SELECT FROM control.external_identities e WHERE e.wid = NEW.wid)
  THEN
    RAISE EXCEPTION 'external identity forbidden on signup slot' USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_external_identity() FROM PUBLIC;
CREATE TRIGGER guard_signup_external_identity BEFORE INSERT OR DELETE ON control.external_identities
  FOR EACH ROW EXECUTE FUNCTION control.guard_signup_external_identity();

CREATE FUNCTION control.guard_signup_provider() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF NOT EXISTS (
    SELECT FROM control.workspace x
    WHERE x.wid = w
      AND x.legacy_key ~ '^signup-edge:(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  ) THEN
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
  END IF;

  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'signup slot provider immutable' USING ERRCODE = '42501';
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF NEW.connected OR NEW.external_identity_id IS NOT NULL OR NEW.version <> 1 THEN
      RAISE EXCEPTION 'invalid initial signup slot provider' USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
  END IF;

  IF EXISTS (SELECT FROM control.signup_slot s WHERE s.wid = NEW.wid AND s.state = 'bound') THEN
    IF (NEW.type, NEW.base_url, NEW.external_identity_id, NEW.connected)
       IS DISTINCT FROM
       (OLD.type, OLD.base_url, OLD.external_identity_id, OLD.connected)
    THEN
      RAISE EXCEPTION 'bound signup slot provider immutable' USING ERRCODE = '42501';
    END IF;
  ELSIF NEW.connected OR NEW.external_identity_id IS NOT NULL THEN
    IF NOT EXISTS (
      SELECT FROM control.signup_slot s WHERE s.wid = NEW.wid AND s.state = 'registered'
    ) OR NEW.version <> 1
      OR NEW.base_url IS DISTINCT FROM OLD.base_url
      OR NEW.type IS DISTINCT FROM OLD.type
    THEN
      RAISE EXCEPTION 'provider connection forbidden in current signup state' USING ERRCODE = '42501';
    END IF;
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_provider() FROM PUBLIC;
CREATE TRIGGER guard_signup_provider BEFORE INSERT OR UPDATE OR DELETE ON control.identity_provider
  FOR EACH ROW EXECUTE FUNCTION control.guard_signup_provider();

CREATE FUNCTION control.guard_signup_session() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF EXISTS (
    SELECT FROM control.workspace x
    WHERE x.wid = NEW.wid
      AND x.legacy_key ~ '^signup-edge:(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  ) THEN
    IF NEW.protocol <> 'native-v1'
      OR NOT EXISTS (
        SELECT FROM control.signup_slot s
        WHERE s.wid = NEW.wid
          AND s.state = 'bound'
          AND s.external_identity_id = NEW.external_identity_id
      )
    THEN
      RAISE EXCEPTION 'session forbidden before signup slot bind' USING ERRCODE = '42501';
    END IF;
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_session() FROM PUBLIC;
CREATE TRIGGER guard_signup_session BEFORE INSERT ON control.user_sessions
  FOR EACH ROW EXECUTE FUNCTION control.guard_signup_session();

-- Grant SELECT, INSERT, UPDATE (never DELETE or TRUNCATE) on control.signup_slot
-- only to active signup-edge:<slot> edge principals.
CREATE FUNCTION control.grant_signup_slot() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF TG_OP <> 'INSERT' AND OLD.purpose = 'edge' AND EXISTS (
    SELECT FROM pg_catalog.pg_roles WHERE oid = OLD.role_oid AND rolname = OLD.login
  ) THEN
    EXECUTE format('REVOKE ALL ON TABLE control.signup_slot FROM %I', OLD.login);
  END IF;
  IF TG_OP <> 'DELETE' AND NEW.purpose = 'edge' AND EXISTS (
    SELECT FROM control.workspace w
    JOIN pg_catalog.pg_roles r ON r.oid = NEW.role_oid AND r.rolname = NEW.login
    WHERE w.wid = NEW.wid
      AND w.status = 'active'
      AND w.legacy_key ~ '^signup-edge:(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  ) THEN
    EXECUTE format('GRANT SELECT, INSERT, UPDATE ON TABLE control.signup_slot TO %I', NEW.login);
  END IF;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.grant_signup_slot() FROM PUBLIC;
CREATE TRIGGER grant_signup_slot AFTER INSERT OR UPDATE OR DELETE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_signup_slot();

DO $$
DECLARE edge_role name;
BEGIN
  FOR edge_role IN
    SELECT p.login
    FROM control.principal p
    JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
    JOIN control.workspace w ON w.wid = p.wid
    WHERE p.purpose = 'edge'
      AND w.status = 'active'
      AND w.legacy_key ~ '^signup-edge:(000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$'
  LOOP
    EXECUTE format('GRANT SELECT, INSERT, UPDATE ON TABLE control.signup_slot TO %I', edge_role);
  END LOOP;
END $$;
