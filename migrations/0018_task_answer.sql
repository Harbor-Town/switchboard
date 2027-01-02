-- runs-with: 0017_only_own_gaps
-- An agent can be set to ask before it does something. Its runner passes what the harness asks on as a `step`, which
-- an app from before this skips, and waits. The answer is a `task.answer` event: who may give it is the server's to
-- check, as with a stop, and the runner reads it from its stream like one.
ALTER TABLE event DROP CONSTRAINT event_kind_check,
    ADD CONSTRAINT event_kind_check CHECK (kind IN ('message', 'task.started', 'step', 'task.stop', 'task.answer', 'actor.changed', 'member.changed'));

-- Store p_actor's answer to what the task's turn asked, in the task's own conversation. It moves nothing: what it is an
-- answer to, and whether that still stands, is the runner's to know. Takes the same lock on the org as `sb_append`.
CREATE FUNCTION sb_answer(p_org uuid, p_actor uuid, p_task uuid, p_body jsonb,
    OUT o_seq bigint, OUT o_at timestamptz, OUT o_conversation uuid)
LANGUAGE plpgsql AS $$
DECLARE
    v_state text;
BEGIN
    UPDATE organization SET last_seq = last_seq + 1 WHERE id = p_org RETURNING last_seq INTO o_seq;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such org' USING CONSTRAINT = 'no_such_org';
    END IF;
    SELECT state, conversation_id INTO v_state, o_conversation FROM task WHERE id = p_task AND organization_id = p_org;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no such task' USING CONSTRAINT = 'no_such_task';
    ELSIF v_state = 'closed' THEN
        RAISE EXCEPTION 'the task is already closed' USING CONSTRAINT = 'task_closed';
    END IF;
    INSERT INTO event (organization_id, seq, kind, conversation_id, actor_id, task_id, body)
    VALUES (p_org, o_seq, 'task.answer', o_conversation, p_actor, p_task, p_body)
    RETURNING created_at INTO o_at;
    PERFORM pg_notify('sb_event', p_org::text);
END;
$$;
