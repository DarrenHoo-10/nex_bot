WITH recent AS MATERIALIZED (
    SELECT t.id,t.bot_id,t.conversation_id,t.objective,t.status,t.result_summary,t.created_at,t.ended_at,
           t.workspace_id,t.owner_user_id,t.legacy_seq
    FROM app.tasks t JOIN app.bots b ON b.id=t.bot_id
    WHERE t.owner_user_id=$1 AND b.status<>'deleted'
      AND NOT EXISTS(SELECT FROM app.group_task_origins o WHERE o.task_id=t.id AND o.execution=1)
    ORDER BY t.ended_at IS NULL DESC,t.created_at DESC,t.legacy_seq LIMIT 200
)
SELECT jsonb_build_object('id',t.id,'conversation_id',t.conversation_id,
       'root_conversation_id',coalesce(k.root_conversation_id,t.conversation_id),
       'bot_id',t.bot_id,'objective',t.objective,'status',t.status,'result_summary',t.result_summary,
       'created_at',t.created_at,'ended_at',t.ended_at,'origin',l.origin,
       'active_tool',(SELECT tool_name FROM app.tool_calls WHERE task_id=t.id
                      AND status IN ('proposed','awaiting_approval','ready','executing','unknown')
                      ORDER BY created_at DESC,legacy_seq LIMIT 1),
       'computer_device_id',dc.target_id,'computer_device_name',d.name,'computer_device_platform',d.platform,
       'external_group',CASE WHEN EXISTS(SELECT FROM app.chat_external e
              WHERE e.conversation_id IN (t.conversation_id,k.root_conversation_id)) THEN 1 ELSE 0 END)
FROM recent t
LEFT JOIN app.agent_task_links l ON l.task_id=t.id
LEFT JOIN app.agent_topic_children k ON k.conversation_id=t.conversation_id
LEFT JOIN LATERAL (SELECT target_id FROM app.tool_calls WHERE task_id=t.id
          AND tool_name='device.computer' AND status<>'rejected'
          ORDER BY created_at DESC,legacy_seq DESC LIMIT 1) dc ON true
LEFT JOIN app.devices d ON (d.id,d.workspace_id,d.owner_user_id)=(dc.target_id,t.workspace_id,t.owner_user_id)
ORDER BY t.ended_at IS NULL DESC,t.created_at DESC,t.legacy_seq
