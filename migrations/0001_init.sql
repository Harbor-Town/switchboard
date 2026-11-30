-- The switchboard's whole schema. One switchboard can hold many organizations, so every row carries organization_id and
-- every link between rows is a composite key that includes it: the database itself refuses a row that crosses orgs.
--
-- Every table has a uuid `id` as its primary key. Whatever else must be one of a kind is a UNIQUE of its own.

CREATE TABLE organization (
    id         uuid PRIMARY KEY,
    -- The org's name in an address, such as `acme` in acme.harbor.town: one DNS label.
    slug       text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    name       text NOT NULL,
    -- The seq of the org's newest event. Bumping it takes this row's lock, which is what puts the org's events in
    -- one order.
    last_seq   bigint NOT NULL DEFAULT 0 CHECK (last_seq >= 0),
    -- Set through the admin API to pause asking agents anything in this org, and cleared to resume. While it is set,
    -- `sb_append` refuses a message that would open a task. Who sets it, and why, is not the switchboard's to know:
    -- the reason is the caller's own words, handed back to whoever is refused.
    asks_paused_since  timestamptz,
    asks_paused_reason text CHECK (char_length(asks_paused_reason) BETWEEN 1 AND 500),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- A machine that runs agents. It signs in with its own token and hosts the agents that name it.
--
-- A runner hears of work only through its stream, so whether it is here is whether it holds one open. `stream` is
-- the newest one it opened, and `last_seen_at` when the runner last answered on it. That stream's end clears
-- `stream`; an older one's end changes nothing. A server instance that dies cannot clear it, so a reader also takes a
-- runner not seen for a while as gone.
CREATE TABLE runner (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    name            text NOT NULL CHECK (name <> ''),
    stream          uuid,
    last_seen_at    timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    UNIQUE (organization_id, name)
);

-- People and agents are both actors: either can send, receive, wait on a reply or owe one.
--
-- Who is in an org is part of its log. Every change to an actor is stored as an `actor.changed` event, in the same
-- transaction as the change and under the same lock on the org's row that `sb_append` takes, so it has its place in
-- the one order. The event's actor is whoever made the change, and its body is the actor as the directory shows it.
-- It belongs to no conversation. The change is also announced on `sb_directory`, so every instance drops the directory it
-- was keeping. The server writes these; see `logged` in db.rs.
CREATE TABLE actor (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    kind            text NOT NULL CHECK (kind IN ('person', 'agent')),
    -- 1 to 32 of a-z, 0-9, `_` and `-`, starting with a letter or a digit.
    handle          text NOT NULL CHECK (handle ~ '^[a-z0-9][a-z0-9_-]{0,31}$'),
    name            text NOT NULL,
    -- An agent has both and a person has neither: the person it belongs to and the runner that hosts it.
    owner_id        uuid,
    runner_id       uuid,
    -- The open build's start-up text for an agent. The closed fingerprint service replaces this with rendered layers.
    instructions    text NOT NULL DEFAULT '',
    -- For an agent: the harness and the model it runs on. NULL leaves the choice to its runner.
    harness         text,
    model           text,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    UNIQUE (organization_id, handle),
    FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, runner_id) REFERENCES runner (organization_id, id),
    CHECK ((kind = 'agent') = (owner_id IS NOT NULL)),
    CHECK ((kind = 'agent') = (runner_id IS NOT NULL)),
    CHECK (kind = 'agent' OR (instructions = '' AND harness IS NULL AND model IS NULL))
);

-- The simple sign-in: a bearer token, stored only as its SHA-256, bound to one org and to one person or one runner.
-- Every token expires. Its holder can make another and revoke any of their own; the admin can do both for anyone.
-- Revoking one is announced on `sb_token` with its id, so every instance stops trusting it at once. A token that
-- was revoked or has expired never works again: neither time is ever moved.
CREATE TABLE token (
    id              uuid PRIMARY KEY,
    hash            bytea NOT NULL UNIQUE CHECK (octet_length(hash) = 32),
    organization_id uuid NOT NULL REFERENCES organization (id),
    -- Its holder: a person (an actor; the server gives no agent a token) or a runner.
    person_id       uuid,
    runner_id       uuid,
    -- What its holder calls it, such as "zed on my laptop", to tell their tokens apart. Two can be called the same.
    label           text NOT NULL DEFAULT '',
    created_at      timestamptz NOT NULL DEFAULT now(),
    expires_at      timestamptz NOT NULL,
    revoked_at      timestamptz,
    FOREIGN KEY (organization_id, person_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, runner_id) REFERENCES runner (organization_id, id),
    CHECK ((person_id IS NULL) <> (runner_id IS NULL)),
    CHECK (expires_at > created_at)
);
-- A holder's tokens, for listing them.
CREATE INDEX token_person ON token (organization_id, person_id) WHERE person_id IS NOT NULL;
CREATE INDEX token_runner ON token (organization_id, runner_id) WHERE runner_id IS NOT NULL;

