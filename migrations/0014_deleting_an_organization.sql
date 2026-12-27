-- runs-with: 0013_organization_limits
-- What refers to a task, found by the task. Deleting an org asks this for each of its tasks, and without these each
-- answer reads every event and task the org has.
CREATE INDEX event_task ON event (organization_id, task_id) WHERE task_id IS NOT NULL;
CREATE INDEX task_parent ON task (organization_id, parent_id) WHERE parent_id IS NOT NULL;
