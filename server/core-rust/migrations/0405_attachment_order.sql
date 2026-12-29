-- Preserve SQLite insertion order independently of the primary key and
-- timestamp. Neither ordering is a resume cursor.
ALTER TABLE app.chat_attachments ADD COLUMN legacy_seq bigint NOT NULL,
  ADD UNIQUE(wid,legacy_seq);
ALTER TABLE app.file_annotations ADD COLUMN legacy_seq bigint NOT NULL,
  ADD UNIQUE(wid,legacy_seq);
SELECT control.attach_legacy_seq('app.chat_attachments','legacy_seq');
SELECT control.attach_legacy_seq('app.file_annotations','legacy_seq');

CREATE INDEX attachments_message_order ON app.chat_attachments(wid,message_id,legacy_seq)
 WHERE message_id IS NOT NULL;
CREATE INDEX annotation_version_order ON app.file_annotations(wid,bot_id,revision,legacy_seq);
CREATE INDEX attachment_delete_due ON app.pending_attachment_deletions(wid,next_retry_at,created_at,object_key);
CREATE INDEX attachment_pending_key ON app.pending_attachment_uploads(wid,object_key);
CREATE INDEX attachment_sweep_due ON app.chat_attachments(wid,sweep_at,created_at,legacy_seq) WHERE bot_id IS NOT NULL;
CREATE INDEX archive_expiry ON app.archive_upload(wid,updated,id) WHERE NOT complete;
