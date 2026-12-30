-- Existing mail has no proof of a terminal wakeup. Never use it to
-- suppress a new notification, even when the recipient now uses a terminal.
ALTER TABLE IF EXISTS app.cli_team_mail
    ADD COLUMN terminal_pointer boolean NOT NULL DEFAULT false;
