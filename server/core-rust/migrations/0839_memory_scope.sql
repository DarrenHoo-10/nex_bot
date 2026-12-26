-- 0351 runs before D27 creates its tables. Use D06's idempotent installer
-- so bulk inserts and deletes always receive the scope_rows transition table.
SELECT control.attach_bot_scope();
