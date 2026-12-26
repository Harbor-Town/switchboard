-- runs-with: 0011_audit_sent
-- The usage report a server sends to its makers once a day, if whoever runs it turned that on (src/telemetry.rs). It
-- is off unless they did, and then this holds the two things the report needs kept: a name for this installation
-- that says nothing of whose it is, and when a report was last sent, so that a restart or a second instance does
-- not send another the same day.
--
-- There is one row at most, made the first time a report is shown or sent. `id` is that name: random, not uuidv7,
-- which would carry the moment it was made. `switchboard telemetry forget` deletes the row, and the next report is
-- under a new one that nothing ties to the old.
CREATE TABLE telemetry (
    id      uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    single  boolean NOT NULL DEFAULT true UNIQUE CHECK (single),
    sent_at timestamptz
);
