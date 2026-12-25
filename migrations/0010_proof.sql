-- Who each person is at the issuer, and when the issuer last vouched for them.

-- A person's `sub` at the issuer: what an ID token names them by, which stays theirs when their email changes and is
-- never given to anyone else, as an email can be. It is taken from the ID token they first sign in with, and from
-- then on that account is who they are: the same email under another `sub` is someone else.
ALTER TABLE actor
    ADD COLUMN subject text
    CONSTRAINT actor_subject_check CHECK (subject IS NULL OR (kind = 'person' AND subject <> '' AND octet_length(subject) <= 255));
CREATE UNIQUE INDEX actor_subject ON actor (organization_id, subject) WHERE subject IS NOT NULL;

-- When the issuer last vouched for each subject. A server that asks for proof again (SB_OIDC_SESSION) lets a
-- person's tokens, and their runners', work only for so long after this, so someone the issuer no longer signs in
-- is out when that time is up, and so is everyone if the issuer cannot be asked.
--
-- By subject and not by person: the issuer vouches for an account, and that counts in every org the account is in.
CREATE TABLE proof (
    id      uuid PRIMARY KEY DEFAULT uuidv7(),
    subject text NOT NULL UNIQUE CONSTRAINT proof_subject_check CHECK (subject <> '' AND octet_length(subject) <= 255),
    -- When the issuer made the newest ID token shown for it.
    at      timestamptz NOT NULL
);
