-- A runner is opened to the org again: its owner says that anyone in the org may ask the agents it hosts
-- (`open_to_org`, which 0006 closed everywhere). What a person signs in to on their own computer, such as a Claude
-- plan, is theirs alone to use, so an open runner starts a harness on an API key and never on such a sign-in.
--
-- The switchboard cannot see what a harness is started with. `keys_only` is the runner saying, each time it opens
-- its stream, that it keeps to that rule. An open runner that has not said so, one never yet connected or one older
-- than the rule, still takes asks from its owner alone. It is false until a runner says otherwise, so the runners
-- people already have say nothing until they are updated and connect again.
ALTER TABLE runner ADD COLUMN keys_only boolean NOT NULL DEFAULT false;
