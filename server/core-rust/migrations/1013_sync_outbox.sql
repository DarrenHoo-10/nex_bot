-- Plain state means "refresh the current projection". A transaction id is
-- only an idempotency key, never a publication watermark or an SSE sequence.
-- Only fenced workspace writers use these functions. No imported payload,
-- source sequence, bot reference or permission to edit the queue directly.
CREATE TABLE control.sync_outbox (
    wid uuid REFERENCES control.workspace,
    xid xid8,
    state_ms bigint NOT NULL,
    PRIMARY KEY (wid, xid)
);
REVOKE ALL ON control.sync_outbox FROM PUBLIC;
SELECT control.protect('control.sync_outbox', ARRAY['runtime']);
SELECT control.guard('control.sync_outbox');

-- Called by either deferred trigger, in whichever order they were queued.
-- Keep synchronous delivery the default for older writers, direct SQL,
-- cutover probes, signup seeding and registrations. The transaction-local
-- settings are hints for the committing process, never authorization.
CREATE FUNCTION control.apply_sync(x xid8, w uuid) RETURNS void LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE p control.pending_sync; s bigint; privacy bigint; n bigint; refresh_ms bigint;
BEGIN
    DELETE FROM control.pending_sync WHERE xid=x AND wid=w RETURNING * INTO p;
    IF NOT FOUND THEN RETURN; END IF;

    IF NOT p.privacy AND p.events='[]' AND p.removed='[]'
       AND p.state_ms IS NOT NULL AND current_setting('app.batch_sync',true)='on' THEN
        INSERT INTO control.sync_outbox AS q(wid,xid,state_ms) VALUES(w,x,p.state_ms)
            ON CONFLICT(wid,xid) DO UPDATE SET state_ms=greatest(q.state_ms,excluded.state_ms);
        PERFORM set_config('app.sync_queued','1',true);
        RETURN;
    END IF;

    -- Even a redaction without a removal id must have a new resume boundary.
    refresh_ms := p.state_ms;
    IF p.privacy AND refresh_ms IS NULL THEN
        refresh_ms:=floor(extract(epoch FROM clock_timestamp())*1000)::bigint;
    END IF;
    n:=jsonb_array_length(p.events)+(refresh_ms IS NOT NULL)::int;
    UPDATE app.sync_head SET cursor_value=cursor_value+n,revision=revision+n,
        privacy_epoch=privacy_epoch+p.privacy::int WHERE wid=w
        RETURNING cursor_value,privacy_epoch INTO STRICT s,privacy;
    -- The call-retention proof is based on a particular predecessor. If
    -- another privacy operation won first, never label that gap as retained.
    IF p.privacy AND privacy <> nullif(current_setting('app.retention_epoch',true),'')::bigint THEN
        RAISE EXCEPTION 'privacy changed' USING ERRCODE='40001';
    END IF;
    IF p.events <> '[]' THEN
        INSERT INTO app.sync_event(wid,seq,kind,created_ms)
            SELECT w,s-n+ord,item->>'kind',(item->>'ms')::bigint
            FROM jsonb_array_elements(p.events) WITH ORDINALITY e(item,ord);
    END IF;
    IF refresh_ms IS NOT NULL THEN
        INSERT INTO app.sync_event VALUES(w,s,'state',refresh_ms);
    END IF;
    IF p.removed <> '[]' THEN
        INSERT INTO app.removal(wid,seq,kind,removed_id,privacy_epoch)
            SELECT DISTINCT w,s,item->>'kind',item->>'id',privacy
            FROM jsonb_array_elements(p.removed) item;
    END IF;
    PERFORM set_config('app.sync_cursor',s::text,true);
END $$;
REVOKE ALL ON FUNCTION control.apply_sync(xid8,uuid) FROM PUBLIC;

CREATE OR REPLACE FUNCTION control.flush_sync() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    PERFORM control.apply_sync(NEW.xid, NEW.wid);
    RETURN NULL;
END $$;

-- While the old bot revision trigger exists, preserve its ordering for
-- synchronous events. A plain state write no longer needs the head at all.
CREATE OR REPLACE FUNCTION control.flush_bot_revisions() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM control.pending_bot_revision
        WHERE xid=NEW.xid AND wid=NEW.wid AND bot_id=NEW.bot_id) THEN
        RETURN NULL;
    END IF;
    PERFORM control.apply_sync(NEW.xid, NEW.wid);
    WITH pending AS (
        DELETE FROM control.pending_bot_revision WHERE xid=NEW.xid AND wid=NEW.wid
        RETURNING wid,bot_id,delta
    )
    INSERT INTO app.bot_lifecycle_revisions AS r(wid,bot_id,revision)
        SELECT wid,bot_id,delta FROM pending ORDER BY bot_id
        ON CONFLICT(wid,bot_id) DO UPDATE SET revision=r.revision+excluded.revision;
    RETURN NULL;
