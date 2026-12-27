-- Local scans have no remote receipt to hold a continuation. Only store
-- the lane digest and the ID of the last attempted chapter or page.
CREATE TABLE app.library_batch_cursor (
    wid uuid NOT NULL REFERENCES control.workspace,
    lane text NOT NULL CHECK (length(lane)=64),
    after_id text NOT NULL,
    next_at bigint NOT NULL,
    PRIMARY KEY (wid,lane)
);
SELECT control.protect('app.library_batch_cursor');
SELECT control.guard('app.library_batch_cursor');
