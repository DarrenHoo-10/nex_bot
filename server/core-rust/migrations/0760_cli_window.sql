-- Time windows also include long-running turns that began before the window.
CREATE INDEX cli_turn_end_window ON app.cli_agent_turns(wid,ended_at,started_at,session_key);
CREATE INDEX cli_span_end_window ON app.cli_agent_spans(wid,ended_at,started_at,session_key);
CREATE INDEX cli_wait_prompt ON app.cli_agent_requests(wid,session_key,created_at DESC,id DESC);
