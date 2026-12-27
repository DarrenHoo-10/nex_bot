-- Only item/field references and fingerprints of randomized ciphertext.
-- NULL means an older call (consult tool arguments). An empty array means
-- injected material cannot be reconstructed safely after a restart.
ALTER TABLE app.device_dispatch ADD COLUMN mask_refs jsonb
    CHECK (mask_refs IS NULL OR jsonb_typeof(mask_refs)='array');
