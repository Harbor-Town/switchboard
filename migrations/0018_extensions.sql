-- Extensions: outside services that work with an org through this API, and what the server keeps for them. It does
-- not know what any of them does.
--
-- An org's admin names one and is given a token for it. The token's holder is the extension itself: it reads with the
-- eyes of the agents it is switched on for, and nothing more, and it posts nothing.
CREATE TABLE extension (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    -- What agents' owners switch on, and what its routes are under: short, lower case, as a handle is.
    name            text NOT NULL CONSTRAINT extension_name_check CHECK (name ~ '^[a-z][a-z0-9-]{0,31}$'),
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- Removed: its tokens are revoked with it and it reads nothing more. The row stays for what points at it.
    removed_at      timestamptz,
    UNIQUE (organization_id, id)
);
-- One of a name at a time. A removed one's name can be taken again.
CREATE UNIQUE INDEX extension_name ON extension (organization_id, name) WHERE removed_at IS NULL;

-- The switch: whether an extension is on for one agent, and settings the extension gave a meaning to. The server
-- stores them and never reads them. Set by the agent's owner.
CREATE TABLE agent_extension (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    extension_id    uuid NOT NULL,
    actor_id        uuid NOT NULL,
    enabled         boolean NOT NULL,
    settings        jsonb NOT NULL DEFAULT '{}'
                    CONSTRAINT agent_extension_settings_check
                    CHECK (jsonb_typeof(settings) = 'object' AND octet_length(settings::text) <= 65536),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (extension_id, actor_id),
    FOREIGN KEY (organization_id, extension_id) REFERENCES extension (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id)
);
-- An agent's switches, for showing them to its owner.
CREATE INDEX agent_extension_actor ON agent_extension (organization_id, actor_id);

-- A token's holder is now one of three: a person, a runner or an extension.
ALTER TABLE token ADD COLUMN extension_id uuid;
ALTER TABLE token ADD CONSTRAINT token_extension_fkey
    FOREIGN KEY (organization_id, extension_id) REFERENCES extension (organization_id, id);
ALTER TABLE token DROP CONSTRAINT token_check;
ALTER TABLE token ADD CONSTRAINT token_holder_check CHECK (num_nonnulls(person_id, runner_id, extension_id) = 1);
CREATE INDEX token_extension ON token (organization_id, extension_id) WHERE extension_id IS NOT NULL;
