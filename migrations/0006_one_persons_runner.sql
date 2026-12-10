-- A runner is one person's and takes asks from them alone, so one that its owner had opened to the org is closed, and
-- a code that would have made an open one makes a closed one. The switchboard no longer opens a runner or makes one
-- with no owner; the columns stay for the day one runner serves several people.
--
-- A runner with no owner that an org already has is left as it is, since nobody here can say whose it should be: it
-- still takes asks from everyone in its org until an admin removes it.
UPDATE runner SET open_to_org = false WHERE open_to_org;
UPDATE enrolment SET open_to_org = false WHERE open_to_org;
