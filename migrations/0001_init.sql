-- The switchboard's whole schema. One switchboard can hold many organizations, so every row carries organization_id and
-- every link between rows is a composite key that includes it: the database itself refuses a row that crosses orgs.
--
-- Every table has a uuid `id` as its primary key. Whatever else must be one of a kind is a UNIQUE of its own.
--
-- Names are shown, so each has something to show and an end. The server checks the same rules first, to say why.

CREATE TABLE organization (
    id         uuid PRIMARY KEY,
    -- The org's name in an address, such as `acme` in acme.harbor.town: one DNS label.
    slug       text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    name       text NOT NULL CONSTRAINT organization_name_check CHECK (btrim(name) <> '' AND char_length(name) <= 100),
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
--
-- A runner belongs to the person who made it: it runs on their machine, as them. Only its owner puts agents on it,
-- so nobody else in the org can have an agent run with that machine's files and logins. A runner the server's admin
-- made for an org without naming an owner has none: it is the org's own: everyone in the org puts agents on it, and
-- the org's admins remove it.
--
-- A removed runner is gone for good: its tokens are revoked with it, it is listed no more, and no agent can be put
-- on it. The agents it hosted stay in the org, and their owner moves each to another runner. It no longer holds its
-- name either: someone who revokes the runner on their laptop and hosts again gets a new runner called what the old
-- one was.
CREATE TABLE runner (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    name            text NOT NULL CHECK (name <> '') CONSTRAINT runner_name_length CHECK (char_length(name) <= 100),
    -- The person whose machine it is, or NULL for the org's own. Its foreign key is added below, once there are actors.
    owner_id        uuid,
    stream          uuid,
    last_seen_at    timestamptz,
    -- A soft delete: the runner is listed no more and gives its name up. Its row stays only so that what points at it
    -- still does. (A removed person is another thing, and keeps the other name: see actor.removed_at.)
    deleted_at      timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    -- A runner that holds a stream has been seen.
    CONSTRAINT runner_seen CHECK (stream IS NULL OR last_seen_at IS NOT NULL),
    -- A runner that was removed holds no stream.
    CONSTRAINT runner_deleted_is_away CHECK (deleted_at IS NULL OR stream IS NULL)
);
COMMENT ON COLUMN runner.deleted_at IS 'A soft delete: the runner is gone for good and listed no more.';
CREATE UNIQUE INDEX runner_name ON runner (organization_id, name) WHERE deleted_at IS NULL;
CREATE INDEX runner_owner ON runner (organization_id, owner_id) WHERE owner_id IS NOT NULL AND deleted_at IS NULL;

-- People and agents are both actors: either can send, receive, wait on a reply or owe one.
--
-- Who is in an org is part of its log. Every change to an actor is stored as an `actor.changed` event, in the same
-- transaction as the change and under the same lock on the org's row that `sb_append` takes, so it has its place in
-- the one order. The event's actor is whoever made the change, and its body is the actor as the directory shows it.
-- It belongs to no conversation. The change is also announced on `sb_directory`, so every instance drops the directory it
-- was keeping. The server writes these; see `logged` in db.rs.
--
-- None of a person's account changes how a request is trusted: that is still a bearer token. An email is how a person
-- is found again when they sign in with a proof of who they are (an ID token from the issuer this server is set to
-- trust, or an invite's one-time code), and the answer to signing in is a token like any other.
CREATE TABLE actor (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    kind            text NOT NULL CHECK (kind IN ('person', 'agent')),
    -- 1 to 32 of a-z, 0-9, `_` and `-`, starting with a letter or a digit.
    handle          text NOT NULL CHECK (handle ~ '^[a-z0-9][a-z0-9_-]{0,31}$'),
    name            text NOT NULL CONSTRAINT actor_name_check CHECK (btrim(name) <> '' AND char_length(name) <= 100),
    -- An agent has both and a person has neither: the person it belongs to and the runner that hosts it.
    owner_id        uuid,
    runner_id       uuid,
    -- The open build's start-up text for an agent. The closed fingerprint service replaces this with rendered layers.
    instructions    text NOT NULL DEFAULT '' CONSTRAINT actor_instructions_check CHECK (octet_length(instructions) <= 262144),
    -- For an agent: the harness and the model it runs on. NULL leaves the choice to its runner. Each is a short label
    -- for a runner to look up, never a command line.
    harness         text CONSTRAINT actor_harness_check CHECK (harness ~ '^[A-Za-z0-9_./:@-]{1,100}$'),
    model           text CONSTRAINT actor_model_check CHECK (model ~ '^[A-Za-z0-9_./:@-]{1,100}$'),
    -- Lower case, and one person per email in an org. Only a person has one, and need not: someone the server's admin
    -- made by handle alone signs in with the token they were handed.
    email           text CONSTRAINT actor_email_check CHECK (email = lower(email) AND email ~ '^[^@[:space:]]+@[^@[:space:]]+$' AND char_length(email) <= 254),
    -- What a person may do to the org itself: an `admin` invites and removes people and sees everyone's tokens; a
    -- `member` does not. An agent has no role.
    role            text CONSTRAINT actor_role_check CHECK (role IN ('admin', 'member')),
    -- A removed person is kept, since what they said is still in the log under their id, but no token of theirs works
    -- and none can be made. An invite to their email brings them back. This is not a delete: they are still shown, as
    -- removed, beside everything they said.
    removed_at      timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    UNIQUE (organization_id, handle),
    FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, runner_id) REFERENCES runner (organization_id, id),
    CHECK ((kind = 'agent') = (owner_id IS NOT NULL)),
    CHECK ((kind = 'agent') = (runner_id IS NOT NULL)),
    CHECK (kind = 'agent' OR (instructions = '' AND harness IS NULL AND model IS NULL)),
    CONSTRAINT actor_person_role CHECK ((kind = 'person') = (role IS NOT NULL)),
    CONSTRAINT actor_person_only CHECK (kind = 'person' OR (email IS NULL AND removed_at IS NULL))
);
CREATE UNIQUE INDEX actor_email ON actor (organization_id, email) WHERE email IS NOT NULL;

COMMENT ON COLUMN actor.removed_at IS 'Not a delete: a removed person is still shown, as removed, and can be invited back.';
ALTER TABLE runner ADD CONSTRAINT runner_owner FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id);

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
    label           text NOT NULL DEFAULT '' CONSTRAINT token_label_check CHECK (octet_length(label) <= 100),
    -- The last six characters of the secret, so its holder can tell which token a row is: "the one ending a1b2c3".
    -- The hash is still what signs anyone in: six of the secret's 64 hex characters leave 232 random bits unknown.
    -- NULL for a token made before this was kept.
    last_six        text CONSTRAINT token_last_six_check CHECK (last_six ~ '^[0-9a-f]{6}$'),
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
    -- A group has a title, written as a handle is: 1 to 80 of a-z, 0-9, _ and -, starting with a letter or a digit, so
    -- no capitals and no spaces. A direct message has none: it is shown by who is in it.
    title           text CONSTRAINT conversation_title_check CHECK (title ~ '^[a-z0-9][a-z0-9_-]{0,79}$'),
    -- For a direct message: the two actors, the smaller id first, so the same pair always finds the same conversation.
    -- They are the same actor in someone's conversation with themself.
    dm_low_id       uuid,
    dm_high_id      uuid,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, id),
    UNIQUE (organization_id, dm_low_id, dm_high_id),
    -- No two groups in an org share a title. A direct message's is NULL, and NULLs are never the same.
    CONSTRAINT conversation_group_title UNIQUE (organization_id, title),
    FOREIGN KEY (organization_id, dm_low_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, dm_high_id) REFERENCES actor (organization_id, id),
    CHECK ((kind = 'group') = (title IS NOT NULL)),
    CHECK ((kind = 'dm') = (dm_low_id IS NOT NULL)),
    CHECK ((kind = 'dm') = (dm_high_id IS NOT NULL)),
    CHECK (dm_low_id <= dm_high_id)
);

