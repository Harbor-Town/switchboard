-- When each email was last proved at the issuer. A server that asks for proof again (SB_OIDC_SESSION) lets a person's
-- tokens, and their runners', work only for so long after this, so someone the issuer no longer signs in is out
-- when that time is up, and so is everyone if the issuer cannot be asked.
--
-- By email and not by person: the email is what the issuer vouches for, and it does so for every org that knows it.
CREATE TABLE proof (
    id    uuid PRIMARY KEY DEFAULT uuidv7(),
    email text NOT NULL UNIQUE CONSTRAINT proof_email_check CHECK (email = lower(email) AND octet_length(email) <= 254),
    -- When the issuer made the newest ID token shown for it.
    at    timestamptz NOT NULL
);
