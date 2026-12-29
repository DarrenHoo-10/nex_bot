CREATE INDEX bot_object_outbox_unknown ON app.outbox(wid,attempt_id,effect_key)
    WHERE kind='bots.object.delete' AND state='unknown';
CREATE INDEX bot_object_outbox_settled ON app.outbox(wid,effect_key)
    WHERE kind='bots.object.delete' AND state IN ('sent','cancelled','failed');