END $$;

-- Mark a privacy change without reserving an epoch during business writes.
CREATE FUNCTION control.mark_sync_privacy() RETURNS void LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
    IF NOT control.allowed(w,ARRAY['runtime']) THEN
        RAISE EXCEPTION 'denied' USING ERRCODE='42501';
    END IF;
    INSERT INTO control.pending_sync(xid,wid,privacy) VALUES(pg_current_xact_id(),w,true)
        ON CONFLICT(xid,wid) DO UPDATE SET privacy=true WHERE NOT pending_sync.privacy;
END $$;

-- DELETE RETURNING is the claim. Only the actual winners publish. A failed
-- commit leaves every selected row available, including after boot takeover.
-- Revisit the full pending prefix each time, including later-committing xids.
CREATE FUNCTION control.publish_sync() RETURNS integer LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); n integer; ms bigint;
BEGIN
    IF NOT control.allowed(w,ARRAY['runtime']) THEN
        RAISE EXCEPTION 'denied' USING ERRCODE='42501';
    END IF;
    WITH batch AS (
        SELECT xid FROM control.sync_outbox WHERE wid=w ORDER BY xid LIMIT 512
    ), taken AS (
        DELETE FROM control.sync_outbox WHERE wid=w AND xid IN (SELECT xid FROM batch)
        RETURNING state_ms
    )
    SELECT count(*), max(state_ms) INTO n,ms FROM taken;
    IF n>0 THEN
        PERFORM app.emit(w,'state',ms);
    END IF;
    RETURN n;
END $$;

-- Run as the caller. Force the sync trigger first, so track_privacy_gap
-- remains deferred until the matching removal rows are visible. Returning
-- transaction-local hints avoids rereading a shared head on every commit.
CREATE FUNCTION control.finish_sync(w uuid,batch boolean)
RETURNS TABLE(published bigint,queued boolean) LANGUAGE plpgsql AS $$
BEGIN
    PERFORM control.check_writer(w);
    PERFORM set_config('app.batch_sync',
        CASE WHEN batch AND current_setting('app.sync_explicit',true) IS DISTINCT FROM '1'
            THEN 'on' ELSE 'off' END,true);
    SET CONSTRAINTS control.flush_sync IMMEDIATE;
    SET CONSTRAINTS ALL IMMEDIATE;
    RETURN QUERY SELECT nullif(current_setting('app.sync_cursor',true),'')::bigint,
        coalesce(current_setting('app.sync_queued',true)='1',false);
END $$;

REVOKE ALL ON FUNCTION control.publish_sync(),control.mark_sync_privacy(),control.finish_sync(uuid,boolean) FROM PUBLIC;
CREATE FUNCTION control.grant_sync_publisher() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NEW.purpose='runtime' THEN
        EXECUTE format('GRANT EXECUTE ON FUNCTION control.publish_sync(),control.mark_sync_privacy(),control.finish_sync(uuid,boolean) TO %I', NEW.login);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.grant_sync_publisher() FROM PUBLIC;
CREATE TRIGGER grant_sync_publisher AFTER INSERT OR UPDATE ON control.principal
    FOR EACH ROW EXECUTE FUNCTION control.grant_sync_publisher();
CREATE TRIGGER grant_sync_publisher AFTER INSERT OR UPDATE ON control.shared_principal
    FOR EACH ROW EXECUTE FUNCTION control.grant_sync_publisher();
DO $$
DECLARE role_name name;
BEGIN
    FOR role_name IN
        SELECT DISTINCT r.rolname FROM (
            SELECT login,role_oid FROM control.principal WHERE purpose='runtime'
            UNION ALL
            SELECT login,role_oid FROM control.shared_principal WHERE purpose='runtime'
        ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    LOOP
        EXECUTE format('GRANT EXECUTE ON FUNCTION control.publish_sync(),control.mark_sync_privacy(),control.finish_sync(uuid,boolean) TO %I', role_name);
    END LOOP;
    -- Match the full-table inventory in the existing site role checks.
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
        GRANT SELECT,MAINTAIN ON control.sync_outbox TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
        GRANT SELECT ON control.sync_outbox TO nex_return_reader;
    END IF;
END $$;
