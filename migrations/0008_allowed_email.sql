-- runs-with: 0007_runner_keys_only
-- An email that may join an org by signing in at the issuer the server trusts. It is an invite with no code and no
-- end, for whoever keeps a list of their people: nothing is passed on to anyone, and holding it proves nothing, since
-- only the issuer says whose an email is. A server that trusts no issuer has no use for it.
--
-- The row goes when its person joins. So removing them later is enough: nothing is left here to let them in again.
CREATE TABLE allowed_email (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL REFERENCES organization (id),
    email           text NOT NULL CHECK (email = lower(email) AND email ~ '^[^@[:space:]]+@[^@[:space:]]+$' AND char_length(email) <= 254),
    role            text NOT NULL CHECK (role IN ('admin', 'member')),
    -- NULL when it was the server's admin, who is nobody in the org.
    allowed_by      uuid,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, email),
    FOREIGN KEY (organization_id, allowed_by) REFERENCES actor (organization_id, id)
);
-- Which orgs an email may join, asked as it signs in.
CREATE INDEX allowed_email_email ON allowed_email (email);
