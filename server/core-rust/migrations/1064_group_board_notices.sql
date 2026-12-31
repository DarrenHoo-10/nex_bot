-- Only explicit board notifications use the regular group delivery queue.
-- Keep references here, never a second durable copy of transient board text.
ALTER TABLE app.group_deliveries
  ADD COLUMN board_ready_at bigint,
  ADD COLUMN board_read_at bigint,
  ADD COLUMN board_entry_ids text[],
  ADD CONSTRAINT group_board_notice CHECK (
    (stage <> 'board' AND board_ready_at IS NULL AND board_read_at IS NULL AND board_entry_ids IS NULL)
    OR (stage = 'board' AND board_ready_at IS NOT NULL AND board_entry_ids IS NOT NULL
        AND cardinality(board_entry_ids) BETWEEN 1 AND 4)
  );
CREATE UNIQUE INDEX group_board_once ON app.group_deliveries(wid, group_id, root_id, bot_id)
  WHERE stage='board';
CREATE INDEX group_board_ready ON app.group_deliveries(wid, board_ready_at)
  WHERE stage='board' AND status='queued';
CREATE INDEX group_board_read ON app.group_deliveries(wid, board_read_at)
  WHERE stage='board' AND status='running' AND board_read_at IS NOT NULL;
