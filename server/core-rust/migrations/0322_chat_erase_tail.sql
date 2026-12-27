-- Only the last event page of a large withdrawal names its own tail.
-- Never truncate another withdrawal's fence in the same conversation.
ALTER TABLE app.chat_erase_batch ADD COLUMN tail_id text CHECK(tail_id IS NULL OR kind='event');
