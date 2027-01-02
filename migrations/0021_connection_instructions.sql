-- runs-with: 0020_connections
-- A module can also ask for the instructions of the agents it is on for: who each is and what it is for.
ALTER TABLE connection DROP CONSTRAINT connection_asks_check;
ALTER TABLE connection ADD CONSTRAINT connection_asks_check
    CHECK (asks <@ ARRAY['speak', 'read', 'instructions', 'rest']);
