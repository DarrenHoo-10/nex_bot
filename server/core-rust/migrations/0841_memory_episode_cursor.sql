-- Remember fully rejected or acknowledged episode pages without copying text.
ALTER TABLE app.conversation_topic_marks ADD COLUMN scan_seq bigint NOT NULL DEFAULT 0;