-- Who is in a conversation can change, and a conversation is read only by those who were in it at the time.
--
-- A row is one stay in a conversation: from `joined_seq` until `left_seq`, both seqs of the org's log. Whoever a
-- conversation is made with joined at 0, which is "from the start". Being added later writes a row at the seq of the
-- `member.changed` event that says so, and being removed closes the row at the seq of the one that says that. Coming
-- back is another row.
--
-- The one rule for reading: an actor may read an event of a conversation if a stay of theirs covers its seq,
--     joined_seq <= seq AND (left_seq IS NULL OR seq <= left_seq)
-- so someone added sees nothing from before, and someone removed sees up to their own removal and nothing after.
CREATE TABLE conversation_member (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL,
    conversation_id       uuid NOT NULL,
    actor_id        uuid NOT NULL,
    joined_seq      bigint NOT NULL DEFAULT 0 CHECK (joined_seq >= 0),
    left_seq        bigint,
    -- The newest seq this member has read up to, so what is unread is the same on every device they use.
    last_read_seq   bigint NOT NULL DEFAULT 0 CHECK (last_read_seq >= 0),
    -- When the row was written. joined_seq, not this, decides who reads what.
    created_at      timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id),
    CHECK (left_seq > joined_seq)
);
-- An actor is in a conversation once at a time. Every post looks its sender up here.
CREATE UNIQUE INDEX conversation_member_current ON conversation_member (conversation_id, actor_id) WHERE left_seq IS NULL;
-- An actor's stays, for "my conversations" and for the reading rule.
CREATE INDEX conversation_member_actor ON conversation_member (organization_id, actor_id, conversation_id);

