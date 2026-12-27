-- Cross-domain links for the workspace projections present at 3afe7a7ec.
-- The old TEXT identity columns remain text. Every reference includes wid (uuid).
-- agent_messages -> message, agent_inboxes -> inbox. No new cycles in this
-- graph. Any edge closing a future cycle must be DEFERRABLE INITIALLY DEFERRED.
-- Restore the legacy candidate key required by approvals (schema.sql:418).
ALTER TABLE app.device_grants ADD UNIQUE(wid,id,workspace_id,owner_user_id);

-- Child-side equality probes on parent delete/update. Keep these usable
-- for historical rows too. A live-status predicate cannot serve an FK.
-- device_grants_lookup indexes device_id before owner_user_id.
CREATE INDEX fk_device_grants_bot_owner ON app.device_grants(wid,bot_id,owner_user_id);
CREATE INDEX fk_approvals_call ON app.approvals(wid,tool_call_id,workspace_id,owner_user_id,argument_hash);
CREATE INDEX fk_approvals_grant ON app.approvals(wid,device_grant_id,workspace_id,owner_user_id);
CREATE INDEX fk_vault_requests_call ON app.vault_requests(wid,tool_call_id);
CREATE INDEX fk_agent_job_reports_message ON app.agent_job_reports(wid,message_id);
CREATE INDEX fk_chat_attachments_bot ON app.chat_attachments(wid,bot_id);
CREATE INDEX fk_routine_origins_task ON app.routine_origins(wid,task_id);
CREATE INDEX fk_agent_jobs_origin ON app.agent_jobs(wid,origin_task_id);
CREATE INDEX fk_agent_jobs_kept ON app.agent_jobs(wid,kept_bot_id);
CREATE INDEX fk_job_splits_bot ON app.job_splits(wid,bot_id);
CREATE INDEX fk_job_splits_conversation ON app.job_splits(wid,conversation_id);
CREATE INDEX fk_job_splits_origin ON app.job_splits(wid,origin_task_id);
CREATE INDEX fk_native_groups_lead ON app.native_groups(wid,lead_bot_id);
CREATE INDEX fk_group_conversations_bot ON app.group_conversations(wid,bot_id);

-- D07 / D08 · store.ts:126, schema.sql:190,220,287,528.
ALTER TABLE app.a2a_messages ADD CONSTRAINT cross_a2a_messages_call_id
  FOREIGN KEY(wid,call_id)
  REFERENCES app.tool_calls(wid,id);

-- D14 · store.ts:309,803. Only annotations cascade when the bot is deleted.
ALTER TABLE app.chat_attachments ADD CONSTRAINT cross_chat_attachments_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.chat_attachments ADD CONSTRAINT cross_chat_attachments_message_id
  FOREIGN KEY(wid,message_id)
  REFERENCES app.message(wid,id);
ALTER TABLE app.file_annotations ADD CONSTRAINT cross_file_annotations_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id) ON DELETE CASCADE;

-- D19. The private app is owned by its connector. Assistant deletion
-- disconnects channels and queues history cleanup before retiring the bot.
CREATE INDEX fk_personal_feishu_bot ON app.personal_feishu_apps(wid,bot_id);
CREATE INDEX feishu_shared_bot ON app.feishu_shared_apps(wid,bot_id);
ALTER TABLE app.personal_feishu_apps ADD CONSTRAINT cross_personal_feishu_apps_connector_id
  FOREIGN KEY(wid,connector_id)
  REFERENCES app.personal_connectors(wid,id) ON DELETE CASCADE;
ALTER TABLE app.personal_feishu_apps ADD CONSTRAINT cross_personal_feishu_apps_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);

-- D04 · schema.sql:404,453 and job-schema.ts:48. The device target is target_id.
ALTER TABLE app.device_grants ADD CONSTRAINT cross_device_grants_bot_id
  FOREIGN KEY(wid,bot_id,owner_user_id)
  REFERENCES app.bots(wid,id,owner_user_id);
ALTER TABLE app.device_calls ADD CONSTRAINT cross_device_calls_id
  FOREIGN KEY(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id)
  REFERENCES app.tool_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,target_id);
ALTER TABLE app.device_resource_leases ADD CONSTRAINT cross_device_resource_leases_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);

-- D16 · vault-schema.ts:21. Preserve events after item purge.
ALTER TABLE app.vault_requests ADD CONSTRAINT cross_vault_requests_message_id
  FOREIGN KEY(wid,message_id)
  REFERENCES app.message(wid,id);
ALTER TABLE app.vault_requests ADD CONSTRAINT cross_vault_requests_tool_call_id
  FOREIGN KEY(wid,tool_call_id)
  REFERENCES app.tool_calls(wid,id);

-- D09 · store.ts:308,388 and schema.sql:418,425.
ALTER TABLE app.agent_approval_settings ADD CONSTRAINT cross_agent_approval_settings_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.agent_approval_rules ADD CONSTRAINT cross_agent_approval_rules_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.approvals ADD CONSTRAINT cross_approvals_tool_call_id
  FOREIGN KEY(wid,tool_call_id,workspace_id,owner_user_id,argument_hash)
  REFERENCES app.tool_calls(wid,id,workspace_id,owner_user_id,argument_hash);