CREATE TABLE conversation (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    kind            text NOT NULL CHECK (kind IN ('dm', 'group')),
    -- A group has a title. A direct message has none: it is shown by who is in it.
    title           text,
    -- For a direct message: the two actors, the smaller id first, so the same pair always finds the same conversation.
    -- They are the same actor in someone's conversation with themself.
    dm_low_id       uuid,
    dm_high_id      uuid,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    UNIQUE (organization_id, dm_low_id, dm_high_id),
    FOREIGN KEY (organization_id, dm_low_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, dm_high_id) REFERENCES actor (organization_id, id),
    CHECK ((kind = 'group') = (title IS NOT NULL)),
    CHECK ((kind = 'dm') = (dm_low_id IS NOT NULL)),
    CHECK ((kind = 'dm') = (dm_high_id IS NOT NULL)),
    CHECK (dm_low_id <= dm_high_id)
);

CREATE TABLE conversation_member (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL,
    conversation_id       uuid NOT NULL,
    actor_id        uuid NOT NULL,
    -- An actor is in a conversation once. Every post looks its sender up here.
    UNIQUE (conversation_id, actor_id),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id)
);

-- A task is "waiter is waiting on owner for a reply to this message". It is the only mutable row on the hot path.
--
-- opened_seq, closed_seq and stop_seq are the seqs of events of this org. They are not foreign keys: `sb_append` is
-- the only thing that writes them, and it writes the task and its event together.
CREATE TABLE task (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    conversation_id       uuid NOT NULL,
    -- Who sent the message and is waiting, and who was addressed and owes the reply. (An actor's owner_id is another
    -- thing: the person an agent belongs to.)
    waiter_id       uuid NOT NULL,
    owner_id        uuid NOT NULL,
    -- The task whose turn sent the message that opened this one: agent A asking agent B for help.
    parent_id       uuid,
    responsibility_key text,
    state           text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'running', 'closed')),
    opened_seq      bigint NOT NULL,
    closed_seq      bigint,
    -- Anyone in the org can ask a task that is not closed to stop. Asking is a `task.stop` event and its seq is kept
    -- here. It is a request, not a state: the task stays open or running until its owner closes it, which a runner
    -- does as soon as it sees the request. A runner that was away finds stop_seq set in its inbox.
    stop_seq        bigint,
    opened_at       timestamptz NOT NULL DEFAULT now(),
    closed_at       timestamptz,
    UNIQUE (organization_id, id),
    -- One message opens at most one task for each actor it addresses.
    UNIQUE (organization_id, opened_seq, owner_id),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, waiter_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, parent_id) REFERENCES task (organization_id, id),
    CHECK ((state = 'closed') = (closed_seq IS NOT NULL)),
    CHECK ((closed_seq IS NULL) = (closed_at IS NULL)),
    CHECK (closed_seq > opened_seq),
    CHECK (stop_seq > opened_seq)
);
-- An agent's inbox: its tasks that are not closed, oldest first.
CREATE INDEX task_inbox ON task (organization_id, owner_id, opened_seq) WHERE state <> 'closed';

