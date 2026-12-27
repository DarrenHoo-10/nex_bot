-- A rejected receipt is a terminal local decision, never a retry ticket.
-- Keep only the attempt identity and a fixed reason, never reply material.
CREATE TABLE app.library_rejections (
  wid uuid NOT NULL REFERENCES control.workspace,
  request_key text NOT NULL CHECK(length(request_key)=64),
  started_at bigint NOT NULL,
  kind text NOT NULL CHECK(kind IN ('matters','regroup','compose','review','merge')),
  reason text NOT NULL CHECK(reason IN ('invalid_result','merge_rejected')),
  rejected_at bigint NOT NULL,
  PRIMARY KEY(wid,request_key,started_at)
);
SELECT control.protect('app.library_rejections');
SELECT control.guard('app.library_rejections');
CREATE TRIGGER library_rejections_immutable BEFORE UPDATE OR DELETE ON app.library_rejections
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
