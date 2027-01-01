SELECT jsonb_build_object(
   'id',a.id,'argument_hash',a.argument_hash,'expires_at',a.expires_at,
   'tool_name',c.tool_name,'arguments_json',c.arguments_json,
   'authorization_snapshot_json',c.authorization_snapshot_json,'bot_id',c.bot_id,
   'conversation_id',c.conversation_id,'root_conversation_id',coalesce(k.root_conversation_id,c.conversation_id),
   'root_bot_id',coalesce(t.bot_id,c.bot_id),'task_id',c.task_id,'call_id',c.id,
   'external_group',CASE WHEN EXISTS (SELECT FROM app.chat_external e
      WHERE e.conversation_id IN (c.conversation_id,k.root_conversation_id)) THEN 1 ELSE 0 END),
   l.body,CASE WHEN c.tool_name LIKE 'device.%' OR c.tool_name LIKE 'cli.%' THEN d.name
               WHEN c.tool_name='connector.call' THEN m.name ELSE target.name END,
   CASE WHEN c.tool_name LIKE 'device.%' AND d.status<>'revoked'
             AND pg_input_is_valid(c.arguments_json, 'jsonb')
             AND jsonb_typeof(c.arguments_json::jsonb)='object'
             AND NULLIF(btrim(c.arguments_json::jsonb->>'deviceId'),'') IS NOT NULL
        THEN d.name ELSE NULL END
FROM app.approvals a JOIN app.tool_calls c ON c.id=a.tool_call_id
JOIN app.bots b ON b.id=c.bot_id
LEFT JOIN app.agent_topic_children k ON k.conversation_id=c.conversation_id
LEFT JOIN app.agent_topics t ON t.conversation_id=coalesce(k.root_conversation_id,c.conversation_id)
LEFT JOIN app.auto_approval_log l ON l.source='NexBot' AND l.request_id=a.id
LEFT JOIN app.devices d ON d.owner_user_id=b.owner_user_id AND d.id=CASE
    WHEN c.tool_name LIKE 'cli.%' AND c.tool_name<>'cli.start' THEN split_part(c.arguments_json::jsonb->>'key',':',1)
    ELSE coalesce(c.arguments_json::jsonb->>'deviceId','default') END
LEFT JOIN app.personal_connectors m ON m.id=c.arguments_json::jsonb->>'connectorId' AND m.owner_user_id=b.owner_user_id
LEFT JOIN app.bots target ON target.id=c.arguments_json::jsonb->>'botId' AND target.owner_user_id=b.owner_user_id
WHERE a.wid=app.current_wid() AND a.status='pending' AND a.owner_user_id='local-owner'
  AND b.owner_user_id=a.owner_user_id AND b.status<>'deleted'
  AND a.expires_at>extract(epoch FROM clock_timestamp())*1000
  AND NOT EXISTS(SELECT FROM app.approval_reviews r WHERE r.source='NexBot' AND r.request_id=a.id
     AND r.deadline>extract(epoch FROM clock_timestamp())*1000)
ORDER BY a.created_at,a.legacy_seq
