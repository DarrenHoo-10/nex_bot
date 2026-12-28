-- The caller limits this to a page of pending cards or one previously pinned
-- approval. Do not pin mutable scheduling fields (version, run_generation,
-- tool status and delivery_run change during normal approval and execution).
SELECT jsonb_build_object(
 'id',a.id,'call',a.tool_call_id,'task',c.task_id,'bot',c.bot_id,
 'action',c.tool_name,'target',c.target_id,'kind',c.target_kind,
 'args',c.arguments_json,'envelope',c.canonical_envelope,'raw',c.authorization_snapshot_json,
 'digest',a.argument_hash,'policy',a.bot_policy_version,'mode',coalesce(m.version,0),
 'grant',g.policy_version,'topic',tp.conversation_id,'state',a.status,
 'linked',c.id IS NOT NULL AND t.id IS NOT NULL AND r.id IS NOT NULL
     AND (c.workspace_id,c.owner_user_id,c.argument_hash)=(a.workspace_id,a.owner_user_id,a.argument_hash)
     AND (t.workspace_id,t.owner_user_id,t.bot_id,t.conversation_id)=(c.workspace_id,c.owner_user_id,c.bot_id,c.conversation_id)
     AND c.version>0 AND a.version>0 AND a.bot_policy_version>0
     AND num_nonnulls(a.device_grant_id,a.grant_version,a.local_policy_version) IN (0,3),
 'unexpired',a.expires_at>floor(extract(epoch FROM clock_timestamp())*1000)
     -- Frozen v1 uses created_at + 1 solely to satisfy its schema check.
     -- The card and the owner's login always retain their own expiry.
     AND (t.deadline_at=t.created_at+1 OR t.deadline_at>floor(extract(epoch FROM clock_timestamp())*1000))
     AND s.expires_at>floor(extract(epoch FROM clock_timestamp())*1000),
 'unsent',a.status='pending' AND c.status='awaiting_approval' AND t.status='awaiting_approval'
     AND t.ended_at IS NULL AND a.consumed_at IS NULL AND a.decided_at IS NULL AND a.decided_by_session_id IS NULL
     AND coalesce(a.effect_key,'')='' AND c.effect_key IS NULL AND c.delivery_run IS NULL
     AND c.result_json IS NULL AND c.result_hash IS NULL AND c.result_artifact_id IS NULL
     AND NOT c.interrupted AND c.retention_stage=0
     AND NOT EXISTS(SELECT FROM app.device_calls x WHERE (x.wid,x.id)=(c.wid,c.id))
     AND NOT EXISTS(SELECT FROM app.outbox x WHERE (x.wid,x.payload_ref)=(c.wid,c.id))
     AND NOT EXISTS(SELECT FROM app.approval_reviews x WHERE (x.wid,x.source,x.request_id)=(a.wid,'NexBot',a.id)),
 'valid',a.argument_hash=c.argument_hash AND a.bot_policy_version=p.version AND c.digest_version=1 AND c.tool_version='1'
     AND c.arguments_json IS JSON OBJECT WITH UNIQUE KEYS
     AND c.canonical_envelope IS JSON OBJECT WITH UNIQUE KEYS
     AND c.authorization_snapshot_json IS JSON OBJECT WITH UNIQUE KEYS
     AND t.ended_at IS NULL AND t.status IN ('awaiting_approval','queued','running')
     AND c.retention_stage=0 AND NOT c.interrupted AND c.created_at<=a.created_at
     AND a.device_grant_id IS NULL AND a.grant_version IS NULL AND a.local_policy_version IS NULL
     AND (c.workspace_id,c.owner_user_id)=(a.workspace_id,a.owner_user_id)
     AND (t.workspace_id,t.owner_user_id,t.bot_id,t.conversation_id)=(c.workspace_id,c.owner_user_id,c.bot_id,c.conversation_id)
     AND (p.workspace_id,p.owner_user_id)=(a.workspace_id,a.owner_user_id)
     AND b.status='active' AND co.status='open' AND rs.status='active' AND r.id IS NOT NULL
     AND (tp.conversation_id IS NULL OR (tp.audience='private' AND tp.source_context IS JSON OBJECT WITH UNIQUE KEYS
           AND CASE WHEN tp.source_context IS JSON OBJECT THEN tp.source_context::jsonb='{}'::jsonb ELSE false END))
     AND l.origin='owner' AND t.authorized_session_id=t.initiated_by_session_id
     AND s.id=i.sender_session_id AND mbr.status='active' AND u.status='active'
     AND s.protocol='native-v1' AND s.revoked_at IS NULL
     AND i.input_kind='start' AND i.client_message_id<>'' AND i.client_message_id NOT LIKE 'ext-bot:%'
     AND i.content_json::jsonb->>'role' IS DISTINCT FROM 'system'
     AND NOT EXISTS(SELECT FROM app.stock_finance_sessions x WHERE (x.wid,x.session_id)=(t.wid,t.authorized_session_id))
     AND NOT EXISTS(SELECT FROM app.agent_topic_children x WHERE (x.wid,x.conversation_id)=(t.wid,t.conversation_id))
     AND NOT EXISTS(SELECT FROM app.agent_jobs x WHERE (x.wid,x.conversation_id)=(t.wid,t.conversation_id))
     AND NOT EXISTS(SELECT FROM app.a2a_messages x WHERE (x.wid,x.child_task_id)=(t.wid,t.id))
     AND NOT EXISTS(SELECT FROM app.group_task_origins x WHERE (x.wid,x.task_id)=(t.wid,t.id))
     AND NOT EXISTS(SELECT FROM app.group_conversations x WHERE (x.wid,x.conversation_id)=(t.wid,t.conversation_id))
     AND NOT EXISTS(SELECT FROM app.personal_feishu_messages x WHERE (x.wid,x.task_id)=(t.wid,t.id))
     AND NOT EXISTS(SELECT FROM app.personal_wecom_task_origins x WHERE (x.wid,x.task_id)=(t.wid,t.id))
     AND NOT EXISTS(SELECT FROM app.external_bots x WHERE (x.wid,x.bot_id)=(t.wid,t.bot_id))
     AND NOT EXISTS(SELECT FROM app.chat_external x WHERE x.conversation_id=t.conversation_id)
     AND NOT EXISTS(SELECT FROM app.message x WHERE (x.wid,x.task_id)=(t.wid,t.id) AND x.role='user' AND (x.sender_bot_id IS NOT NULL OR x.deleted_ms IS NOT NULL))
     AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks x WHERE (x.wid,x.task_id)=(t.wid,t.id)),
 'saved',pr.fingerprint=fp.digest AND pr.tool_call_id=c.id AND pr.task_id=t.id AND pr.mode_version=coalesce(m.version,0),
 'cut',pr.cut_id,'epoch',pr.cut_epoch,'prior',pr.disposition,'batch',pr.batch_id
), fp.digest
FROM cards a
LEFT JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
LEFT JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
LEFT JOIN app.task_runs r ON (r.wid,r.id,r.task_id,r.bot_id,r.conversation_id,r.runtime_session_id)=(c.wid,c.run_id,c.task_id,c.bot_id,c.conversation_id,c.runtime_session_id)
LEFT JOIN app.runtime_sessions rs ON (rs.wid,rs.id,rs.bot_id,rs.conversation_id)=(c.wid,c.runtime_session_id,c.bot_id,c.conversation_id)
LEFT JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(c.wid,c.bot_id,c.workspace_id,c.owner_user_id)
LEFT JOIN app.conversations co ON (co.wid,co.id,co.bot_id,co.owner_user_id)=(t.wid,t.conversation_id,t.bot_id,t.owner_user_id)
LEFT JOIN app.agent_topics tp ON (tp.wid,tp.conversation_id,tp.bot_id)=(t.wid,t.conversation_id,t.bot_id)
LEFT JOIN app.agent_task_links l ON (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
LEFT JOIN app.bot_policies p ON (p.wid,p.bot_id)=(t.wid,t.bot_id)
LEFT JOIN app.agent_approval_settings m ON (m.wid,m.bot_id)=(t.wid,t.bot_id)
LEFT JOIN app.user_sessions s ON (s.wid,s.id,s.workspace_id,s.user_id)=(t.wid,t.authorized_session_id,t.workspace_id,t.owner_user_id)
LEFT JOIN app.memberships mbr ON (mbr.wid,mbr.workspace_id,mbr.user_id)=(s.wid,s.workspace_id,s.user_id)
LEFT JOIN app.users u ON (u.wid,u.id)=(s.wid,s.user_id)
LEFT JOIN LATERAL (SELECT * FROM app.conversation_inputs ci WHERE
    (ci.wid,ci.task_id,ci.conversation_id,ci.bot_id,ci.workspace_id,ci.owner_user_id)=(t.wid,t.id,t.conversation_id,t.bot_id,t.workspace_id,t.owner_user_id)
    AND ci.status='accepted' ORDER BY input_seq DESC LIMIT 1) i ON true
LEFT JOIN app.devices d ON c.target_kind='device' AND (d.wid,d.id,d.owner_user_id,d.workspace_id)=(c.wid,c.target_id,c.owner_user_id,c.workspace_id)
    AND d.status='bound' AND d.revoked_at IS NULL
LEFT JOIN app.device_local_grants g ON (g.wid,g.device_id,g.owner_user_id,g.workspace_id)=(d.wid,d.id,c.owner_user_id,c.workspace_id)
    AND g.local_grant_id='shared' AND g.status='active'
LEFT JOIN app.legacy_approval_proof pr ON (pr.wid,pr.approval_id)=(a.wid,a.id)
CROSS JOIN LATERAL (SELECT sha256(convert_to(jsonb_build_array(a.wid,a.id,a.argument_hash,a.created_at,a.expires_at,
   a.bot_policy_version,a.device_grant_id,a.grant_version,a.local_policy_version,c.id,c.task_id,c.bot_id,c.run_id,c.runtime_session_id,c.assistant_entry_id,c.provider_tool_call_id,
   c.tool_name,c.tool_version,c.target_kind,c.target_id,c.arguments_json,c.canonical_envelope,c.authorization_snapshot_json,
   c.argument_hash,c.created_at,t.conversation_id,t.workspace_id,t.owner_user_id,t.initiated_by_session_id,t.authorized_session_id,
   t.created_at,t.deadline_at,r.run_no,r.started_at,rs.storage_key,l.origin,l.source_key,tp.audience,tp.source_context,
   s.version,s.expires_at,i.id,i.input_seq,i.request_hash,i.client_message_id,i.content_json,
   p.version,p.policy_json,m.mode,m.version,d.version,g.policy_version,g.scope_json)::text,'UTF8')) AS digest) fp
ORDER BY a.id COLLATE "C"
