-- The unique (wid,child_task_id) constraint in 0300 owns the lookup index.
DROP INDEX app.chat_child_task;
DROP INDEX app.runtime_job_parent;
