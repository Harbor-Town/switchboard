-- A person who is signed in adds a machine of theirs without signing in on it: they ask for an enrolment, and its
-- code is typed or pasted on the machine, which swaps it for a runner of that person's and the runner's token. The
-- code is what gets copied about, so it is good once, and for minutes.
--
-- `code_hash` is the SHA-256 of the code, which is never stored. `used_at` is set by whichever request swaps the
-- code first, and `runner_id` once that made the runner. A row is of no use after `expires_at`, and is removed by
-- the next enrolment its org asks for a day or more later.
CREATE TABLE enrolment (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    owner_id        uuid NOT NULL,
    name            text NOT NULL,
    code_hash       bytea NOT NULL UNIQUE CHECK (octet_length(code_hash) = 32),
    created_at      timestamptz NOT NULL DEFAULT now(),
    expires_at      timestamptz NOT NULL,
    used_at         timestamptz,
    runner_id       uuid,
    FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, runner_id) REFERENCES runner (organization_id, id),
    CHECK (expires_at > created_at),
    CHECK (runner_id IS NULL OR used_at IS NOT NULL)
);
CREATE INDEX enrolment_organization ON enrolment (organization_id, expires_at);
