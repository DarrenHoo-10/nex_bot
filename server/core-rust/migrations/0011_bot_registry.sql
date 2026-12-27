-- Schema metadata owned by the migrator. Registration by qualified name
-- permits a domain to declare a table before another migration creates it.
CREATE TABLE control.bot_table_policy (
    relation_name text PRIMARY KEY CHECK (relation_name ~ '^(app|control)[.][a-z_][a-z0-9_]*$'),
    category text NOT NULL CHECK (category IN ('清理','保留','不适用')),
    reason text NOT NULL CHECK (btrim(reason)<>''),
    scope_mode text NOT NULL CHECK (scope_mode IN ('revision','guard','none')),
    CHECK (category<>'清理' OR scope_mode<>'none')
);

CREATE FUNCTION control.register_bot_table(relation_name text, category text, reason text)
RETURNS void LANGUAGE sql AS $$
    INSERT INTO control.bot_table_policy VALUES($1,$2,$3,CASE WHEN $2='清理' THEN 'revision' ELSE 'none' END);
$$;
REVOKE ALL ON FUNCTION control.register_bot_table(text,text,text) FROM PUBLIC;
