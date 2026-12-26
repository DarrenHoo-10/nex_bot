-- Internal batch cursors, never client state. A JSON null predecessor
-- means retry from the beginning. SQL NULL means no deferred item.
CREATE TABLE app.workflow_page (
    wid uuid REFERENCES control.workspace, lane text NOT NULL,
    position jsonb NOT NULL, retry_from jsonb, PRIMARY KEY(wid,lane)
);
SELECT control.protect('app.workflow_page'),control.guard('app.workflow_page');
ALTER TABLE app.group_drain ADD COLUMN recovery_epoch bigint,
    ADD COLUMN retry_tasks bigint[] NOT NULL DEFAULT '{}';
