-- runs-with: 0015_tasks_by_parent
-- A narrower pause: `asks_paused_only_own` leaves each person their agents on their own computers, and stops what the
-- org is for beyond that. Under it nobody asks an agent on a shared runner or on a computer the org was given, nobody
-- posts where another person reads, and nobody new gets in. A reply owed still closes its task, and all can be read.
--
-- `asks_paused_hosted` names the runners that are not on their owner's own computer, though they have an owner: one on
-- a computer in the cloud, which only whoever pauses the org knows of.
--
-- Both count only while the org is paused: an instance still serving while this one starts knows neither, and leaves
-- them as they are when it ends a pause.
ALTER TABLE organization
    ADD COLUMN asks_paused_only_own boolean NOT NULL DEFAULT false,
    ADD COLUMN asks_paused_hosted uuid[] NOT NULL DEFAULT '{}';

-- Whose own computer a runner is on: its owner's, if it takes asks from them alone and is not one of `p_hosted`.
CREATE FUNCTION sb_own_computer(p_runner uuid, p_hosted uuid[]) RETURNS uuid
LANGUAGE sql STABLE AS $$
    SELECT owner_id FROM runner WHERE id = p_runner AND NOT open_to_org AND id <> ALL (p_hosted)
$$;

-- As 0003 made it, and `asks_paused_only_own`.
CREATE OR REPLACE FUNCTION sb_append(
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
    v_only_own boolean;
    v_hosted uuid[];
    v_person uuid;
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

    UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org
        RETURNING last_seq, asks_paused_since IS NOT NULL, asks_paused_reason,
            asks_paused_since IS NOT NULL AND asks_paused_only_own, asks_paused_hosted
        INTO o_seq, v_paused, v_reason, v_only_own, v_hosted;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such org' USING CONSTRAINT = 'no_such_org';
    ELSIF v_paused AND NOT v_only_own AND cardinality(p_open_ids) > 0 THEN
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
        ELSIF p_move = 'running' AND v_task.stop_seq IS NOT NULL THEN
            RAISE EXCEPTION 'the task was asked to stop before it started' USING CONSTRAINT = 'stopped_before_start';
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

    IF v_only_own AND p_kind = 'message' AND (p_move IS NULL OR cardinality(p_open_ids) > 0) THEN
        -- Whose it is: the person who says it, or the one whose own computer the agent runs on.
        SELECT CASE WHEN a.kind = 'person' THEN a.id ELSE sb_own_computer(a.runner_id, v_hosted) END
        INTO v_person FROM actor a WHERE a.id = p_actor AND a.organization_id = p_org;
        IF v_person IS NULL
           OR EXISTS (SELECT 1 FROM unnest(p_open_assignees) o JOIN actor a ON a.id = o
                      WHERE sb_own_computer(a.runner_id, v_hosted) IS DISTINCT FROM v_person)
           OR EXISTS (SELECT 1 FROM conversation_member m JOIN actor a ON a.id = m.actor_id
                      WHERE m.conversation_id = o_conversation AND m.left_seq IS NULL
                        AND a.kind = 'person' AND a.id <> v_person) THEN
            RAISE EXCEPTION 'only own computers go on in this org' USING CONSTRAINT = 'only_own', DETAIL = coalesce(v_reason, '');
        END IF;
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

-- As 0013 made it, and `asks_paused_only_own`: nobody is invited or gets in.
CREATE OR REPLACE FUNCTION sb_room(p_org uuid, p_email text, p_joins boolean) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_most integer;
    v_people bigint;
    v_held bigint;
    v_only_own boolean;
    v_reason text;
BEGIN
    SELECT most_people, asks_paused_since IS NOT NULL AND asks_paused_only_own, asks_paused_reason
    INTO v_most, v_only_own, v_reason FROM organization WHERE id = p_org FOR NO KEY UPDATE;
    IF v_only_own THEN
        RAISE EXCEPTION 'only own computers go on in this org' USING CONSTRAINT = 'only_own', DETAIL = coalesce(v_reason, '');
    ELSIF v_most IS NULL THEN
        RETURN;
    ELSIF NOT p_joins AND p_email IS NOT NULL AND (
        EXISTS (SELECT 1 FROM actor WHERE organization_id = p_org AND email = p_email AND removed_at IS NULL)
        OR EXISTS (SELECT 1 FROM allowed_email WHERE organization_id = p_org AND email = p_email)
        OR EXISTS (SELECT 1 FROM invite WHERE organization_id = p_org AND email = p_email
            AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > now())
    ) THEN
        RETURN;
    END IF;
    SELECT o_people, o_held INTO v_people, v_held FROM sb_places(p_org);
    IF p_joins THEN
        v_held := 0;
    END IF;
    IF v_people + v_held >= v_most THEN
        RAISE EXCEPTION 'the org is full' USING CONSTRAINT = 'org_full', DETAIL = v_most::text;
    END IF;
END $$;
