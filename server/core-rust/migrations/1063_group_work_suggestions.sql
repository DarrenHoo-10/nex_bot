-- Routing ambiguity is not a work assignment. Keep only local work IDs
-- for the lead's delivery, never Jev request bodies, titles or scores.
ALTER TABLE app.group_messages ADD COLUMN work_suggestions text[]
    CHECK (cardinality(work_suggestions) BETWEEN 1 AND 2);
