-- Bind negative evidence to one DCP generation. A later device connection
-- must make its own observation before its directory can settle a change.
ALTER TABLE app.cli_agent_ops ADD COLUMN missing_socket uuid;

-- The original operation and its receipt remain queryable by op_id.
CREATE TABLE app.cli_change_closures (
    wid uuid NOT NULL REFERENCES control.workspace,
    op_id text NOT NULL,
    workbench_id text NOT NULL,
    actor text NOT NULL,
    request_id uuid NOT NULL,
    previous_code text,
    closed_at bigint NOT NULL,
    PRIMARY KEY(wid,op_id)
);
SELECT control.protect('app.cli_change_closures'),control.guard('app.cli_change_closures');
