CREATE INDEX team_mail_call ON app.cli_team_mail
 (wid,type,(payload_json::jsonb->>'callRequestId'),created_at DESC,id DESC)
 WHERE payload_json IS NOT NULL AND payload_json::jsonb ? 'callRequestId';
CREATE INDEX team_completed_calls ON app.cli_team_call_receipts(wid,updated_at)
 WHERE status='done';
CREATE INDEX team_predecessor ON app.cli_team_workers(wid,run_id,review_replaced_by)
 WHERE review_replaced_by IS NOT NULL;
