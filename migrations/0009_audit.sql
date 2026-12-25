-- runs-with: 0008_allowed_email
-- The audit log: who changed who can get in and what they may do, when, from where, and whether it was let. It is
-- what an org's admins and whoever runs the server read to answer "who did that?", and what a log collector follows.
-- Messages and tasks are not here: an org's events are their record.
--
-- An entry is written in the transaction that makes the change, so there is no change without its entry and no
-- entry for a change that did not happen. What was refused is written on its own.
--
-- It is made to outlast what it is about. It refers to nothing by a foreign key, and keeps the name each thing had
-- at the time, so an entry still reads after its person, runner or org is gone. A new kind of thing to record is a
-- new `action` and its own `detail`: no column is added for one.

-- An org's entries are numbered 1, 2, 3 in the order they were committed, which is what lets a reader follow the log
-- without missing one: the row here is locked from the entry's insert until its transaction ends. The server's own
-- entries, such as an org being made, are numbered under the nil id. A row's id is its org's, and it is no foreign
-- key, as nothing here is.
CREATE TABLE audit_head (
    id  uuid PRIMARY KEY,
    seq bigint NOT NULL CHECK (seq > 0)
);

CREATE TABLE audit (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    -- The org it happened in, or the nil id for what happened to the server itself.
    organization_id uuid NOT NULL,
    seq             bigint NOT NULL CHECK (seq > 0),
    at              timestamptz NOT NULL DEFAULT clock_timestamp(),
    -- What happened, as a thing and what became of it: `person.removed`, `token.made`, `sign_in.refused`. The set
    -- is open, and PROTOCOL.md lists the ones this server writes.
    action          text NOT NULL CHECK (action ~ '^[a-z][a-z_]*(\.[a-z][a-z_]*)+$' AND char_length(action) <= 64),
    -- `ok` if it was done, `refused` if it was asked for and not done.
    outcome         text NOT NULL DEFAULT 'ok' CHECK (outcome IN ('ok', 'refused')),
    -- Who did it: a `person` or a `runner` of the org, the `server_admin` (whoever holds the admin token), the
    -- `operator` (a command run on the server's machine), or `nobody` (a caller with no token, as at sign-in).
    actor_kind      text NOT NULL CHECK (actor_kind ~ '^[a-z][a-z_]*$' AND char_length(actor_kind) <= 32),
    actor_id        uuid,
    actor_name      text NOT NULL DEFAULT '',
    -- The token they came with, which says which of their sign-ins it was.
    token_id        uuid,
    -- What it was done to.
    target_kind     text CHECK (target_kind ~ '^[a-z][a-z_]*$' AND char_length(target_kind) <= 32),
    target_id       uuid,
    target_name     text NOT NULL DEFAULT '',
    -- Where the request came from, what sent it, and the id the server answered it with (`x-request-id`).
    ip              inet,
    client          text NOT NULL DEFAULT '' CHECK (char_length(client) <= 200),
    request_id      uuid,
    -- What is particular to the action, such as a role before and after. Never a secret, and never what was said.
    detail          jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(detail) = 'object'),
    UNIQUE (organization_id, seq)
);

-- An entry is never changed, and the table is never emptied. An entry is deleted only by what prunes old ones,
-- which says so first by setting `sb.audit_prune` to `on` for its transaction. Nothing in the server does yet.
CREATE FUNCTION sb_audit_kept() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' AND current_setting('sb.audit_prune', true) = 'on' THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'the audit log is only added to' USING ERRCODE = 'restrict_violation';
END $$;
CREATE TRIGGER audit_kept BEFORE UPDATE OR DELETE ON audit FOR EACH ROW EXECUTE FUNCTION sb_audit_kept();
CREATE TRIGGER audit_not_emptied BEFORE TRUNCATE ON audit FOR EACH STATEMENT EXECUTE FUNCTION sb_audit_kept();

-- The numbering only goes up: a number given back would be given out twice, and every change in the org would then
-- fail on its entry.
CREATE FUNCTION sb_audit_head_kept() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.id = OLD.id AND NEW.seq > OLD.seq THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'the audit log is only added to' USING ERRCODE = 'restrict_violation';
END $$;
CREATE TRIGGER audit_head_kept BEFORE UPDATE OR DELETE ON audit_head FOR EACH ROW EXECUTE FUNCTION sb_audit_head_kept();
CREATE TRIGGER audit_head_not_emptied BEFORE TRUNCATE ON audit_head FOR EACH STATEMENT EXECUTE FUNCTION sb_audit_kept();
