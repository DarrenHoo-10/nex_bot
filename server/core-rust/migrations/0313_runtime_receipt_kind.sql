-- Checkpoint IDs are runner-supplied. A checkpoint can never reserve
-- a model invocation or a tool attempt's receipt namespace.
ALTER TABLE app.runtime_receipt DROP CONSTRAINT runtime_receipt_pkey,
  ADD PRIMARY KEY (wid,run_id,kind,request_id);
