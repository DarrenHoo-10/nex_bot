-- A note, an old version and its editor can match the same deletion.
-- Limit each indexed source before deduplicating one bounded write page.
DELETE FROM app.conversation_note_item_history WHERE id IN (
    (SELECT id FROM app.conversation_note_item_history WHERE task_id=ANY($1) LIMIT $2)
    UNION
    (SELECT id FROM app.conversation_note_item_history WHERE edited_by_task_id=ANY($1) LIMIT $2)
    UNION
    (SELECT h.id FROM app.conversation_note_items n CROSS JOIN LATERAL (
       SELECT id FROM app.conversation_note_item_history h
        WHERE h.wid=n.wid AND h.conversation_id=n.conversation_id AND h.item_id=n.id LIMIT $2
     ) h WHERE n.task_id=ANY($1) LIMIT $2)
    LIMIT $2
)
