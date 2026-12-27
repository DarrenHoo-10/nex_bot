-- Bind an in-progress multipart upload to its exact immutable object.
-- Older archives have only the upload id and are checked by filename.
ALTER TABLE app.archive_upload ADD COLUMN object_key text;
CREATE UNIQUE INDEX archive_upload_object_key ON app.archive_upload(wid,object_key)
    WHERE object_key IS NOT NULL;
