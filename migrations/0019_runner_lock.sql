-- runs-with: 0018_task_answer
-- What a person seals an API key to, so that only this runner can read it. The runner says it each time it opens its
-- stream, and makes another each time it starts. One from before this says none, and is sent no key.
ALTER TABLE runner ADD COLUMN lock text;
