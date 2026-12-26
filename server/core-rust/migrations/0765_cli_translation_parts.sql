CREATE TABLE app.cli_translation_parts (
 wid uuid NOT NULL REFERENCES control.workspace,
 session_key text NOT NULL,
 part_key text NOT NULL,
 request_id text NOT NULL,
 state text NOT NULL CHECK(state IN ('running','done','failed')),
 result text,
 PRIMARY KEY(wid,session_key,part_key),
 FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);
SELECT control.protect('app.cli_translation_parts'),control.guard('app.cli_translation_parts');
