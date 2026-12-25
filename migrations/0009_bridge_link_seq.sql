-- Where the org's log was when a link was made. A bridge reads what is above it: a place in the one order every
-- event of the org commits in, which the times of two transactions are not.
ALTER TABLE bridge_link ADD COLUMN linked_seq bigint;
ALTER TABLE bridge_link ADD CHECK ((linked_seq IS NULL) = (linked_at IS NULL));
