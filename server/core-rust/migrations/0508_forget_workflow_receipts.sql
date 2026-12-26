-- Forgetting is the only allowed change to these idempotency records.
-- Never permit removal, replacing a digest, or restoring a previous payload.
CREATE FUNCTION app.forget_workflow_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' AND NEW.result_json='{"forgotten":true}'
       AND (to_jsonb(NEW)-'result_json')=(to_jsonb(OLD)-'result_json') THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'immutable receipt' USING ERRCODE='42501';
END $$;
DROP TRIGGER routine_receipt_immutable ON app.routine_tool_receipts;
DROP TRIGGER job_tool_receipt_immutable ON app.job_tool_receipts;
CREATE TRIGGER routine_receipt_immutable BEFORE UPDATE OR DELETE ON app.routine_tool_receipts
  FOR EACH ROW EXECUTE FUNCTION app.forget_workflow_receipt();
CREATE TRIGGER job_tool_receipt_immutable BEFORE UPDATE OR DELETE ON app.job_tool_receipts
  FOR EACH ROW EXECUTE FUNCTION app.forget_workflow_receipt();
CREATE INDEX routine_origin_task ON app.routine_origins(wid,task_id,routine_id);
CREATE INDEX routine_save_target ON app.tool_calls(wid,target_id,id) WHERE tool_name='routine.save';
