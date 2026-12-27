-- Replay protection is local bookkeeping. Keep RLS, the write fence and
-- uniqueness, but never serialize unrelated requests on the edge cursor.
DROP TRIGGER edge_changed ON control.identity_nonce;
