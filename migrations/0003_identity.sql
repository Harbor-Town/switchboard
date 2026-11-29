-- Accounts: a person can have an email and has a role, can be removed, and joins by an invite.
--
-- None of this changes how a request is trusted: that is still a bearer token. An email is how a person is found
-- again when they sign in with a proof of who they are (an ID token from the issuer this server is set to trust, or
-- an invite's one-time code), and the answer to signing in is a token like any other.

ALTER TABLE actor
    -- Lower case, and one person per email in an org. Only a person has one, and need not: someone the server's
    -- admin made by handle alone signs in with the token they were handed.
    ADD COLUMN email text,
    -- What a person may do to the org itself: an `admin` invites and removes people and sees everyone's tokens; a
    -- `member` does not. An agent has no role.
    ADD COLUMN role text,
    -- A removed person is kept, since what they said is still in the log under their id, but no token of theirs works
    -- and none can be made. An invite to their email brings them back.
    ADD COLUMN removed_at timestamptz;

-- Everyone here before roles was made by the server's admin, as the first person of an org is.
UPDATE actor SET role = 'admin' WHERE kind = 'person';

ALTER TABLE actor
    ADD CONSTRAINT actor_email_check CHECK (email = lower(email) AND email ~ '^[^@[:space:]]+@[^@[:space:]]+$' AND char_length(email) <= 254),
    ADD CONSTRAINT actor_role_check CHECK (role IN ('admin', 'member')),
    ADD CONSTRAINT actor_person_role CHECK ((kind = 'person') = (role IS NOT NULL)),
    ADD CONSTRAINT actor_person_only CHECK (kind = 'person' OR (email IS NULL AND removed_at IS NULL));
CREATE UNIQUE INDEX actor_email ON actor (organization_id, email) WHERE email IS NOT NULL;

-- An invite lets whoever proves they hold an email into an org, once. Its code is 256 random bits, shown once to
-- whoever made the invite and stored only as its SHA-256, as a token is. The server sends no mail: whoever made the
-- invite passes the code on.
--
-- An invite is open until it is accepted, revoked or past `expires_at`. An email has one invite at a time in an
-- org: inviting it again revokes the one before, so the newest code is the only one that works.
CREATE TABLE invite (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    email           text NOT NULL CHECK (email = lower(email) AND email ~ '^[^@[:space:]]+@[^@[:space:]]+$' AND char_length(email) <= 254),
    role            text NOT NULL CHECK (role IN ('admin', 'member')),
    invited_by      uuid NOT NULL,
    code_hash       bytea NOT NULL UNIQUE CHECK (octet_length(code_hash) = 32),
    created_at      timestamptz NOT NULL DEFAULT now(),
    expires_at      timestamptz NOT NULL,
    accepted_at     timestamptz,
    -- Who it made, or brought back, or signed in.
    accepted_by     uuid,
    revoked_at      timestamptz,
    FOREIGN KEY (organization_id, invited_by) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, accepted_by) REFERENCES actor (organization_id, id),
    CHECK (expires_at > created_at),
    CHECK ((accepted_at IS NULL) = (accepted_by IS NULL)),
    CHECK (accepted_at IS NULL OR revoked_at IS NULL)
);
CREATE UNIQUE INDEX invite_pending ON invite (organization_id, email) WHERE accepted_at IS NULL AND revoked_at IS NULL;
