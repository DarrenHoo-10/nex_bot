-- The signed local device review job has no user session. Preserve its
-- verified reviewer hash separately from owner login attestations.
ALTER TABLE app.call_reconciliations DROP CONSTRAINT call_reconciliations_source_check;
ALTER TABLE app.call_reconciliations ADD CONSTRAINT call_reconciliations_source_check
  CHECK (source IN ('device_result','tool_receipt','owner_attestation') OR
         (source='device_admin' AND reviewed_by_session_id IS NULL
          AND coalesce(length(evidence_json::jsonb->>'reviewerHash')=64,false)));
