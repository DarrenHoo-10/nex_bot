-- Stale producers must never release a newer attempt's workbench guard.
ALTER TABLE app.cli_board_changes ADD COLUMN producer uuid,
    ADD COLUMN claimed_at bigint, ADD COLUMN sources text[];
