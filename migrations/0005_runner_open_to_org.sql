-- A runner on a person's own machine takes asks only from that person: nobody else opens a task for an agent it
-- hosts, though everyone who could read the agent's work still can. `open_to_org` is the owner saying that anyone
-- in the org may ask its agents after all. It is false unless the owner says otherwise, so the runners people
-- already have are closed from here on.
--
-- It says nothing on a runner with no owner, which is the org's and takes asks from everyone, so it is never true
-- there.
ALTER TABLE runner ADD COLUMN open_to_org boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT runner_open_to_org_has_owner CHECK (NOT open_to_org OR owner_id IS NOT NULL);

-- What the runner an enrolment makes starts with.
ALTER TABLE enrolment ADD COLUMN open_to_org boolean NOT NULL DEFAULT false;
