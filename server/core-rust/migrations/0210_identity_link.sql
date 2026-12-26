-- Resolve an opaque, provider-issued link ticket back to the owner/provider
-- operation. Neither the ticket nor session identifiers are stored here.
ALTER TABLE control.identity_effect ADD COLUMN link_ticket_digest text;
CREATE INDEX identity_link_ticket ON control.identity_effect(wid,link_ticket_digest)
  WHERE link_ticket_digest IS NOT NULL;
