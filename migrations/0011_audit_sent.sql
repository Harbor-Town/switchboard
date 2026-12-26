-- runs-with: 0010_proof
-- How far the audit log has been sent to each place it is sent to (src/audit_out.rs): the server's own output, and
-- an address it posts entries to. A row is one place and one org, and `seq` is the last of that org's entries the
-- place has taken. The server's own entries are under the nil id, as in `audit`.
--
-- It is kept here and not in the server's memory so that a restart, or another instance, goes on from the entry
-- after the last one taken, and so that an entry is pruned only once every place has it. A place with no row has
-- taken nothing, so one that is set later is sent the whole log that is kept.
CREATE TABLE audit_sent (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL,
    sink            text NOT NULL CHECK (sink ~ '^[a-z][a-z_]*$' AND char_length(sink) <= 32),
    seq             bigint NOT NULL CHECK (seq > 0),
    UNIQUE (organization_id, sink)
);
