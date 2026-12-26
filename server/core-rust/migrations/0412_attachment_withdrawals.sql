-- The withdrawal outlives the original attachment and may belong to multiple
-- lifecycle operations. D06 never enqueues a second DELETE for these keys.
CREATE TABLE app.attachment_withdrawals (
  wid uuid REFERENCES control.workspace, operation_id text, object_key text,
  subject_id text NOT NULL, settled_at bigint,
  PRIMARY KEY (wid,operation_id,object_key)
);
SELECT control.protect('app.attachment_withdrawals');
SELECT control.guard('app.attachment_withdrawals');
CREATE INDEX attachment_withdrawals_key ON app.attachment_withdrawals(wid,object_key) WHERE settled_at IS NULL;
CREATE INDEX attachment_cleanup_bot ON app.chat_attachments(wid,bot_id,id);
CREATE INDEX archive_cleanup_bot ON app.archive_upload(wid,bot_id,id);
-- Cross-domain reference after integration:
-- (wid,operation_id) -> app.bot_lifecycle_operations(wid,id).

CREATE TABLE app.attachment_retained (
  wid uuid REFERENCES control.workspace, operation_id text, attachment_id text,
  subject_id text NOT NULL,
  PRIMARY KEY (wid,operation_id,attachment_id)
);
SELECT control.protect('app.attachment_retained');
SELECT control.guard('app.attachment_retained');
-- (wid,operation_id) -> app.bot_lifecycle_operations(wid,id).