-- A task is "waiter is waiting on assignee for a reply to this message". It is the only mutable row on the hot path.
--
-- opened_seq, closed_seq and stop_seq are the seqs of events of this org. They are not foreign keys: `sb_append` is
-- the only thing that writes them, and it writes the task and its event together.
CREATE TABLE task (
    id              uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organization (id),
    conversation_id       uuid NOT NULL,
    -- Who sent the message and is waiting, and who was addressed and owes the reply. (Not `owner_id`: that is
    -- the person an agent belongs to.)
    waiter_id       uuid NOT NULL,
    assignee_id     uuid NOT NULL,
    -- The task whose turn sent the message that opened this one: agent A asking agent B for help.
    parent_id       uuid,
    -- Responsibilities are not built yet, so nothing of theirs is stored. When they come they will be a table of their
    -- own, and a task and its events will point at a row of it by id, as every other link here is made:
    --   responsibility_id uuid, FOREIGN KEY (organization_id, responsibility_id) REFERENCES responsibility (organization_id, id)
    state           text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'running', 'closed')),
    opened_seq      bigint NOT NULL,
    closed_seq      bigint,
    -- Anyone in the org can ask a task that is not closed to stop. Asking is a `task.stop` event and its seq is kept
    -- here. It is a request, not a state: the task stays open or running until its assignee closes it, which a runner
    -- does as soon as it sees the request. A runner that was away finds stop_seq set in its inbox.
    stop_seq        bigint,
    created_at      timestamptz NOT NULL DEFAULT now(),
    closed_at       timestamptz,
    UNIQUE (organization_id, id),
    -- One message opens at most one task for each actor it addresses.
    UNIQUE (organization_id, opened_seq, assignee_id),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, waiter_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, assignee_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, parent_id) REFERENCES task (organization_id, id),
    CHECK ((state = 'closed') = (closed_seq IS NOT NULL)),
    CHECK ((closed_seq IS NULL) = (closed_at IS NULL)),
    CHECK (closed_seq > opened_seq),
    CHECK (stop_seq > opened_seq)
);
-- An agent's inbox: its tasks that are not closed, oldest first.
CREATE INDEX task_inbox ON task (organization_id, assignee_id, opened_seq) WHERE state <> 'closed';

