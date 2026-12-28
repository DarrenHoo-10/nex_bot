WITH calls AS (SELECT id,task_id,target_id,tool_name FROM app.tool_calls WHERE wid=app.current_wid()),
                origins AS (SELECT routine_id FROM app.routine_origins WHERE task_id=ANY($1))
                SELECT EXISTS(SELECT FROM app.routine_tool_receipts r JOIN calls c ON r.call_id=c.id WHERE
                (c.task_id=ANY($1) OR (c.tool_name='routine.save' AND EXISTS(SELECT FROM origins o WHERE c.target_id=o.routine_id OR 'tool:'||c.id=o.routine_id)))
                AND r.result_json::jsonb<>jsonb_build_object('forgotten',true))
                OR EXISTS(SELECT FROM app.job_tool_receipts r JOIN calls c ON r.call_id=c.id WHERE c.task_id=ANY($1)
                AND r.result_json::jsonb<>jsonb_build_object('forgotten',true))
