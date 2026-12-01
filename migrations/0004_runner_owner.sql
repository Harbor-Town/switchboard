-- A runner belongs to the person who made it: it runs on their machine, as them. Only its owner puts agents on it,
-- so nobody else in the org can have an agent run with that machine's files and logins. A runner the server's admin
-- made for an org without naming an owner has none: it is the org's own, and the org's admins put agents on it.
--
-- A removed runner is gone for good: its tokens are revoked with it, it is listed no more, and no agent can be put
-- on it. The agents it hosted stay in the org, and their owner moves each to another runner.
ALTER TABLE runner
    ADD COLUMN owner_id   uuid,
    ADD COLUMN removed_at timestamptz,
    ADD CONSTRAINT runner_owner FOREIGN KEY (organization_id, owner_id) REFERENCES actor (organization_id, id),
    -- A runner that was removed holds no stream.
    ADD CONSTRAINT runner_removed_is_away CHECK (removed_at IS NULL OR stream IS NULL);
CREATE INDEX runner_owner ON runner (organization_id, owner_id) WHERE owner_id IS NOT NULL AND removed_at IS NULL;
