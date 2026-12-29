WITH base AS MATERIALIZED (
    SELECT t.id,t.title,t.description,t.priority,t.status,t.steps_json,t.updated_at,t.created_at,
        coalesce(nullif(t.bot_id,''),'me') AS owner,
        CASE WHEN coalesce(t.bot_id,'')='' THEN '我' ELSE coalesce(nullif(trim(b.name),''),t.bot_id) END AS owner_name,
        CASE WHEN t.undated THEN '' ELSE coalesce(nullif(t.due_date,''),$2) END AS day
    FROM app.todos t LEFT JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
    WHERE t.wid=$1 AND t.workspace_id='personal' AND t.owner_user_id='local-owner' AND t.deleted_at IS NULL
), matched AS MATERIALIZED (
    SELECT *,status<>'done' AND day<>'' AND day<$2 AS overdue FROM base
    WHERE ($3='all' OR ($3='open' AND status<>'done') OR status=$3)
        AND ($4='' OR CASE WHEN lower($4) IN ('me','我') THEN owner='me'
                ELSE owner=$4 OR lower(owner_name)=lower($4) END)
        AND ($5='' OR day=$5 OR ($5='today' AND day=$2) OR ($5='undated' AND day='')
                OR ($5='overdue' AND status<>'done' AND day<>'' AND day<$2))
        AND ($6='' OR strpos(lower(concat_ws(chr(10),id,title,description,owner,owner_name,
            (SELECT string_agg(step->>'text',chr(10)) FROM json_array_elements(steps_json::json) step))),lower($6))>0)
), page AS (
    SELECT id,owner_name,overdue FROM matched
    ORDER BY status='done',overdue DESC,
        CASE WHEN status<>'done' THEN coalesce(nullif(day,''),'9999-99-99') END,
        CASE WHEN status<>'done' THEN CASE priority WHEN '高' THEN 0 WHEN '普通' THEN 1 WHEN '低' THEN 2 ELSE 9 END END,
        CASE status WHEN 'review' THEN 0 WHEN 'running' THEN 1 WHEN 'todo' THEN 2 END,
        updated_at DESC,created_at DESC,id LIMIT $7
)
SELECT jsonb_build_object('counts',jsonb_build_object(
    'open',count(*) FILTER(WHERE status<>'done'),'todo',count(*) FILTER(WHERE status='todo'),
    'review',count(*) FILTER(WHERE status='review'),'running',count(*) FILTER(WHERE status='running'),
    'done',count(*) FILTER(WHERE status='done'),'overdue',count(*) FILTER(WHERE status<>'done' AND day<>'' AND day<$2),
    'dueToday',count(*) FILTER(WHERE status<>'done' AND day=$2),'undated',count(*) FILTER(WHERE status<>'done' AND day='')),
    'filtered',(SELECT count(*) FROM matched),'page',coalesce((SELECT jsonb_agg(page) FROM page),'[]'::jsonb))
FROM base
