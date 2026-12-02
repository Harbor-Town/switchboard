-- Changes from an audit of the schema, column by column.

-- Every table says when a row was made, in a column of the same name.
ALTER TABLE conversation_member ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();
ALTER TABLE task RENAME COLUMN opened_at TO created_at;

-- A task's `owner_id` was who owes the reply, and an actor's `owner_id` is the person an agent belongs to: two things
-- under one name. The one who owes the reply is the task's assignee. (The protocol still calls them the task's owner.)
ALTER TABLE task RENAME COLUMN owner_id TO assignee_id;
ALTER TABLE task RENAME CONSTRAINT task_organization_id_owner_id_fkey TO task_organization_id_assignee_id_fkey;
ALTER TABLE task RENAME CONSTRAINT task_organization_id_opened_seq_owner_id_key TO task_organization_id_opened_seq_assignee_id_key;

-- A removed runner is deleted as far as anyone can tell: it is listed no more and gives its name up. Its row stays
-- only so that what points at it still does. A removed person is another thing, and keeps the name: they are still
-- shown, as removed, beside everything they said, and an invite brings them back.
ALTER TABLE runner RENAME COLUMN removed_at TO deleted_at;
ALTER TABLE runner RENAME CONSTRAINT runner_removed_is_away TO runner_deleted_is_away;
COMMENT ON COLUMN runner.deleted_at IS 'A soft delete: the runner is gone for good and listed no more.';
COMMENT ON COLUMN actor.removed_at IS 'Not a delete: a removed person is still shown, as removed, and can be invited back.';

-- Responsibilities are not built yet, so nothing of theirs is stored. `responsibility_key` was an opaque label on a
-- task and on its events, kept for a service that does not exist. When responsibilities come they will be a table of
-- their own, and a task and its events will point at a row of it by id, as every other link here is made:
--
--   ALTER TABLE task  ADD COLUMN responsibility_id uuid, ADD FOREIGN KEY (organization_id, responsibility_id) REFERENCES responsibility (organization_id, id);
--   ALTER TABLE event ADD COLUMN responsibility_id uuid, ADD FOREIGN KEY (organization_id, responsibility_id) REFERENCES responsibility (organization_id, id);
ALTER TABLE task DROP COLUMN responsibility_key;
ALTER TABLE event DROP COLUMN responsibility_key;

-- `sb_append` and `sb_member` as 0001_init.sql made and describes them, without the responsibility key and with the
-- task's assignee under its new name.
DROP FUNCTION sb_append(uuid, uuid, text, uuid, uuid, text, uuid[], uuid[], text, text, jsonb);
DROP FUNCTION sb_member(uuid, uuid, uuid, uuid, boolean);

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
        RAISE EXCEPTION 'each task opened needs its owner' USING CONSTRAINT = 'open_lists_differ';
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
$$;