ALTER TABLE app.approvals ADD CONSTRAINT cross_approvals_device_grant_id
  FOREIGN KEY(wid,device_grant_id,workspace_id,owner_user_id)
  REFERENCES app.device_grants(wid,id,workspace_id,owner_user_id);

-- D10 · todo-schema.ts:14, store.ts:508 and the target-only 0502 lifecycle revision.
ALTER TABLE app.todo_runs ADD CONSTRAINT cross_todo_runs_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.todo_tool_receipts ADD CONSTRAINT cross_todo_tool_receipts_call_id
  FOREIGN KEY(wid,call_id)
  REFERENCES app.tool_calls(wid,id);
ALTER TABLE app.todo_lifecycle_revisions ADD CONSTRAINT cross_todo_lifecycle_revisions_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);

-- D11 · agent-schema.sql:36,46, client-schema.sql:12,16 and routine-schema.ts:69.
ALTER TABLE app.agent_routines ADD CONSTRAINT cross_agent_routines_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.inbox(wid,bot_id);
ALTER TABLE app.routine_tool_receipts ADD CONSTRAINT cross_routine_tool_receipts_call_id
  FOREIGN KEY(wid,call_id)
  REFERENCES app.tool_calls(wid,id);
ALTER TABLE app.routine_occurrences ADD CONSTRAINT cross_routine_occurrences_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.routine_occurrence_attempts ADD CONSTRAINT cross_routine_occurrence_attempts_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.routine_origins ADD CONSTRAINT cross_routine_origins_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);

-- D12 · job-schema.ts:8,29,38,47,71. Only the archive batches cascade.
ALTER TABLE app.agent_jobs ADD CONSTRAINT cross_agent_jobs_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.inbox(wid,bot_id);
ALTER TABLE app.agent_jobs ADD CONSTRAINT cross_agent_jobs_conversation_id
  FOREIGN KEY(wid,conversation_id)
  REFERENCES app.conversations(wid,id);
ALTER TABLE app.agent_jobs ADD CONSTRAINT cross_agent_jobs_origin_task_id
  FOREIGN KEY(wid,origin_task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.agent_jobs ADD CONSTRAINT cross_agent_jobs_kept_bot_id
  FOREIGN KEY(wid,kept_bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.job_splits ADD CONSTRAINT cross_job_splits_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.inbox(wid,bot_id);
ALTER TABLE app.job_splits ADD CONSTRAINT cross_job_splits_conversation_id
  FOREIGN KEY(wid,conversation_id)
  REFERENCES app.conversations(wid,id);
ALTER TABLE app.job_splits ADD CONSTRAINT cross_job_splits_origin_task_id
  FOREIGN KEY(wid,origin_task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.agent_job_reports ADD CONSTRAINT cross_agent_job_reports_task_id
  FOREIGN KEY(wid,task_id)
  REFERENCES app.tasks(wid,id);
ALTER TABLE app.agent_job_reports ADD CONSTRAINT cross_agent_job_reports_message_id
  FOREIGN KEY(wid,message_id)
  REFERENCES app.message(wid,id);
ALTER TABLE app.job_archive_batches ADD CONSTRAINT cross_job_archive_batches_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id) ON DELETE CASCADE;
ALTER TABLE app.job_tool_receipts ADD CONSTRAINT cross_job_tool_receipts_call_id
  FOREIGN KEY(wid,call_id)
  REFERENCES app.tool_calls(wid,id);

-- D13 · group-schema.ts:4,8,120. External task ids and retained labels are opaque.
ALTER TABLE app.native_groups ADD CONSTRAINT cross_native_groups_lead_bot_id
  FOREIGN KEY(wid,lead_bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.group_members ADD CONSTRAINT cross_group_members_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.group_conversations ADD CONSTRAINT cross_group_conversations_bot_id
  FOREIGN KEY(wid,bot_id)
  REFERENCES app.bots(wid,id);
ALTER TABLE app.group_conversations ADD CONSTRAINT cross_group_conversations_conversation_id
  FOREIGN KEY(wid,conversation_id)
  REFERENCES app.conversations(wid,id);

-- Pending parent keys. Do not reference the public control.* rows from an
-- unrelated workspace wid. D02 supplies no local session/membership projection.
-- D02 user_sessions(id,workspace_id,user_id) <- conversation_inputs.sender_session_id,
-- tasks.initiated_by_session_id / authorized_session_id and
-- device_enrollments.approved_by_session_id (+ workspace_id,owner_user_id).
-- D02 user_sessions(id) <- apns_devices.session_id ON DELETE CASCADE (store.ts:1039).
-- D02 memberships(workspace_id,user_id) <- devices and device_enrollments
-- (workspace_id,owner_user_id). approvals.decided_by_session_id is checked by G.
-- D06 bots has no workspace_id yet. The live device_grants FK checks wid,
-- bot_id and owner_user_id. Extend it with workspace_id when that key exists.
-- D15 model_connections(id,workspace_id,owner_user_id) <- task_runs.model_connection_id
-- D08 artifacts(id,workspace_id,owner_user_id) <- tool_calls.result_artifact_id
-- (both also include workspace_id,owner_user_id and wid, NO ACTION).
-- No source FK on agent_topic_inputs.session_id or on message_deletion_jobs.group_id
-- (store.ts:870). Tombstones must still work after the originating group is gone.
-- No FK on historical todo attachment references or vault event item references.
