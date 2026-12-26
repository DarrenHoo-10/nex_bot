-- Preview only. D20, D21 and D23 own the final registrations.
SELECT control.register_bot_table('app.personal_wecom_apps','清理','D20 合并预演临时登记');
SELECT control.register_bot_table('app.personal_wecom_task_origins','清理','D20 合并预演临时登记');
SELECT control.register_bot_table('app.stock_history_aliases','清理','D21 合并预演临时登记');
SELECT control.register_bot_table('app.bot_cli_sessions','清理','D23 合并预演临时登记');
SELECT control.register_bot_table('app.bot_cli_dispatches','清理','D23 合并预演临时登记');
SELECT control.register_bot_table('app.bot_cli_tool_records','保留','D23 合并预演临时登记');
SELECT control.register_bot_table('app.bot_cli_approvals','保留','D23 合并预演临时登记');
