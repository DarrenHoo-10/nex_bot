-- Import may only append. Preserve the verified D13 cursor until the
-- first delivery can apply this replacement under the workflow lock.
CREATE TABLE app.chat_group_restart (
    wid uuid NOT NULL REFERENCES control.workspace,
    conversation_id text NOT NULL,
    group_id text NOT NULL,
    through_seq bigint NOT NULL CHECK (through_seq>=0),
    PRIMARY KEY(wid,conversation_id),
    FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id)
);
SELECT control.protect('app.chat_group_restart'),control.guard('app.chat_group_restart');
