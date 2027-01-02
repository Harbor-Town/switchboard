-- runs-with: 0019_runner_lock
-- Connections: what an org's agents can be given from outside. There are two kinds, and an agent's owner switches
-- either on for an agent.
--
-- An extension is an MCP server: an address with a list of tools. The server calls a tool for an agent that asks for
-- it, with the key the extension was added with, and the extension is told nothing else.
--
-- A module is a service that works with the org through this API. It may be given leave to read with the eyes of the
-- agents it is on for, to add to what they read before a turn, and to work while they rest. It may bring tools too.
-- The server does not know what any of them does.
CREATE TABLE connection (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    kind            text NOT NULL CONSTRAINT connection_kind_check CHECK (kind IN ('extension', 'module')),
    -- What agents' owners switch on, what its routes are under, and what an agent's program calls its tools by.
    name            text NOT NULL CONSTRAINT connection_name_check CHECK (name ~ '^[a-z][a-z0-9-]{0,31}$'),
    -- What people call it.
    title           text NOT NULL CONSTRAINT connection_title_check CHECK (length(title) BETWEEN 1 AND 80),
    -- Where it is asked. A module without one is never asked: it only reads.
    url             text CONSTRAINT connection_url_check CHECK (url ~ '^https?://[^[:space:]]+$' AND length(url) <= 512),
    -- What goes with each question: a module's is made here, an extension's is the key it was added with, if it
    -- takes one. Kept as it is, since the server has to send it.
    secret          text,
    -- What a module asked for when it was added, and an admin of the org agreed to.
    asks            text[] NOT NULL DEFAULT '{}'
                    CONSTRAINT connection_asks_check CHECK (asks <@ ARRAY['speak', 'read', 'rest']),
    -- The tools it had when it was last looked at: what an agent is offered is what an admin could see.
    tools           jsonb NOT NULL DEFAULT '[]' CONSTRAINT connection_tools_check CHECK (jsonb_typeof(tools) = 'array'),
    added_by        uuid,
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- Removed: its tokens are revoked with it and it is asked nothing more. The row stays for what points at it.
    removed_at      timestamptz,
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, added_by) REFERENCES actor (organization_id, id),
    CONSTRAINT connection_address_check CHECK (
        CASE kind WHEN 'extension' THEN url IS NOT NULL AND asks = '{}' ELSE (url IS NULL) = (secret IS NULL) END)
);
-- One of a name at a time, of either kind. A removed one's name can be taken again.
CREATE UNIQUE INDEX connection_name ON connection (organization_id, name) WHERE removed_at IS NULL;

-- The switch: whether a connection is on for one agent, and settings that a module gave a meaning to. The server
-- stores them and never reads them. Set by the agent's owner.
CREATE TABLE agent_connection (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    connection_id   uuid NOT NULL,
    actor_id        uuid NOT NULL,
    enabled         boolean NOT NULL,
    settings        jsonb NOT NULL DEFAULT '{}'
                    CONSTRAINT agent_connection_settings_check
                    CHECK (jsonb_typeof(settings) = 'object' AND octet_length(settings::text) <= 65536),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (connection_id, actor_id),
    FOREIGN KEY (organization_id, connection_id) REFERENCES connection (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id)
);
-- An agent's switches, for showing them to its owner.
CREATE INDEX agent_connection_actor ON agent_connection (organization_id, actor_id);

-- A token's holder is now one of three: a person, a runner or a module.
ALTER TABLE token ADD COLUMN connection_id uuid;
ALTER TABLE token ADD CONSTRAINT token_connection_fkey
    FOREIGN KEY (organization_id, connection_id) REFERENCES connection (organization_id, id);
ALTER TABLE token DROP CONSTRAINT token_check;
ALTER TABLE token ADD CONSTRAINT token_holder_check CHECK (num_nonnulls(person_id, runner_id, connection_id) = 1);
CREATE INDEX token_connection ON token (organization_id, connection_id) WHERE connection_id IS NOT NULL;
