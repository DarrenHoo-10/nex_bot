-- The primary key supports erasure from original to copy. Forwarding an
-- existing copy also needs to find its sources, including merged messages.
CREATE INDEX chat_copy_sources ON app.chat_copies(wid,copy,original);
