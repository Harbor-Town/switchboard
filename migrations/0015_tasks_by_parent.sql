-- runs-with: 0014_events_by_task
-- And which tasks each task led to.
CREATE INDEX task_parent ON task (organization_id, parent_id) WHERE parent_id IS NOT NULL;
