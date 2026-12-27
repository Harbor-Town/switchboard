-- runs-with: 0013_organization_limits
-- Deleting an org asks of each of its tasks which events are about it, and without this each answer reads every event
-- the org has. Alone in its migration, as is the next: a post locks both tables, and an instance still serving while
-- this one starts would wait for one as this waits for the other.
CREATE INDEX event_task ON event (organization_id, task_id) WHERE task_id IS NOT NULL;
