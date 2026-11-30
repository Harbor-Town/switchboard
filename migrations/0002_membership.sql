-- Who is in a conversation can change, and a conversation is read only by those who were in it at the time.
-- This migration also tightens what the tables will hold.

-- A row is one stay in a conversation: from `joined_seq` until `left_seq`, both seqs of the org's log. Whoever a
-- conversation is made with joined at 0, which is "from the start". Being added later writes a row at the seq of the
-- `member.changed` event that says so, and being removed closes the row at the seq of the one that says that. Coming
-- back is another row.
--
-- The one rule for reading: an actor may read an event of a conversation if a stay of theirs covers its seq,
--     joined_seq <= seq AND (left_seq IS NULL OR seq <= left_seq)
-- so someone added sees nothing from before, and someone removed sees up to their own removal and nothing after.
ALTER TABLE conversation_member
    ADD COLUMN joined_seq bigint NOT NULL DEFAULT 0 CHECK (joined_seq >= 0),
    ADD COLUMN left_seq bigint,
    -- The newest seq this member has read up to, so what is unread is the same on every device they use.
    ADD COLUMN last_read_seq bigint NOT NULL DEFAULT 0 CHECK (last_read_seq >= 0),
    ADD CHECK (left_seq > joined_seq),
    DROP CONSTRAINT conversation_member_conversation_id_actor_id_key;
-- An actor is in a conversation once at a time. Every post looks its sender up here.
CREATE UNIQUE INDEX conversation_member_current ON conversation_member (conversation_id, actor_id) WHERE left_seq IS NULL;
-- An actor's stays, for "my conversations" and for the reading rule.
CREATE INDEX conversation_member_actor ON conversation_member (organization_id, actor_id, conversation_id);

--   member.changed  someone was added to a group or removed from it; the body is {"added": id} or {"removed": id}
ALTER TABLE event
    DROP CONSTRAINT event_kind_check,
    ADD CONSTRAINT event_kind_check CHECK (kind IN ('message', 'task.started', 'step', 'task.stop', 'actor.changed', 'member.changed')),
    -- Someone did it, whatever it is.
    ALTER COLUMN actor_id SET NOT NULL,
    ADD CONSTRAINT event_body_object CHECK (jsonb_typeof(body) = 'object'),
    -- What each kind must carry.
    ADD CONSTRAINT event_shape CHECK (CASE kind
        WHEN 'actor.changed' THEN conversation_id IS NULL AND task_id IS NULL
        WHEN 'member.changed' THEN conversation_id IS NOT NULL AND task_id IS NULL
        WHEN 'message' THEN conversation_id IS NOT NULL AND jsonb_typeof(body -> 'text') = 'string'
        ELSE conversation_id IS NOT NULL AND task_id IS NOT NULL
    END),
    ADD CONSTRAINT event_responsibility_key_check CHECK (octet_length(responsibility_key) BETWEEN 1 AND 200),
    ADD CONSTRAINT event_idempotency_key_check CHECK (octet_length(idempotency_key) BETWEEN 1 AND 200);

ALTER TABLE task ADD CONSTRAINT task_responsibility_key_check CHECK (octet_length(responsibility_key) BETWEEN 1 AND 200);

-- Names are shown, so each has something to show and an end. The server checks the same rules first, to say why.
ALTER TABLE organization ADD CONSTRAINT organization_name_check CHECK (btrim(name) <> '' AND char_length(name) <= 100);
ALTER TABLE conversation ADD CONSTRAINT conversation_title_check CHECK (btrim(title) <> '' AND char_length(title) <= 100);
ALTER TABLE runner
    ADD CONSTRAINT runner_name_length CHECK (char_length(name) <= 100),
    -- A runner that holds a stream has been seen.
    ADD CONSTRAINT runner_seen CHECK (stream IS NULL OR last_seen_at IS NOT NULL);
ALTER TABLE actor
    ADD CONSTRAINT actor_name_check CHECK (btrim(name) <> '' AND char_length(name) <= 100),
    ADD CONSTRAINT actor_instructions_check CHECK (octet_length(instructions) <= 262144),
    -- A harness or a model is a short label for a runner to look up, never a command line.
    ADD CONSTRAINT actor_harness_check CHECK (harness ~ '^[A-Za-z0-9_./:@-]{1,100}$'),
    ADD CONSTRAINT actor_model_check CHECK (model ~ '^[A-Za-z0-9_./:@-]{1,100}$');
ALTER TABLE token ADD CONSTRAINT token_label_check CHECK (octet_length(label) <= 100);

-- The write path again, with three changes:
--   * Being in a conversation means being in it now: a stay that has ended neither posts nor is addressed.
--   * Only a new message needs its sender in the conversation. A move on a task (starting it, a step, the reply that
--     closes it) is already allowed by owning the task, so an agent removed mid-turn can still finish or stop.
--   * Arguments that fit nothing are refused by name instead of being stored.
CREATE OR REPLACE FUNCTION sb_append(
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
    IF p_move NOT IN ('running', 'closed', 'stop') THEN
        RAISE EXCEPTION 'unknown move' USING CONSTRAINT = 'unknown_move';
    ELSIF NOT coalesce(CASE p_kind
            WHEN 'message' THEN p_move IS NULL OR (p_move = 'closed' AND p_task IS NOT NULL)
            WHEN 'task.started' THEN p_move = 'running' AND p_task IS NOT NULL
            WHEN 'task.stop' THEN p_move = 'stop'
            WHEN 'step' THEN p_move IS NULL AND p_task IS NOT NULL
        END, false) OR (cardinality(p_open_ids) > 0 AND p_kind <> 'message') THEN
        RAISE EXCEPTION 'that kind of event does not make that move' USING CONSTRAINT = 'kind_does_not_fit';
    ELSIF cardinality(p_open_ids) IS DISTINCT FROM cardinality(p_open_owners) THEN
        RAISE EXCEPTION 'each task opened needs its owner' USING CONSTRAINT = 'open_lists_differ';
    END IF;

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
        ELSIF (p_move IS NOT NULL OR p_kind = 'step') AND p_conversation <> v_task.conversation_id THEN
            -- A message sent from inside a turn may go anywhere its sender is. What happens to the task happens where
            -- the task is.
            RAISE EXCEPTION 'a task moves in its own conversation' USING CONSTRAINT = 'not_the_tasks_conversation';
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

    IF p_kind = 'message' AND p_move IS NULL
       AND NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = p_actor AND left_seq IS NULL) THEN
        RAISE EXCEPTION 'the sender is not in that conversation' USING CONSTRAINT = 'sender_not_in_conversation';
    END IF;

    IF cardinality(p_open_ids) > 0 THEN
        IF EXISTS (SELECT 1 FROM unnest(p_open_owners) o
                   WHERE NOT EXISTS (SELECT 1 FROM conversation_member WHERE conversation_id = o_conversation AND actor_id = o AND left_seq IS NULL)) THEN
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
        FOR v_task IN SELECT * FROM task WHERE organization_id = p_org AND owner_id = p_actor AND conversation_id = p_conversation
                                           AND state <> 'closed' AND stop_seq IS NULL ORDER BY opened_seq LOOP
            UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq INTO v_seq;
            UPDATE task SET stop_seq = v_seq WHERE id = v_task.id;
            INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, task_id, responsibility_key, body)
            VALUES (p_org, v_seq, 'task.stop', p_conversation, p_by, v_task.id, v_task.responsibility_key, '{}');
        END LOOP;
    END IF;

    PERFORM pg_notify('sb_event', p_org::text);
END;
$$
