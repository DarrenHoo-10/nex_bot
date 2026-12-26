-- Forget every cached copy of a routine, including run and toggle replies.
CREATE INDEX routine_receipt_target ON app.tool_calls(wid,target_id,id)
    WHERE tool_name IN ('routine.save','routine.toggle','routine.run');
DROP INDEX app.routine_save_target;
