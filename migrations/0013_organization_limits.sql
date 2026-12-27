-- runs-with: 0012_telemetry
-- Two limits on an org, set through the admin API and NULL unless somebody did. Who sets them, and why, is not the
-- switchboard's to know, as with `asks_paused_since`.
--
-- `most_people` is how many people it has room for. An open invite holds a place, and so does an email that may join.
-- An org that has more when it is set keeps them all, and nobody new gets in until there is room.
--
-- `ends_at` is when it closes: from then on nobody signs in to it, and no token of it works, a person's or a
-- runner's. Nothing is deleted or revoked, so it is all there again if the time is moved or taken away.
ALTER TABLE organization
    ADD COLUMN most_people integer CHECK (most_people BETWEEN 1 AND 1000000),
    ADD COLUMN ends_at timestamptz;

-- How many places are taken in an org: its people, and the emails that nobody has joined with yet.
CREATE FUNCTION sb_places(p_org uuid, OUT o_people bigint, OUT o_held bigint)
LANGUAGE sql STABLE AS $$
    WITH here AS (
        SELECT email FROM actor WHERE organization_id = p_org AND kind = 'person' AND removed_at IS NULL
    ), waiting AS (
        SELECT email FROM invite
        WHERE organization_id = p_org AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > now()
        UNION
        SELECT email FROM allowed_email WHERE organization_id = p_org
    )
    SELECT (SELECT count(*) FROM here),
           (SELECT count(*) FROM waiting w WHERE NOT EXISTS (SELECT 1 FROM here h WHERE h.email = w.email))
$$;

-- Refuse, with `org_full`, if the org has no room for one more. Call it in the transaction that adds them, before
-- anything is written: it locks the org's row, so two at once take turns. `p_email` is whose the place would be, if
-- it has one: an email that has a place already takes no other. `p_joins` is for someone a place was held for, who
-- now comes to take it: only people count then, so one who was invited is not kept out by the others who were.
CREATE FUNCTION sb_room(p_org uuid, p_email text, p_joins boolean) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_most integer;
    v_people bigint;
    v_held bigint;
BEGIN
    SELECT most_people INTO v_most FROM organization WHERE id = p_org FOR NO KEY UPDATE;
    IF v_most IS NULL THEN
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
