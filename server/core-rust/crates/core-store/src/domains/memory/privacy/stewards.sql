SELECT t.wid,t.topic_id,c.id,'steward','system','','',$3::bigint
              FROM app.assistant_topics t JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
              CROSS JOIN LATERAL(
                SELECT b.id FROM app.bots b LEFT JOIN app.user_topic_access u ON u.topic_id=t.topic_id AND u.principal=b.id
                LEFT JOIN app.user_topic_access w ON w.topic_id=t.topic_id AND w.principal='*'
                WHERE b.status='active' AND b.owner_user_id=$1 AND NOT b.id=ANY($2)
                 AND (coalesce(u.role,w.role)='reader' OR (b.id=m.bot_id AND coalesce(u.role,w.role) IS NULL))
                ORDER BY (coalesce(u.role,w.role)='reader') DESC NULLS LAST,
                 (SELECT max(created_ms) FROM app.message WHERE bot_id=b.id AND role='user') DESC NULLS LAST,b.id LIMIT 1
              ) c
              WHERE t.owner='user' AND t.parent_id IS NULL AND m.status='active'
                AND NOT EXISTS(SELECT FROM app.user_topic_access u WHERE u.topic_id=t.topic_id AND u.role='steward')
