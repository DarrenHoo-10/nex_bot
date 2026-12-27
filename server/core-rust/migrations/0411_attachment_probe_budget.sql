-- Pausing a receipt lookup never authorizes another PUT or DELETE.
ALTER TABLE app.attachment_probe ADD COLUMN owner_boot uuid;
