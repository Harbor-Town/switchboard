-- A bridge is a program outside the switchboard that carries direct messages between a person and the agents they
-- own to and from another app, such as a chat app the person already has open. An admin of the org makes one and
-- gets its token, once. `token_hash` is that token's SHA-256; the token is never stored. A removed bridge is kept,
-- since messages it carried name it, but its token no longer works.
CREATE TABLE bridge (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    name            text NOT NULL CHECK (btrim(name) <> '' AND char_length(name) <= 100),
    token_hash      bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    created_by      uuid NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    removed_at      timestamptz,
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, created_by) REFERENCES actor (organization_id, id)
);
-- No two bridges an org has now share a name.
CREATE UNIQUE INDEX bridge_name ON bridge (organization_id, name) WHERE removed_at IS NULL;

-- A link says that an account in a bridge's app is a person here. The person asks for one while signed in and gets a
-- code, which they send to the bridge from the account they mean; the bridge swaps the code, saying which account
-- sent it (`outside`, the app's own id for the account). Until then the row is only a code waiting: `code_hash` is
-- its SHA-256, and it is of no use after `expires_at`.
--
-- A link holds from `linked_at` until `unlinked_at`. While it holds, the bridge may post as the person to an agent
-- they own, and may read what is said between them from then on.
CREATE TABLE bridge_link (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    bridge_id       uuid NOT NULL,
    person_id       uuid NOT NULL,
    code_hash       bytea NOT NULL UNIQUE CHECK (octet_length(code_hash) = 32),
    created_at      timestamptz NOT NULL DEFAULT now(),
    expires_at      timestamptz NOT NULL,
    outside         text CHECK (octet_length(outside) BETWEEN 1 AND 200),
    linked_at       timestamptz,
    unlinked_at     timestamptz,
    FOREIGN KEY (organization_id, bridge_id) REFERENCES bridge (organization_id, id),
    FOREIGN KEY (organization_id, person_id) REFERENCES actor (organization_id, id),
    CHECK (expires_at > created_at),
    CHECK ((outside IS NULL) = (linked_at IS NULL)),
    CHECK (unlinked_at IS NULL OR linked_at IS NOT NULL)
);
-- On one bridge, an account is one person and a person is one account, for as long as the link holds.
CREATE UNIQUE INDEX bridge_link_outside ON bridge_link (bridge_id, outside) WHERE linked_at IS NOT NULL AND unlinked_at IS NULL;
CREATE UNIQUE INDEX bridge_link_person ON bridge_link (bridge_id, person_id) WHERE linked_at IS NOT NULL AND unlinked_at IS NULL;
CREATE INDEX bridge_link_organization ON bridge_link (organization_id, expires_at);
