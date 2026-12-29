-- Only new D14 copies. Existing D25 images are never owned by this attempt.
-- The revocation intent outlives the local image. Never store a signed URL.
CREATE TABLE app.cli_bridge_images (
    wid uuid NOT NULL REFERENCES control.workspace,
    id text NOT NULL,
    source_id text NOT NULL,
    op_id text NOT NULL,
    socket uuid NOT NULL,
    owner_boot uuid NOT NULL,
    effect_key text NOT NULL,
    attempt_id uuid NOT NULL,
    phase text NOT NULL CHECK (phase IN ('registering','armed','revoke')),
    next_check bigint NOT NULL,
    expires_at bigint NOT NULL,
    PRIMARY KEY (wid,id)
);
CREATE INDEX cli_bridge_op ON app.cli_bridge_images(wid,op_id);
CREATE INDEX cli_bridge_due ON app.cli_bridge_images(wid,phase,next_check);
SELECT control.protect('app.cli_bridge_images'),control.guard('app.cli_bridge_images');