-- The log. Everything a client is ever pushed is one row here, and (organization_id, seq) is the only order there is.
--   message         someone said something in a conversation; may open tasks, may close one
--   task.started    the assignee's harness began the turn
--   step            one step of a turn (a tool call, a plan, a thought); never the tool's full output
--   task.stop       someone asked the task's assignee to stop the turn
--   actor.changed   an actor was made or changed; the body is the actor as the directory shows it
--   member.changed  someone was added to a group or removed from it; the body is {"added": id} or {"removed": id}
CREATE TABLE event (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    organization_id uuid NOT NULL REFERENCES organization (id),
    seq             bigint NOT NULL CHECK (seq > 0),
    kind            text NOT NULL CONSTRAINT event_kind_check CHECK (kind IN ('message', 'task.started', 'step', 'task.stop', 'actor.changed', 'member.changed')),
    conversation_id       uuid,
    -- Someone did it, whatever it is.
    actor_id        uuid NOT NULL,
    task_id         uuid,
    -- Stored and handed back, never interpreted: the closed responsibilities service keys its rows with it.
    -- A key the sender makes up for one post and sends again with every retry of it, so a retry after a lost reply
    -- does not post twice. It means something only to that sender.
    idempotency_key text CONSTRAINT event_idempotency_key_check CHECK (octet_length(idempotency_key) BETWEEN 1 AND 200),
    body            jsonb NOT NULL CONSTRAINT event_body_object CHECK (jsonb_typeof(body) = 'object'),
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, seq),
    FOREIGN KEY (organization_id, conversation_id) REFERENCES conversation (organization_id, id),
    FOREIGN KEY (organization_id, actor_id) REFERENCES actor (organization_id, id),
    FOREIGN KEY (organization_id, task_id) REFERENCES task (organization_id, id),
    -- What each kind must carry.
    CONSTRAINT event_shape CHECK (CASE kind
        WHEN 'actor.changed' THEN conversation_id IS NULL AND task_id IS NULL
        WHEN 'member.changed' THEN conversation_id IS NOT NULL AND task_id IS NULL
        WHEN 'message' THEN conversation_id IS NOT NULL AND jsonb_typeof(body -> 'text') = 'string'
        ELSE conversation_id IS NOT NULL AND task_id IS NOT NULL
    END)
);
CREATE UNIQUE INDEX event_idempotency_key ON event (organization_id, actor_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX event_conversation ON event (organization_id, conversation_id, seq);

-- The one write path for the log. Every event the switchboard stores goes through this function, in one round trip
-- (`actor.changed` is the exception: the server writes it with the actor, under the same lock, and `member.changed`
-- is written by `sb_member` below).
--
-- The first statement after the arguments are checked bumps the org's counter and so takes the org row's lock.
-- Everything after it runs with that lock held, which gives two guarantees:
--   * Events commit in seq order. A reader that asks for "everything after N" can never be skipped past an event
--     that was numbered earlier but committed later.
--   * The checks below see every earlier post to this org, so a task cannot be started, closed or stopped twice.
-- A failed check raises, which undoes the bump with everything else. The reason is named in the error's constraint
-- field, which the server reads into `Refusal` (db.rs); the message is only for the log.
--
-- Being in a conversation means being in it now: a stay that has ended neither posts nor is addressed. Only a new
-- message needs its sender in the conversation. A move on a task (starting it, a step, the reply that closes it) is
-- already allowed by being its assignee, so an agent removed mid-turn can still finish or stop. Arguments that fit
-- nothing are refused by name instead of being stored.
--
--   p_task   the task this event belongs to. For a message sent from inside a turn it is that turn's task, and any
--            tasks the message opens record it as their parent.
--   p_move   NULL, 'running' (the assignee's harness started the turn), 'closed' (this message is the reply owed) or
--            'stop' (the sender asks the task's assignee to stop; the sender need not be the assignee or in the conversation, and
--            a task is asked once).
--   p_conversation NULL means "the task's conversation", which is where a reply always goes.
CREATE FUNCTION sb_append(
    p_org uuid, p_actor uuid, p_kind text, p_conversation uuid, p_task uuid, p_move text,
    p_open_ids uuid[], p_open_assignees uuid[],
    p_idempotency_key text, p_body jsonb,
    OUT o_seq bigint, OUT o_at timestamptz, OUT o_conversation uuid)
LANGUAGE plpgsql AS $$
DECLARE
    v_task task;
    v_stop boolean := p_move IS NOT DISTINCT FROM 'stop';
    v_paused boolean;
    v_reason text;
BEGIN
    IF p_move NOT IN ('running', 'closed', 'stop') THEN
        RAISE EXCEPTION 'unknown move' USING CONSTRAINT = 'unknown_move';
    ELSIF NOT coalesce(CASE p_kind
            WHEN 'message' THEN p_move IS NULL OR (p_move = 'closed' AND p_task IS NOT NULL)
            WHEN 'task.started' THEN p_move = 'running' AND p_task IS NOT NULL
            WHEN 'task.stop' THEN p_move = 'stop'
            WHEN 'step' THEN p_move IS NULL AND p_task IS NOT NULL
        END, false) OR (cardinality(p_open_ids) > 0 AND p_kind <> 'message') THEN
        RAISE EXCEPTION 'that kind of event does not make that move' USING CONSTRAINT = 'kind_does_not_fit';
    ELSIF cardinality(p_open_ids) IS DISTINCT FROM cardinality(p_open_assignees) THEN
        RAISE EXCEPTION 'each task opened needs its assignee' USING CONSTRAINT = 'open_lists_differ';
    END IF;

    UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq, asks_paused_since IS NOT NULL, asks_paused_reason INTO o_seq, v_paused, v_reason;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such org' USING CONSTRAINT = 'no_such_org';
    ELSIF v_paused AND cardinality(p_open_ids) > 0 THEN
        RAISE EXCEPTION 'asking agents is paused in this org' USING CONSTRAINT = 'asks_paused', DETAIL = coalesce(v_reason, '');
    END IF;
    o_conversation := p_conversation;

    IF p_task IS NOT NULL THEN
        SELECT * INTO v_task FROM task WHERE id = p_task AND organization_id = p_org;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'no such task' USING CONSTRAINT = 'no_such_task';
        ELSIF NOT v_stop AND v_task.assignee_id <> p_actor THEN
            RAISE EXCEPTION 'only the task''s assignee can act on it' USING CONSTRAINT = 'not_the_assignee';
        ELSIF v_task.state = 'closed' THEN
            RAISE EXCEPTION 'the task is already closed' USING CONSTRAINT = 'task_closed';
        ELSIF p_move = 'running' AND v_task.state <> 'open' THEN
            RAISE EXCEPTION 'the task was already started' USING CONSTRAINT = 'task_started';
        ELSIF v_stop AND v_task.stop_seq IS NOT NULL THEN
            RAISE EXCEPTION 'the task was already asked to stop' USING CONSTRAINT = 'stop_asked';
        ELSIF (p_move IS NOT NULL OR p_kind = 'step') AND p_conversation <> v_task.conversation_id THEN
            -- A message sent from inside a turn may go anywhere its sender is. What happens to the task happens where
            -- the task is.
            RAISE EXCEPTION 'a task moves in its own conversation' USING CONSTRAINT = 'not_the_tasks_conversation';
        END IF;
        o_conversation := coalesce(p_conversation, v_task.conversation_id);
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

    IF p_kind = 'message' AND p_move IS NULL
       AND NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = p_actor AND left_seq IS NULL) THEN
        RAISE EXCEPTION 'the sender is not in that conversation' USING CONSTRAINT = 'sender_not_in_conversation';
    END IF;

    IF cardinality(p_open_ids) > 0 THEN
        IF EXISTS (SELECT 1 FROM unnest(p_open_assignees) o
                   WHERE NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = o AND left_seq IS NULL)) THEN
            RAISE EXCEPTION 'everyone a message is addressed to must be in the conversation' USING CONSTRAINT = 'addressee_not_in_conversation';
        END IF;
        INSERT INTO task (id, organization_id, conversation_id, waiter_id, assignee_id, parent_id, opened_seq)
        SELECT t.id, p_org, o_conversation, p_actor, t.assignee, p_task, o_seq
        FROM unnest(p_open_ids, p_open_assignees) AS t (id, assignee);
    END IF;

    INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, task_id, idempotency_key, body)
    VALUES (p_org, o_seq, p_kind, o_conversation, p_actor, p_task, p_idempotency_key, p_body)
    RETURNING created_at INTO o_at;

    -- Wake the other switchboard instances, if there are any. The payload is only the org: they read the rows.
    PERFORM pg_notify('sb_event', p_org::text);
