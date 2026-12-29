CREATE FUNCTION app.current_wid() RETURNS uuid LANGUAGE sql STABLE AS $$
  SELECT nullif(current_setting('app.wid',true),'')::uuid
$$;

CREATE FUNCTION control.allowed(w uuid,purposes text[]) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
  SELECT EXISTS(SELECT 1 FROM control.principal p JOIN pg_roles r ON r.oid=p.role_oid
    JOIN control.workspace x ON x.wid=p.wid
    WHERE p.login=session_user AND r.rolname=session_user AND p.wid=w
      AND x.status='active' AND p.purpose=ANY(purposes))
$$;
REVOKE ALL ON FUNCTION control.allowed FROM PUBLIC;

CREATE FUNCTION control.protect(t regclass, purposes text[] DEFAULT ARRAY['runtime','shadow','import'])
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY scoped ON %s USING(wid=app.current_wid()) WITH CHECK(wid=app.current_wid())',t);
  EXECUTE format('CREATE POLICY pinned ON %s AS RESTRICTIVE USING(wid=app.current_wid() AND (SELECT control.allowed(app.current_wid(),%L::text[])))
    WITH CHECK(wid=app.current_wid() AND (SELECT control.allowed(app.current_wid(),%L::text[])))',t,purposes,purposes);
END $$;
REVOKE ALL ON FUNCTION control.protect FROM PUBLIC;
SELECT control.protect(c.oid::regclass) FROM pg_class c
 WHERE c.relnamespace='app'::regnamespace AND relkind='r';