-- The log. Everything a client is ever pushed is one row here, and (organization_id, seq) is the only order there is.
--   message        someone said something in a conversation; may open tasks, may close one
--   task.started   the owner's harness began the turn
--   step           one step of a turn (a tool call, a plan, a thought); never the tool's full output
--   task.stop      someone asked the task's owner to stop the turn
--   actor.changed  an actor was made or changed; the body is the actor as the directory shows it
CREATE TABLE event (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL REFERENCES organization (id),
    seq             bigint NOT NULL CHECK (seq > 0),
    kind            text NOT NULL CHECK (kind IN ('message', 'task.started', 'step', 'task.stop', 'actor.changed')),
    conversation_id       uuid,
    actor_id        uuid,
    task_id         uuid,
    -- Stored and handed back, never interpreted: the closed responsibilities service keys its rows with it.
    responsibility_key text,
    -- A key the sender makes up for one post and sends again with every retry of it, so a retry after a lost reply
    -- does not post twice. It means something only to that sender.
    idempotency_key text,
    body            jsonb NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, seq),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, task_id) REFERENCES task (organization_id, id)
);
CREATE UNIQUE INDEX event_idempotency_key ON event (organization_id, actor_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX event_conversation ON event (organization_id, conversation_id, seq);

-- The one write path for the log. Every event the switchboard stores goes through this function, in one round trip
-- (`actor.changed` is the exception: the server writes it with the actor, under the same lock).
--
-- The first statement bumps the org's counter and so takes the org row's lock. Everything after it runs with that lock
-- held, which gives two guarantees:
--   * Events commit in seq order. A reader that asks for "everything after N" can never be skipped past an event
--     that was numbered earlier but committed later.
--   * The checks below see every earlier post to this org, so a task cannot be started, closed or stopped twice.
-- A failed check raises, which undoes the bump with everything else. The reason is named in the error's constraint
-- field, which the server reads into `Refusal` (db.rs); the message is only for the log.
--
--   p_task   the task this event belongs to. For a message sent from inside a turn it is that turn's task, and any
--            tasks the message opens record it as their parent.
--   p_move   NULL, 'running' (the owner's harness started the turn), 'closed' (this message is the reply owed) or
--            'stop' (the sender asks the task's owner to stop; the sender need not be the owner or in the conversation, and
--            a task is asked once).
--   p_conversation NULL means "the task's conversation", which is where a reply always goes.
CREATE FUNCTION sb_append(
    p_org uuid, p_actor uuid, p_kind text, p_conversation uuid, p_task uuid, p_move text,
    p_open_ids uuid[], p_open_owners uuid[],
    p_responsibility_key text, p_idempotency_key text, p_body jsonb,
    OUT o_seq bigint, OUT o_at timestamptz, OUT o_conversation uuid, OUT o_responsibility_key text)
LANGUAGE plpgsql AS $$
DECLARE
    v_task task;
    v_stop boolean := p_move IS NOT DISTINCT FROM 'stop';
    v_paused boolean;
    v_reason text;
BEGIN
    UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq, asks_paused_since IS NOT NULL, asks_paused_reason INTO o_seq, v_paused, v_reason;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such org' USING CONSTRAINT = 'no_such_org';
    ELSIF v_paused AND cardinality(p_open_ids) > 0 THEN
        RAISE EXCEPTION 'asking agents is paused in this org' USING CONSTRAINT = 'asks_paused', DETAIL = coalesce(v_reason, '');
    END IF;
    o_conversation := p_conversation;
    o_responsibility_key := p_responsibility_key;

    IF p_task IS NOT NULL THEN
        SELECT * INTO v_task FROM task WHERE id = p_task AND organization_id = p_org;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'no such task' USING CONSTRAINT = 'no_such_task';
        ELSIF NOT v_stop AND v_task.owner_id <> p_actor THEN
            RAISE EXCEPTION 'only the task''s owner can act on it' USING CONSTRAINT = 'not_the_owner';
        ELSIF v_task.state = 'closed' THEN
            RAISE EXCEPTION 'the task is already closed' USING CONSTRAINT = 'task_closed';
        ELSIF p_move = 'running' AND v_task.state <> 'open' THEN
            RAISE EXCEPTION 'the task was already started' USING CONSTRAINT = 'task_started';
        ELSIF v_stop AND v_task.stop_seq IS NOT NULL THEN
            RAISE EXCEPTION 'the task was already asked to stop' USING CONSTRAINT = 'stop_asked';
        END IF;
        o_conversation := coalesce(p_conversation, v_task.conversation_id);
        o_responsibility_key := coalesce(p_responsibility_key, v_task.responsibility_key);
        IF p_move = 'running' THEN
            UPDATE task SET state = 'running' WHERE id = p_task;
        ELSIF p_move = 'closed' THEN
            UPDATE task SET state = 'closed', closed_seq = o_seq, closed_at = now() WHERE id = p_task;
        ELSIF v_stop THEN
            UPDATE task SET stop_seq = o_seq WHERE id = p_task;
        END IF;
    ELSIF v_stop THEN
        RAISE EXCEPTION 'say which task to stop' USING CONSTRAINT = 'stop_which_task';
    END IF;

    IF NOT v_stop AND NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = p_actor) THEN
        RAISE EXCEPTION 'the sender is not in that conversation' USING CONSTRAINT = 'sender_not_in_conversation';
    END IF;

    IF cardinality(p_open_ids) > 0 THEN
        IF EXISTS (SELECT 1 FROM unnest(p_open_owners) o
                   WHERE NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = o)) THEN
            RAISE EXCEPTION 'everyone a message is addressed to must be in the conversation' USING CONSTRAINT = 'addressee_not_in_conversation';
        END IF;
        INSERT INTO task (id, organization_id, conversation_id, waiter_id, owner_id, parent_id, responsibility_key, opened_seq)
        SELECT t.id, p_org, o_conversation, p_actor, t.owner, p_task, o_responsibility_key, o_seq
        FROM unnest(p_open_ids, p_open_owners) AS t (id, owner);
    END IF;

    INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, task_id, responsibility_key, idempotency_key, body)
    VALUES (p_org, o_seq, p_kind, o_conversation, p_actor, p_task, o_responsibility_key, p_idempotency_key, p_body)
    RETURNING created_at INTO o_at;

    -- Wake the other switchboard instances, if there are any. The payload is only the org: they read the rows.
    PERFORM pg_notify('sb_event', p_org::text);
END;
$$
