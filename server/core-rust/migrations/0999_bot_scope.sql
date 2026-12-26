-- Run once all domain tables and foreign keys are present. New bot_id
-- columns must also be classified in the D06 inventory test.
SELECT control.attach_bot_scope();
