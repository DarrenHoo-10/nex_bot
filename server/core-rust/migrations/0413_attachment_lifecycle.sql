-- A retained archive still serves its parts to authorized shared owners.
-- A detached archive must be complete and cannot resume a retired session.
ALTER TABLE app.archive_upload ALTER COLUMN bot_id DROP NOT NULL;
ALTER TABLE app.archive_upload ADD CONSTRAINT detached_archive_complete
    CHECK (bot_id IS NOT NULL OR (complete AND session_id=''));
CREATE UNIQUE INDEX retained_attachment_id ON app.attachment_retained(wid,attachment_id);
CREATE INDEX cleanup_annotations ON app.file_annotations(wid,bot_id,legacy_seq);
ALTER TABLE app.attachment_retained ADD FOREIGN KEY (wid,attachment_id)
    REFERENCES app.chat_attachments(wid,id) ON DELETE CASCADE;
