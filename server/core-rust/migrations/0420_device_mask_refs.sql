-- Only item/field references and fingerprints of randomized ciphertext.
-- NULL means a legacy call (consult tool arguments). JSON false is an
-- explicit proof of no injection. An empty array means injected material
-- cannot be reconstructed safely after a restart.
ALTER TABLE app.device_dispatch ADD COLUMN mask_refs jsonb
    CHECK (mask_refs IS NULL OR mask_refs='false'::jsonb OR jsonb_typeof(mask_refs)='array');
