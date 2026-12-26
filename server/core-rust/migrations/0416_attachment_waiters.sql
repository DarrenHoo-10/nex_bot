-- D14 resolves every D06 waiter for an immutable key in one handoff.
CREATE INDEX attachment_bot_object_waiters ON app.bot_lifecycle_objects(wid,object_key,operation_id);
