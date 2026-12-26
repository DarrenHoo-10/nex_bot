CREATE INDEX auto_review_running ON app.auto_approval_usage(wid,created_at) WHERE status='running';
CREATE INDEX approval_call_latest ON app.approvals(wid,tool_call_id,created_at DESC,legacy_seq DESC);
CREATE INDEX vault_wakeup_cleanup ON app.vault_wakeups(wid,coalesce(delivered_at,created_at)) WHERE status IN ('delivered','dead');
CREATE INDEX vault_item_purge ON app.vault_items(wid,deleted_at,id) WHERE deleted_at IS NOT NULL;
