-- A removed runner no longer holds its name. Someone who revokes the runner on their laptop and hosts again gets a
-- new runner called what the old one was, and the old one, which is listed no more, does not stand in the way.
ALTER TABLE runner DROP CONSTRAINT runner_organization_id_name_key;
CREATE UNIQUE INDEX runner_name ON runner (organization_id, name) WHERE removed_at IS NULL;
