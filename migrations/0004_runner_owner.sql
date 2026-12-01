-- A runner belongs to the person who made it: it runs on their machine, as them. Only its owner puts agents on it,
-- so nobody else in the org can have an agent run with that machine's files and logins. A runner the server's admin
-- made for an org without naming an owner has none: it is the org's own: everyone in the org puts agents
-- on it, and the org's admins remove it.
--
-- A removed runner is gone for good: its tokens are revoked with it, it is listed no more, and no agent can be put
-- on it. The agents it hosted stay in the org, and their owner moves each to another runner.
ALTER TABLE runner
    ADD COLUMN owner_id   uuid,
    ADD COLUMN removed_at timestamptz,
    ADD CONSTRAINT runner_owner FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    -- A runner that was removed holds no stream.
    ADD CONSTRAINT runner_removed_is_away CHECK (removed_at IS NULL OR stream IS NULL);

-- The runners there already were each made for someone's machine before a runner could say whose. Where every agent
-- on one belongs to the same person, it is theirs: they go on putting agents on it, and nobody else starts to. One
-- with no agents, or with agents of several people, stays the org's own.
UPDATE runner r
SET owner_id = one.owner_id
FROM (
    SELECT a.runner_id, (array_agg(DISTINCT a.owner_id))[1] AS owner_id
    FROM actor a
    WHERE a.kind = 'agent' AND a.removed_at IS NULL
    GROUP BY a.runner_id
    HAVING count(DISTINCT a.owner_id) = 1
) one
JOIN actor p ON p.id = one.owner_id AND p.kind = 'person' AND p.removed_at IS NULL
WHERE r.id = one.runner_id;

CREATE INDEX runner_owner ON runner (organization_id, owner_id) WHERE owner_id IS NOT NULL AND removed_at IS NULL;
