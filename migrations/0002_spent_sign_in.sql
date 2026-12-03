-- An ID token signs its email in to an org once. The issuer's proof is good for some minutes, and the same one is
-- shown to each org its email is in, so it cannot simply be refused after its first use. What is kept is that it
-- was used for this org: a copy of it, read from wherever it was left, then gets no token of its own there.
--
-- `proof_hash` is the SHA-256 of the part of the ID token its signature covers. A row is of no use once the proof
-- is too old to be believed (`good_until`), and is removed by the next sign-in after that.
CREATE TABLE spent_sign_in (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    proof_hash      bytea NOT NULL CHECK (octet_length(proof_hash) = 32),
    spent_at        timestamptz NOT NULL DEFAULT now(),
    good_until      timestamptz NOT NULL,
    UNIQUE (organization_id, proof_hash)
);
CREATE INDEX spent_sign_in_good_until ON spent_sign_in (good_until);
