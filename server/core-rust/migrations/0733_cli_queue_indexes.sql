-- Completed messages can outnumber the queue by several orders of magnitude.
-- Keep the visible list ordered and the dispatcher's candidate set small.
CREATE INDEX cli_live_entries ON app.cli_agent_outbox(wid,workbench_id,seq,id)
  WHERE status NOT IN ('confirmed','withdrawn');
CREATE INDEX cli_pending_heads ON app.cli_agent_outbox(wid,workbench_id,seq,id)
  WHERE status IN ('pending','claimed','uncertain');
