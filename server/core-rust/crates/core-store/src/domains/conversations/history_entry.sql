SELECT c.id,cp.branch_head,cp.branch_id,cp.through,cp.privacy_epoch
FROM app.session_event e JOIN app.conversations c ON c.id=e.conversation_id
JOIN LATERAL (SELECT * FROM app.session_checkpoint WHERE conversation_id=c.id
  ORDER BY through DESC LIMIT 1) cp ON true
WHERE e.event_id=$1 AND c.bot_id=$2 AND c.status<>'deleted'
  AND e.kind NOT IN ('redaction','session_start','branch')
  AND NOT app.chat_group_execution(c.id)
ORDER BY c.legacy_seq LIMIT 1
