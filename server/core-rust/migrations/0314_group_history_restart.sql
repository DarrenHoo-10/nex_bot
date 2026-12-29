-- Import may only append. Preserve the verified D13 cursor until the
-- first delivery resets it under the workflow lock. The history limit is
-- applied to live messages at delivery, relative to the actual question.
CREATE TABLE app.chat_group_restart (
    wid uuid NOT NULL REFERENCES control.workspace,
    conversation_id text NOT NULL,
    group_id text NOT NULL,
    PRIMARY KEY(wid,conversation_id),
    FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id)
);
SELECT control.protect('app.chat_group_restart'),control.guard('app.chat_group_restart');
CREATE INDEX chat_restart_group ON app.chat_group_restart(wid,group_id);
