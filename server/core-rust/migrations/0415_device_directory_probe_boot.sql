-- A new writer gets a fresh bounded receipt lookup budget, even if the
-- device was revoked and can no longer be renamed or paired by its owner.
ALTER TABLE app.device_directory_probe ADD COLUMN owner_boot uuid;