END;
$$;

-- Add someone to a group, or remove someone from it. `p_by` must be in the group now; they may remove themself.
--
-- It takes the org row's lock first, as `sb_append` does, so the change has its place in the org's one order: its seq
-- is where the stay begins or ends, and the `member.changed` event at that seq is how everyone hears of it.
--
-- Removing an agent also asks each turn it owes in that group to stop, one `task.stop` after the change. The agent
-- can still close those tasks: see `sb_append`.
CREATE FUNCTION sb_member(
    p_org uuid, p_by uuid, p_conversation uuid, p_actor uuid, p_add boolean,
    OUT o_seq bigint, OUT o_at timestamptz)
LANGUAGE plpgsql AS $$
DECLARE
    v_kind text;
    v_task task;
    v_seq bigint;
BEGIN
    UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq INTO o_seq;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such org' USING CONSTRAINT = 'no_such_org';
    END IF;
    SELECT kind INTO v_kind FROM conversation WHERE id = p_conversation AND organization_id = p_org;
    -- Someone who is not in a conversation is told nothing about it, not even that it is there.
    IF NOT FOUND OR NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = p_conversation AND actor_id = p_by AND left_seq IS NULL) THEN
        RAISE EXCEPTION 'no such conversation' USING CONSTRAINT = 'no_such_conversation';
    ELSIF v_kind <> 'group' THEN
        RAISE EXCEPTION 'a direct conversation is its two members' USING CONSTRAINT = 'not_a_group';
    END IF;

    IF p_add THEN
        IF EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = p_conversation AND actor_id = p_actor AND left_seq IS NULL) THEN
            RAISE EXCEPTION 'already in the conversation' USING CONSTRAINT = 'already_a_member';
        END IF;
        -- Nothing from before the stay can be read, so nothing from before it is unread.
        INSERT INTO conversation_member (organization_id, conversation_id, actor_id, joined_seq, last_read_seq)
        VALUES (p_org, p_conversation, p_actor, o_seq, o_seq);
    ELSE
        UPDATE conversation_member SET left_seq = o_seq WHERE conversation_id = p_conversation AND actor_id = p_actor AND left_seq IS NULL;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'not in the conversation' USING CONSTRAINT = 'not_a_member';
        END IF;
    END IF;

    INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, body)
    VALUES (p_org, o_seq, 'member.changed', p_conversation, p_by, jsonb_build_object(CASE WHEN p_add THEN 'added' ELSE 'removed' END, p_actor))
    RETURNING created_at INTO o_at;

    IF NOT p_add THEN
        FOR v_task IN SELECT * FROM task WHERE organization_id = p_org AND assignee_id = p_actor AND conversation_id = p_conversation
                                           AND state <> 'closed' AND stop_seq IS NULL ORDER BY opened_seq LOOP
            UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq INTO v_seq;
            UPDATE task SET stop_seq = v_seq WHERE id = v_task.id;
            INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, task_id, body)
            VALUES (p_org, v_seq, 'task.stop', p_conversation, p_by, v_task.id, '{}');
        END LOOP;
    END IF;

    PERFORM pg_notify('sb_event', p_org::text);
END;
$$
