-- A session with no configured account is distinct from an old dispatch
-- whose account was never recorded. Never infer the latter from today's link.
ALTER TABLE app.bot_cli_dispatches
  ADD COLUMN account_id text,
  ADD COLUMN account_bound boolean NOT NULL DEFAULT false,
  ADD COLUMN pending_result_reason text,
  ADD COLUMN pending_result_error text;
