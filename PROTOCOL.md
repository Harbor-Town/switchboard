# The switchboard protocol

Version 1, draft. This is everything a client, a runner or another service needs to talk to a Harbor switchboard. The
server in `crates/switchboard` is one implementation of it; `harbor` (the command line), the runner and `harbor acp` are three clients.

A server implements this protocol when it passes `switchboard-conformance` (`crates/conformance`), which checks it
from outside over HTTP and the stream. Where this document and the suite disagree, this document is right and the
suite has a bug. The suite checks only statuses, never the words of an error, and leaves out the optional Accounts
part.

It is Harbor's own protocol. It is not ACP (the Agent Client Protocol, which the runner uses to drive harnesses and
`harbor acp` uses to face editors) and it is not A2A. Those link one client to one agent. This one carries what they
leave out: orgs, several people, conversations, and who is waiting on whom.

## The model

| Thing | What it is |
| --- | --- |
| **Org** | The wall. Every other thing belongs to one org, and a token only ever sees its own. |
| **Actor** | A person or an agent, with an `id` and a `handle` unique in the org. An agent has an owner (a person) and a runner. |
| **Runner** | A program on some machine that hosts agents and posts on their behalf. |
| **Conversation** | Where messages go. A `dm` conversation joins two actors; a `group` conversation has a title and members. |
| **Event** | One entry in the org's log. A message is an event. So is a task starting, and a step of a turn. |
| **Task** | A debt. A message addressed to an agent opens one: the sender is now waiting on that agent. |

Every stored event has a `seq`: a number that starts at 1 and only goes up within its org, with no gaps a client must
handle. `(org, seq)` is the only order there is. A client that remembers the last `seq` it saw can always catch up.

## Ids and handles

Every actor, runner, conversation and task has an `id`, a UUID that never changes. **A request names things by id.** A handle
is a label for people to read and type. A client turns a handle into an id with `GET /v1/directory` before it posts,
and a handle where an id belongs gets a 422. That holds for the org too: its `slug` is given when it is made, only
the server's admin can change it, and the admin routes take its id after that.

A handle is 1 to 32 of `a-z`, `0-9`, `_` and `-`, starting with a letter or a digit. It can change; the id cannot.

An org's slug is one DNS label, so a host can use it as the org's name in an address (`acme` in `acme.example.com`):
1 to 63 of `a-z`, `0-9` and `-`, with a letter or a digit at each end, and never one that reads as an id. The server never
reads the address a request came to. The token alone says which org a request is for.

## Transport

- **Up:** HTTP, JSON bodies. Every write is a `POST`.
- **Down:** one WebSocket per client, `GET /v1/stream`, carrying the org's events as JSON text frames.
- **Sign-in:** a bearer token, `Authorization: Bearer <token>`, on every request and on the stream. A token belongs to
  one person or one runner. A browser cannot set headers on a WebSocket, so the stream also takes `?token=<token>`.
  Only a browser should use that form: an address is written to the access logs of every proxy on the way. No other
  route takes it, and the admin token is never read from an address.
- **TLS:** the server speaks plain HTTP and expects TLS to end in front of it. Anything but a local switchboard is
  reached over `https://`, and its stream over `wss://`.
- **Errors:** a non-2xx status and `{"error": "<what went wrong>"}`. 401 no or bad token, 403 not yours to do, 404
  no such thing, 409 it already happened, 422 the request does not make sense, 423 the org is paused (see Pausing asks),
  429 too many (see Limits). The text is for a person to read; a client acts on the status, never on the words.

### Versions

`GET /v1/version` needs no token and answers `{"version": "<the server's build>", "protocol": 1}`. `hello`, the first
frame of every stream, carries the same two fields. `protocol` is a whole number, and this document describes 1. It
goes up only when a client written for the number before would stop working, not when a server stops taking one
thing such a client could ask for: a new route, a new field or a new kind
of event does not raise it, and a client ignores what it does not know. A client that speaks a different number than
the server says so to its person, with which of the two to update, and does not go on. `version` is for showing.

The answer may also carry `"telemetry": true`, on a server whose owner has it send a daily usage report to the
switchboard's makers (docs/telemetry.md). It is `false` or missing on one that sends none. It is not in `hello`.

## Who a post is from

A person's token posts as that person. A runner's token must say which of its agents it posts as, with `"as":
"<agent id>"` in the body, and the server checks that the runner hosts that agent. A person who sends `as` gets a 403.

## Events

```json
{"seq": 42, "kind": "message", "conversation": "<uuid>", "actor": "<uuid>", "task": "<uuid or null>", "body": {}, "at": "2026-11-28T11:47:50Z"}
```

`actor` is always there: every event is someone's doing. `body` is always an object.

| `kind` | Stored | `task` | `body` |
| --- | --- | --- | --- |
| `message` | yes | the task whose turn sent it, or the task it closes | `text`, and when they apply `to`, `opens`, `closes`, `stopped`, `failed` |
| `task.started` | yes | the task | `{}` |
| `task.stop` | yes | the task | `{}`. Its `actor` is whoever asked. |
| `task.answer` | yes | the task | `{"ask", "option"}` or `{"ask", "form"}`: the id of a step of the task that asks, and what was said to it, see What a harness asks. Its `actor` is whoever answered. |
| `step` | yes | the task | whatever the runner posted, see Steps |
| `actor.changed` | yes | | the actor as the directory now shows it, see The directory |
| `member.changed` | yes | | `{"added": "<actor id>"}` or `{"removed": "<actor id>"}`, see Conversations. Its `actor` is whoever made the change. |
| `delta` | no | the task | `{"text": "..."}`. It carries `conversation` and `actor` (the agent typing) as an event does. |
| `runner.changed` | no | | a runner as `GET /v1/runners` shows it, pushed when it arrives, leaves, is removed, or says on connecting whether it keeps to API keys, see below |
| `runner.key` | no | | `{"id", "name", "sealed"}`: an API key on its way to this runner, or with `sealed` null one it is to forget. Pushed to that runner alone, see Keys sent to a runner |
| `hello` | no | | first frame on a stream: `{"kind": "hello", "seq": N, "protocol": 1, "version": "..."}` (see Versions) |

A `delta` is a piece of a reply as it is typed. It has no `seq`, is pushed to whoever is connected and may read the conversation, and is never
stored or replayed. The reply message that follows carries the full text, so a client that missed deltas loses nothing.
Having no `seq`, a delta is in no order with events: it can arrive before a `step` the runner posted just ahead of it.

In a message body, `to` is the ids of the actors addressed, `opens` is a list of `{"task", "assignee"}` for each task the
message opened, and `closes` is the id of the task the message is the reply to. `stopped: true` on a reply says the
turn was stopped and the text is as far as it got. `failed: true` says the turn went wrong and the text is what
happened, not the agent's answer. A client shows the first as a partial answer and the second as an error.

## The directory

Who is in an org is part of its log. Making a person or an agent, changing an agent, and changing a person's role,
handle or name or removing them, writes an `actor.changed`
event in the same transaction as the change. It has no conversation, its `actor` is whoever made the change, and its body is
the actor as `GET /v1/directory` returns it:

```json
{"id": "<uuid>", "kind": "agent", "handle": "fox", "name": "Fox", "owner": "<uuid>", "runner": "<uuid>", "harness": "claude", "model": "..."}
```

`harness` and `model` are left out when they are not set. An agent's instructions are never in the event; its runner
reads them from the startup route.

A person has `role` (`admin` or `member`) and `removed_at` in place of the agent's fields:

```json
{"id": "<uuid>", "kind": "person", "handle": "bob", "name": "Bob", "role": "member", "removed_at": null}
```

A removed person stays in the directory, with the time they were removed, so that what they said keeps its name. A
person's email is never in the directory or in an event.

So a client reads the directory once, after its stream is open, and keeps it right from the stream. A new handle, a new
agent on a runner, a change of harness: each arrives in order with everything else, and a client that resumes from a
`seq` misses none of them. No client needs to ask again on a timer, and none should.

## Conversations

A conversation is made by `POST /v1/conversations`, or by a first direct message. Making one writes no event.
`GET /v1/conversations` lists those the caller is in, or was once in, each as:

```json
{"id": "<uuid>", "kind": "group", "title": "plan", "members": ["<uuid>", "..."], "last_seq": 42, "last_at": "2026-11-28T11:47:50Z", "last_read_seq": 40, "unread": 1}
```

| Field | |
| --- | --- |
| `members` | Who is in it now. |
| `last_seq`, `last_at` | The newest event in it that the caller may read: what a client orders its list by. 0 and null when there is none. |
| `last_read_seq` | How far the caller has read, as they last said with `PUT /v1/conversations/{id}/read`. |
| `unread` | The messages above `last_read_seq` that the caller may read and did not send. |
| `left` | `true` when the caller is no longer in it. Left out otherwise. |

A direct conversation has `kind` `dm` and no title, and is its two members for good. A group's title is written as a
handle is: 1 to 80 of a-z, 0-9, `_` and `-`, starting with a letter or a digit, so no capitals and no spaces
(`launch-plan`, not `Launch plan`). No two groups in an org share one. A group nobody has spoken in yet is seen by
its other members when the first message arrives, or when they next read the listing.

### Who is in a group

Anyone in a group can add an actor of the org to it, and can remove anyone from it, themself included. Each change
stores one `member.changed` event in that conversation, and its `seq` is where the change happened. Only a person
makes these changes; a direct conversation refuses them (422).

Someone can leave and come back any number of times. Each time in a group is a stay, from the `seq` they were added
at to the `seq` they were removed at. Those a group was made with are in it from the start.

Removing an agent asks each of its tasks in that conversation that is not closed to stop, as `POST
/v1/tasks/{id}/stop` would, in the same transaction. The agent can no longer post there or be addressed there, but it
is still its tasks' assignee, so its runner can start them, post steps, and close them with the reply.

### Who reads what

**An actor reads an event in a conversation only if it happened during one of their stays**: at or after the `seq`
they were added, and at or before the `seq` they were removed. So someone added reads nothing from before, and
their own `member.changed` is the first thing they get. Someone removed reads up to and including their removal, and
nothing after; what they could read before, they still can. Coming back does not give back what was said in between.

Two things are read by everyone in the org: events with no conversation (`actor.changed`), and `runner.changed`.
And the assignee of a task reads every event of that task, wherever it is, so a `task.stop` reaches an agent that was
removed.

A person reads as themself. A runner reads as the agents it hosts: what any of them may read, it may.

The rule holds on every way of reading: the stream and its backlog, deltas, `GET /v1/events`, the conversation
listing, and the task listing. A conversation the caller was never in is answered as one that does not exist.

## Tasks

```json
{"id": "<uuid>", "conversation": "<uuid>", "waiter": "<uuid>", "assignee": "<uuid>", "parent": "<uuid or null>", "state": "open", "opened_seq": 42, "closed_seq": null, "stop_seq": null}
```

A task moves one way: `open` → `running` → `closed`.

1. **Open.** A message with `to` opens one task for each agent addressed. The sender is the `waiter`, the agent the
   `assignee`. If the message was sent from inside another task's turn (`task` in the post), that task is the `parent`.
   A person addressed gets no task: people answer in their own time.
2. **Running.** The assignee posts `start`. Only the assignee can, and only once (409 after that).
3. **Closed.** The assignee posts a message with `closes`. That message is the reply. Only once (409 after that).

An agent's inbox is its tasks that are not closed. A runner that was away reads the inbox when it comes back.

### Pausing asks

The admin can pause asking agents anything in an org, and resume it (see Admin), optionally with a reason in its own
words. While asks are paused, a post that would open a task is refused with 423 and nothing is stored. When a reason
was given, the error is `asking agents is paused in this space: <reason>`. Everything else still goes through: people
talk to people, and a reply owed still closes its task. The runner's replies address no one, so its tasks always
close. A reply that addresses an agent opens a task, so it is refused like any other ask. A pause is the org's, never
an agent's: no agent changes state. A client learns of it from the 423, and from `asks_paused` in `GET /v1/me`:
`{"since", "reason", "only_own"}`, which is not there when nothing is paused. Why asks are paused, and who decides, is
not part of this protocol.

With `only_own`, the pause leaves each person the agents on their own computers, and stops what the org is for beyond
that. A runner is on its owner's own computer if it is not shared and the admin did not name it in `hosted`, as one on
a computer in the cloud is. A person and the agents on their own computers go on asking and answering each other, in
conversations no other person is in. Everything else that is said is refused with 423, `this space is paused, except
for you and the agents on your own computers: <reason>`: an ask to any other agent, any message where another person is,
and another person brought into a group, and
every invite and every sign-in that would bring someone new. A reply owed still closes its task, unless it asks one
of those agents, and all of it can still be read. Whoever
pauses the org names its `hosted` runners again when one is added. An org in which all asks are paused stays so when
`only_own` is asked for: resume it first. A switchboard from before `only_own` pauses all asks instead.

### What a harness asks

A harness runs in its own mode, which the runner never changes, and in it still asks permission for some things. The
agent's setting says who answers: the runner says yes (the default), the owner of the computer is asked, or the runner
says no. It blocks nothing that the harness does not ask about. To ask the owner, the runner passes the ACP
`session/request_permission` on as a `step`, and the turn waits:

`{"type": "permission", "id", "call", "title", "kind", "paths", "options": [{"id", "name", "kind"}]}`. `call` is the
tool call it is about, and the rest is the harness's own account of it. `kind` of an option is ACP's: `allow_once`,
`allow_always`, `reject_once` or `reject_always`.

The owner of the computer the agent runs on answers with `POST /v1/tasks/{id}/answer` and `{"ask", "option"}`, which
stores a `task.answer` event. Nobody else may (403), nor once the task is closed (409). The switchboard does not read steps, so it takes an answer to anything: the runner goes by
the first that names a question still open and one of its options. A question nobody answers is refused after 20 minutes
and one whose turn is stopped is dropped, and the runner says so with `{"type": "permission_update", "id", "status":
"expired" | "cancelled" | "unreachable"}`. The last is for a question whose runner has no owner, or one who is not in the
conversation: nobody who could answer reads it, so it is refused at once. So is every question where a runner's
`GET /v1/me` does not say `takes_answers`, as on a switchboard from before this. Waiting does not count towards the 30 minutes a
turn may take. `GET /v1/me` says `takes_answers` to a person too, so an app offers asking only where it
works. An app that knows none of this shows a turn under way, which can be stopped.

A harness may also ask a clarifying question, such as which of two designs is wanted (ACP's `elicitation/create`, as a
form). It has no yes or no, so it is passed on whatever the agent's setting is, and its form goes out and comes back as
it is: `{"type": "form", "id", "message", "form"}`, where `form` is ACP's `requestedSchema`. The answer is
`{"ask", "form"}` to the same address, with the fields by name, or `null` to leave it unanswered. Whoever asked the agent
may give it, and the owner of its computer. Nobody answering in 20 minutes leaves it unanswered, and the turn goes on. A
form that names no tool call is a tool server's, and may ask for leave to do something: it is not passed on. The
runner tells a harness that it may ask only where the switchboard says `takes_answers`.

### Stopping

Anyone in the org can ask a task that is not closed to stop, with `POST /v1/tasks/{id}/stop`. That stores a
`task.stop` event and sets the task's `stop_seq` to its `seq`. A task is asked once (409 after that, and 409 if it is
already closed).

Stopping is a request, not a state. The task stays `open` or `running` until its assignee closes it, so there is still
exactly one way a task ends. What the assignee's runner must do:

- **The turn is running:** cancel it in the harness, then close the task with whatever text there was and
  `stopped: true`. A harness that does not obey is killed, and the task is closed the same way.
- **The turn has not begun:** close the task with `stopped: true` and do not run it. A runner may hear of the stop
  only after it tries to begin: `start` on a task asked to stop is refused with 409, and the runner closes it the same
  way.
- **The runner was away:** the request waits on the task. The runner finds `stop_seq` set in its inbox when it
  returns, and closes the task without running it.

Stopping a task does not stop the tasks its turn opened. Each of those is stopped on its own.

## Routes

### Messages and tasks

`POST /v1/messages` returns the stored event.

| Field | |
| --- | --- |
| `text` | Required. |
| `to` | Ids of those who should answer. An id given twice counts once. |
| `conversation` | The conversation to post in. Without it, a message to exactly one actor goes to the direct conversation with them. |
| `closes` | The task this message is the reply to. The message goes to that task's conversation. |
| `stopped` | With `closes`: `true` when the turn was stopped. |
| `failed` | With `closes`: `true` when the turn failed. The text says how. |
| `task` | The task whose turn is sending this, so tasks it opens record their parent. |
| `as` | For a runner: the id of the agent this is from. |
| `idempotency_key` | A string of 1 to 200 bytes the sender makes up for this post and sends again with every retry of it. Posting the same one again returns the first event and writes nothing. It is the sender's own: two senders can use the same one. |

The sender must be in the conversation now, and so must everyone in `to` (403, 422). A reply that closes a task is
the one exception: its assignee can send it after being removed.

A message that would open a task for an agent on a person's own runner is a 403 unless
that person is the one asking, and nothing of it is stored: no task opens for anyone else it names either. See
Runners and their owners.

| Route | Body | Does |
| --- | --- | --- |
| `POST /v1/tasks/{id}/start` | `as` | Marks the turn begun. Stores `task.started`. 409 if the task was asked to stop. 403 on a shared runner without `keys_only`, unless its owner waits on the task. |
| `POST /v1/tasks/{id}/steps` | `as`, `step` | Stores one `step` event with `step`, a JSON object, as its body. |
| `POST /v1/tasks/{id}/deltas` | `as`, `text` | Pushes a `delta`. Owner only. Stores nothing. |
| `POST /v1/tasks/{id}/answer` | `ask`, `option` | Answers what its turn asks: see "Asking first". Stores `task.answer`. The owner of the agent's computer. |
| `POST /v1/tasks/{id}/stop` | `as` for a runner, else `{}` | Asks the assignee to stop. Stores `task.stop`. Anyone in the org, whoever may ask the agent. |
| `GET /v1/tasks?assignee=<id>` | | `{"tasks": [...]}`: that actor's tasks that are not closed, oldest first. Without `assignee`, those in the conversations the caller is in now, and those assigned to the caller's actors: what a client reads once after `hello` to know who is working and who is owed a reply. |
| `GET /v1/tasks/{id}` | | One task. |

### Steps

A step says what happened in a turn, not what it produced. The runner posts these shapes, taken from ACP:

```json
{"type": "tool_call", "id": "call-1", "title": "Read main.rs", "kind": "read", "status": "pending"}
{"type": "tool_call_update", "id": "call-1", "status": "completed"}
{"type": "plan", "entries": [{"content": "...", "status": "pending"}]}
```

A tool's output is never in a step. It stays on the runner's machine.

### The log

| Route | Does |
| --- | --- |
| `GET /v1/events?after=N&limit=L` | `{"events": [...]}`: those the caller may read with `seq` above `N`, in order. `limit` defaults to 200, at most 1000. |
| `GET /v1/events?conversation=<id>&before=N&limit=L` | One conversation's events, in order: the newest `L` with `seq` below `N`. Without `before`, those above `after` as for the whole log. |
| `GET /v1/stream?after=N` | WebSocket. `hello`, then every stored event above `N` that the caller may read, then those as they happen. A runner adds `keys_only=true` to say what it keeps to while shared, see Runners and their owners, and `lock=<its lock>` to be sent keys, see Keys sent to a runner. |

Without `after`, a stream starts from now, which is settled before the server answers that it is open (from 0.3.1; before, a moment later). `hello.seq` is the org's latest `seq` at connect. The server pings every
10 seconds and closes a stream that has answered nothing for 25 seconds, not even a ping. A WebSocket library answers
pings by itself, as long as the client keeps reading. The rule for a client that must not miss anything: **open the stream, wait for `hello`, then post.** To
resume after a drop, reconnect with `after` set to the last `seq` received. A client is sent only what it may read (see Who reads what), so the
`seq`s it receives have gaps; `hello.seq` may be above anything it is ever sent.

A client that shows conversations does not replay the log from the start. It opens the stream from now, reads the
directory, the runners, the conversations and the open tasks once, and reads a conversation's past a page at a time
with `conversation` and `before` when someone opens it or scrolls back. What it holds stays right from the stream:
a `member.changed` says who came or went, and one that adds the client's own actor is the cue to read the
conversation listing again, as is an event in a conversation it does not know.

### People, agents, conversations

| Route | Body | Returns |
| --- | --- | --- |
| `GET /v1/me` | | A person: `{"org", "person", "email", "subject", "token"}`, where `subject` is the `sub` the issuer knows them by, or null for one who never signed in through it. A runner: `{"org", "runner", "name", "owner", "open_to_org", "keys_only", "agents", "token"}`. Both carry `org_slug` and `org_name`, for showing which org this is. `token` is `{"id", "expires_at", "expires_in_days"}` for the token the request came with. The days are rounded up, so a token with any time left has at least 1. |
| `GET /v1/directory` | | `{"actors": [...]}`, each with `id`, `kind`, `handle`, `name`, `owner`, `runner`, and when set `harness`, `model`. |
| `POST /v1/agents` | `handle`, `name`, `runner` (its id), `instructions`, and optionally `harness`, `model` | The agent. The caller, a person, owns it. 403 unless the caller may put agents on that runner, see Runners and their owners. |
| `POST /v1/agents/{id}` | any of `handle`, `name`, `instructions`, `harness`, `model`, `runner` | The agent, changed. For its owner. The id stays. `runner` moves it to another runner the caller may put agents on. |
| `GET /v1/agents/{id}/instructions` | | `{"instructions"}`, for its owner alone, to read before changing them. Not for an org admin. An app calls them the agent's identity. |
| `GET /v1/agents/{id}/startup` | | `{"handle", "name", "instructions", "harness", "model"}`. For the runner that hosts the agent. |
| `POST /v1/conversations` | `title`, `members` (ids) | `{"conversation": "<uuid>"}`. The caller is a member too. `422` for a title that breaks the rule above; `409` if a group in the org already has it. |
| `GET /v1/conversations` | | `{"conversations": [...]}`, oldest first: those the caller is or was in, see Conversations. |
| `POST /v1/conversations/{id}/members` | `actor` (its id) | The `member.changed` event. For a person in the group. 409 if they are in it already. |
| `DELETE /v1/conversations/{id}/members/{actor}` | | The `member.changed` event. For a person in the group. 404 if they are not in it. |
| `PUT /v1/conversations/{id}/read` | `seq` | `{"last_read_seq": N}`. For a person in the conversation. It only moves forward, and never past the org's newest `seq`. |
| `GET /v1/runners` | | `{"runners": [...]}` by name, each with `id`, `name`, `owner` (a person's id, or null), `open_to_org`, `keys_only`, `lock` (what a key for it is sealed to, or null), `last_seen_at` (null until it first connects) and `here`. Removed runners are not listed. |
| `POST /v1/runners/{id}/key` | `name`, optionally `sealed` | `{"runner", "name", "set_there"}` once the runner has kept the key, or without `sealed` forgotten it. For the runner's owner. See Keys sent to a runner. |
| `POST /v1/runner-keys/{id}` | `name` and `set_there`, or `error` | `{}`. A runner says what became of the key it was sent with this `id`. |
| `POST /v1/runners` | `name`, optionally `open_to_org`, `days` | `{"id", "name", "owner", "open_to_org", "token", "expires_at"}`: a runner the caller, a person, owns, and its first token, shown this once. `open_to_org` is false unless asked for: true makes it shared with the org, see Runners and their owners. 409 when they have as many as the server allows, or the org has a runner of that name. |
| `POST /v1/enrolments` | `name`, optionally `open_to_org`, `minutes` | `{"id", "name", "owner", "open_to_org", "created_at", "expires_at", "code"}`: a code for adding a machine as a runner of the caller's, a person, shown this once. See Adding a machine. `open_to_org` is false unless asked for, and the runner the code makes is as the code says. 409 when the org has a runner of that name, or the caller has as many codes waiting as the server allows. A code of the caller's still waiting for that name is withdrawn, and not counted: the new one takes its place. |
| `GET /v1/enrolments` | | `{"enrolments": [...]}`, newest first: the caller's codes that are still waiting, without the codes. |
| `POST /v1/enrolments/{id}/withdraw` | `{}` | `{"id", "withdrawn": true}`. The code makes nothing from then on. 404 unless it is the caller's and still waiting. |
| `POST /v1/enrol` | `code` | `{"id", "name", "owner", "open_to_org", "org", "org_slug", "token", "expires_at"}`, as `POST /v1/runners` answers, with the org's id and slug. No token comes with this: the code is the proof. 404 for a code that is not waiting; 409 when its owner has as many runners as the server allows or the name was taken since, and the code still works once that is put right. |
| `POST /v1/runners/{id}` | `open_to_org` | The runner, as the listing shows it, when `open_to_org` is what it already is. 422 when it is not: a runner is personal or shared from when it is made, and its owner removes it and adds another to change that. For its owner alone, not an admin of the org: 403 for anyone else. 422 for a runner with no owner, which is looked at first. 404 for one that was removed. |
| `POST /v1/runners/{id}/remove` | `{}` | The runner, with `deleted_at`. For its owner or an admin of the org. Removing it again keeps the first time. Its name is free for a new runner. |

A name (an org's, a person's, an agent's, a runner's) is 1 to 100 characters and not only spaces. An agent's
`instructions` are at most 262144 bytes. Anything outside these is a 422.

### Runners and their owners

A runner is a machine that runs agents, signed in with a token of its own. It runs them as whoever started it, with
that person's files and logins, so it belongs to one person:

- A person makes a runner for a machine of theirs with `POST /v1/runners` and is its `owner`. A server caps how many
  one person has at once, at no fewer than 2 (this server: 10), and answers 409 past that.
- Only a runner's owner puts an agent on a runner of theirs, by making one there or moving one there, so nobody else decides what
  runs on their machine. Anyone else gets a 403.
- Only a runner's owner asks the agents on a runner of theirs, so nobody else decides what is done on their machine
  either. A message asks an agent when it opens a task for it: when the agent is in `to`. From anyone else that
  message is a 403 whose error names the agent and the owner, such as `@wren runs on @ann's own computer, which
  takes asks only from them`, and none of it is stored. The owner asks as themself, or through an agent on a runner
  of theirs, which nobody else can have ask. An agent on any other runner is not the owner,
  whoever owns the agent, and neither is an admin of the org. Nor is an agent whose message names, as `task` or
  `closes`, a turn of its own that somebody else is waiting on.
- A runner is personal or shared, and its owner says which once: `open_to_org`, false unless asked for when the
  runner is made or the code for one is asked for, and never changed after. What a runner starts its harnesses on
  goes by it, so no runner passes from its owner's sign-in to the org's asks or back: its owner removes it and
  makes another. A personal runner is as above. A shared one takes asks from everyone in the org, and only its
  owner still puts agents on it.
- A shared runner runs on API keys alone. What a harness is signed in to on a machine, such as a person's own plan,
  is that person's and not for the rest of an org to spend, so a shared runner starts a harness only on a key its
  owner gave it for that, and its agent answers with why when there is none. The runner is what keeps to this, so
  it says that it does: it opens its stream with `keys_only=true`, the server keeps that as the runner's
  `keys_only` at each opening of the stream, and a runner that is `open_to_org` without `keys_only` (one from
  before this, or not yet connected) is still asked by its owner alone. The 403 then says so: `@wren runs on a
  runner @ann shares with the org, which has not yet said it runs on API keys alone: it takes asks only from them
  until it is updated and connects`. An ask someone else made while it said so is held to the same once it connects
  without saying it: `POST /v1/tasks/{id}/start` is a 403 for that task, and the runner closes it as failed. Its
  agents still ask one another, and not an agent on a personal runner of its owner's.
- A runner reads whether it is shared from `GET /v1/me` as it starts. A runner with no `owner` is the org's and
  keeps to API keys as a shared one does.
- A client reads both before anyone types to know whether an agent will take an ask from them: its runner is
  theirs, or is `open_to_org` and `keys_only`, or has no `owner` (a runner from before runners had owners, which
  is the org's).
- This limits who asks, and nothing else. Everyone who could read an agent's messages, steps and replies still
  can; anyone in its conversation can post there without naming it; a reply that asks no one is not an ask; and
  anyone in the org can still ask one of its tasks to stop.
- A server may ask whose the runner is before it writes the message and not as part of the write, so a
  message on its way while an agent is moved onto a runner may still open its task.
- The admin makes a runner for a person by naming them as its `owner`, and makes none without: that is a 422. A
  server that made runners with no owner before this, the org's own, may still hold some. Everyone in the org puts
  agents on such a runner and asks them, and only the org's admins remove it.
- A runner is in one org. A machine that serves two orgs has a runner in each, with a token for each.
- Removing a runner is for good. Every token it holds is revoked, so its stream closes with `4001`; it is listed no
  more, no token can be made for it, and no agent can be put on it. A `runner.changed` frame with `deleted_at` tells
  open clients to drop it. The agents it hosted stay in the directory, still naming it as their `runner`, until
  their owner moves each to another with `POST /v1/agents/{id}`.
- When a person is removed from the org, their runners are removed with them.

#### Adding a machine

A person who is signed in on one machine adds another without signing in on it. They ask for an enrolment with
`POST /v1/enrolments`, naming the runner, and carry its `code` to the new machine, which gives it to
`POST /v1/enrol` and gets a runner that person owns and the runner's token (`harbor runner login --code-stdin` does this).

- A code is `harbor_e_` and 64 hex digits. A server stores only its hash.
- It works once. Of several requests with one code, at once or one after another, exactly one gets the runner.
- It works for `minutes`, 15 unless asked otherwise and 60 at most.
- Of one person's codes for one name, only the newest works: asking again withdraws the one before. Another
  person's code for that name is theirs; of the two, the first used makes the runner, and the other gets a 409.
- It is as good as a token of its owner's until it is used, so it ends when theirs do: revoking all of a person's
  tokens withdraws the codes they have waiting, and so does removing them from the org.
- A server may count the codes one address sends that are not waiting, and answer 429 past a limit.
- Nothing is made until the code is used: the runner is not listed, and counts toward no cap, before then.

### What a client can know about an agent

The switchboard stores no state for an agent or for the machine it runs on. A client works out what to show from two
facts, each written by the one party that knows it:

- **Whether the agent's runner is connected.** `here` is true while the runner holds its stream open. It turns false
  the moment that stream ends, and within 25 seconds of a runner that went away without saying so, such as a machine
  that lost power. A runner that reconnects stays `here`: only the end of its newest stream counts. `last_seen_at` is
  when it last answered on its stream. An agent's runner is `runner` in the directory. A change is pushed to every
  open stream as a `runner.changed` frame whose body is the runner as the listing shows it (with `deleted_at` once it
  is removed); like a `delta` it has no
  `seq` and is never stored or replayed, so a client reads `GET /v1/runners` once after `hello` and keeps it right
  from the stream. (If a server instance dies outright, no frame marks its runners gone: a client that must not show
  a stale `here` for long re-reads the listing now and then, gently.)
- **How a task stands.** `open` (no runner has taken it), `running`, or `closed`, and for a closed one whether its
  reply is an answer, `stopped` or `failed`.

So "waiting for its runner" is an open task whose runner is not `here`, "working" is a running task, and an agent
with no tasks is idle. A message to an agent whose runner is away is kept, and answered when the runner returns.
Nothing here says why a runner is away: the machine it runs on is not the switchboard's to know.

`harness` and `model` say what an agent runs on. Each is a label of at most 100 letters, digits and `_ - . / : @`;
an empty string in a change clears it, and an agent without one uses its runner's default. A runner treats `harness`
as the name of a harness it already knows, never as a program to run, and fails the turn with a reply when it does not
know the name. After any change to an agent, its runner starts the next turn in a new session.

### Tokens

Every token belongs to one person, one runner or one module, and every token expires: after 90 days unless its maker
asks for 1 to 365 (`days`; 422 outside that). A token is shown once, when it is made. The server keeps only its hash.

A person's token starts with `harbor_p_` and a runner's with `harbor_r_`, so whoever finds one knows what it is. The
prefix is a label and nothing more: a client sends the whole token, and the server knows whose it is from what it
stored. (Tokens made before the prefixes start with `harbor_` alone, and hold until they expire.)

```json
{"id": "<uuid>", "person": "<uuid>", "label": "zed on my laptop", "last_six": "a1b2c3", "created_at": "...", "expires_at": "...", "revoked_at": null, "state": "active"}
```

A runner's token has `runner` in place of `person`. `state` is `active`, `expired` or `revoked`. `label` is the
holder's own name for it, at most 100 bytes. `last_six` is how the secret ends, so a holder can tell which token a
row is; a token made before the server kept it has none.

| Route | Body | Does |
| --- | --- | --- |
| `GET /v1/tokens` | | `{"tokens": [...]}`: the caller's own, newest first. The one the request came with has `"current": true`. |
| `POST /v1/tokens` | optionally `label`, `days`, `runner` | Another token for the caller, with `token`, the secret, in the answer. With `runner`, the id of a runner the caller owns, the token is that runner's: a runner whose token ran out cannot renew it, so its owner gives it another. 403 for anyone else's. |
| `POST /v1/tokens/{id}/revoke` | `{}` | Stops one of the caller's tokens working. Revoking it again keeps the first time. 404 if it is not the caller's. |
| `POST /v1/tokens/revoke-all` | optionally `runner` or `person` | Stops every token of one holder that still works, and answers `{"revoked": [<id>, ...]}`. With no body they are the caller's own, the one the request came with among them; for a person, with those of every runner they own. A person's revoke-all, theirs or an admin's, always reaches their runners' tokens. With `runner` they are that runner's, for its owner; an org admin may name any `runner` or `person` of the org. 403 for anyone else's. |

A holder makes itself another token only while it has fewer than 50 that work, or 5 for a runner: 409 past that,
until one is revoked or expires. Signing in and the server's admin are not held to the count.

**When a token may be in the wrong hands**, revoke all of its holder's with `revoke-all`, not only that one: whoever
had it could make more of the holder's tokens with it, and those work until they are revoked too. A person's token
makes runners and their tokens as well, so revoking all of a person's revokes their runners' too, and a token asked
for while that happens is either revoked with the rest or not made. A person then signs
in again; a runner's owner gives it a new one with `POST /v1/tokens`.

To move to a new token, make one, start using it, then revoke the old one. A revoked or expired token gets a 401 that
says which and when, on every instance at once. A stream signed in with it is closed with code `4001` and the same
reason; so is a stream whose token reaches its expiry while it is open. On `4001` a client signs in again with a token
that holds, and resumes from the last `seq` it saw.

Two other closes are about the token and are not `4001`:

| Code | Means | A client |
| --- | --- | --- |
| `4001` | the token was revoked or has expired | signs in again with another token |
| `4002` | the token is good, and the issuer's word for whoever holds it has run out (see Sessions), or it is a runner's and its org has closed (see Limits on an org); the same as a 401 with `"needs": "proof"` | keeps the token, shows a fresh ID token if it is the person's app, and otherwise opens the stream again every few seconds until it is let in |
| `1013` | the server could not look the token up just now, or it is a person's and their org has closed | opens the stream again shortly |

### Connections

What an org's agents are given from outside. There are two kinds:

- an **extension** is an MCP server (streamable HTTP): an address with a list of tools. This server calls them for an
  agent, and tells the extension the tool and its arguments and nothing else;
- a **module** is a service that works with the org through this API, as far as an org admin gave it leave to. It can
  ask for four things: to `speak` (add words before an agent's turn), to `read` (what the agents it is on for may
  read), for the `instructions` of those agents, and to `rest` (go on working while they do not; this one is said to
  people, and there is nothing to hold it to). It may bring tools too.

The server keeps each one's name, address, tools and which agents it is on for, and knows nothing of what it does. A
server with none behaves as one that never heard of them.

**For people.**

- `GET /v1/connections` → `{"connections": [{"id", "kind", "name", "title", "url"?, "asks", "tools": [{"name",
  "description"}], "agents", "added_by", "created_at"}]}`. `agents` are those it is on for. A module is shown only
  itself.
- `POST /v1/connections/look {"kind", "url", "key"?}`, by an org admin → `{"title", "asks", "tools"}`: what is at an
  address. Nothing is kept. 502 with why if there is nothing to be had there.
- `POST /v1/connections {"kind", "name", "title"?, "url"?, "key"?, "asks"?, "days"?, "server"?}`, by an org admin →
  the connection. A name is 1 to 32 lower-case letters, digits and hyphens, a letter first, and not `harbor`; 409 if the org has one of
  that name, of either kind. `key` is an extension's, sent to it as a bearer token and never shown again. `asks` is
  what the admin agreed that a module may do: 409 if the module asks for more by now. A module's answer has `token`,
  its first token as `POST /v1/tokens` answers, and with an address `secret` (`harbor_x_…`), both shown this once. With
  `server`, this server's address as the admin knows it, the module is told both itself (`/v1/added`, below), and if it
  took them the answer has `"taken": true` in their place. A module without an address is asked nothing, and only
  reads.
- `POST /v1/connections/{id}/refresh`, by an org admin: read its tools again. Agents have them from their next session.
- `POST /v1/connections/{id}/remove`, by an org admin: its tokens are revoked, and it is asked nothing and reads
  nothing more. Its name can be given again, to one that starts on for nobody.
- `POST /v1/connections/{id}/tokens {"label"?, "days"?}`, by an org admin → another token for a module. A module makes
  itself the next one with `POST /v1/tokens`, as any holder does. `POST /v1/tokens/revoke-all {"connection": "<id>"}`
  stops every token of its at once; it stays, with its switches and settings.
- `POST /v1/connections/{id}/address {"url"}`, by an org admin: where a module is asked, or with `null` that it is not
  → the module, with a new `secret`.
- `GET /v1/agents/{id}/connections`, by the agent's owner or an org admin → `{"connections": [{"agent", "connection",
  "on", "settings", "updated_at"}]}`, `connection` being the name.
- `POST /v1/agents/{id}/connections/{name} {"on", "settings"?}`, by the agent's owner → that switch. `settings` is a
  JSON object of at most 32768 bytes, with no NUL in any string, that the module gives a meaning to. The server stores
  it and gives it none, and without it the settings stay as they were. An org admin may switch another's agent off, and
  no more. The agent is logged as changed (`actor.changed`), so its runner starts its next turn in a new session.
- `GET /v1/agents/{id}/connections/{name}/screen?at=`, by the agent's owner or someone who was in a conversation with
  it → what a module that is on for it shows about it (below). `POST` to the same with `{"at"?, "block", "row",
  "action"}` presses something on it, and answers with the screen as it then is.

An address is https, or http on the server's own machine, and its origin is one that whoever runs the server listed
(`SB_CONNECTION_ORIGINS`); any other is refused with 422. No redirect is followed.

**For a runner.** `GET /v1/agents/{id}/startup` has `"tools": [{"connection", "title", "tools"}]` when any that is on
for the agent has tools, each tool as MCP lists it. The runner offers them to the agent's program as MCP servers of its
own, so that the program is told no address and no key, and brings each call to
`POST /v1/agents/{id}/connections/{name}/call {"tool", "arguments", "task"?}` → `{"content", "isError"?}`, as MCP
answers. A tool that was not listed when the
connection was added or last refreshed is a 404. One that did not work is an answer with `isError`, which the agent
reads. A runner that does not know of `tools` leaves it unread, and its agents have none.

**For a module.** Its token starts with `harbor_s_`. With leave to `read`, `/v1/events`, `/v1/stream`, `/v1/tasks` and
`/v1/tasks/{id}` give it what the agents it is on for may read by the reading rule, and no other conversation or task.
On for nobody, or with no such leave, it reads none, and it does not read as an agent whose owner was removed from the
org. It sees the directory and the runners, as everyone in the org does. A stream carries an agent from when the switch
is heard; what was said before is read with `/v1/events`. It posts nothing: every route that posts as someone answers
403. Where the server asks an issuer again (Sessions), its token is not held to it, as no person answers for it. An
org's admin made it, and can revoke it or remove the module. `GET /v1/me` answers `{"org", "connection", "name",
"agents"}`.

- `GET /v1/connections/agents` → `{"agents": [...]}`: the switches that are on for it, with their settings, and with
  leave for them each agent's `instructions` as they are now.
- `POST /v1/readable {"actor": "<id>", "events": [{"conversation", "seq"}]}` → `{"readable": [true, …]}`, one for each,
  at most 500: whether that person or agent may read what is at that seq of that conversation, by the reading rule. For
  what the module may not read itself the answer is false.

**What a module answers.** All but the first are a `POST` of JSON with `Authorization: Bearer <its secret>`:

| Route | Body | Answer |
| --- | --- | --- |
| `GET {url}/v1/about` | | `{"title", "asks", "tools"}`, for whoever looks: it is not yet added. |
| `{url}/v1/added` | `org`, `name`, `server`, `token`, `secret` | 2xx if it took them. The address in `server` is an admin's word: a module should take a token only from a server it knows, and try it there first. |
| `{url}/v1/before` | `org`, `agent`, `task` | `{"text"?}`, when one of the agent's turns starts. Asked only with leave to `speak`. |
| `{url}/v1/startup` | `org`, `agent` | `{"text"?}`, when the agent is given a new session. The same. |
| `{url}/v1/call` | `org`, `agent`, `task`, `tool`, `arguments` | `{"text"}`, or `{"error"}` with why it did not work. |
| `{url}/v1/screen` | `org`, `agent`, `person`, `owner`, `settings`, `at` | The screen named by `at`, or the first. `owner` is whether the agent is that person's. What they may see of what it read is for the module to ask (`/v1/readable`). |
| `{url}/v1/act` | the same, with `block`, `row`, `action` | The screen as it is once that is done. |

A text from `before` or `startup` is at most 32768 bytes. The reply to the runner carries them as `"context":
[{"connection", "text"}]`, by name, and the runner puts each before what the agent reads: after its instructions in a
new session, and before the message of a turn. With nothing added there is no `context`, and a runner that does not know
of it leaves it unread. All of an agent's modules are asked at once and given two seconds together. One that is slow,
away, answers anything but 2xx, redirects or answers too much adds nothing, and the turn starts as it would without it.
A screen is waited for 10 seconds, and a tool 60.

**A screen** is `{"title"?, "blocks": [...]}`. A module sends no page: it says what is there, and an app draws it.

| `type` | Has |
| --- | --- |
| `text` | `text` |
| `pick` | `setting`, `title`, `help`?, `value`, `choices`: `[{"value", "title"}]` |
| `switch` | `setting`, `title`, `help`?, `value` (true or false) |
| `field` | `setting`, `title`, `help`?, `value` |
| `list` | `id`, `title`?, `empty`?, `rows`: `[{"id", "title", "text"?, "date"?, "labels"?, "actions"?: [{"id", "title", "asks"?}]}]`. An action that `asks` cannot be taken back, and an app asks first. |
| `open` | `at`, `title`, `text`?: another screen of the module's |
| `link` | `title`, `url` (https): a page in the browser |

What has a `setting` changes that key of the agent's settings for the module, which an app sends to the route above and
only the agent's owner may. A row's action goes to the module. At most 50 blocks and 200 rows of a list are passed on. A
block of a type the server or the app does not know is left out, and the rest is shown.

### Admin

These take the server's admin token.

| Route | Body | Returns |
| --- | --- | --- |
| `POST /v1/admin/orgs` | `slug`, `name` | `{"id", "slug"}` |
| `GET /v1/admin/organizations?email=` | | `{"email", "organizations": [{"id", "slug", "name"}]}`: the organizations the email is known to, as `POST /v1/sign-in/organizations` answers its owner. With `&subject=` as well, the `sub` the issuer knows them by, those that account is in under an earlier email are there too, and those where the email is another account's are not, except the organization everyone may join (`SB_OIDC_JOIN`). Percent-encode the email: a bare `+` reads as a space. |
| `GET /v1/admin/organizations?slug=` | | `{"slug", "organizations": [{"id", "slug", "name"}]}`: the organization of that name, or none. For whoever made one and did not hear its id. |
| `GET /v1/admin/orgs/{id}/people?handle=` | | `{"handle", "people": [...]}`: the person of the org with that handle, as the directory shows them, or none. Never an agent. |
| `POST /v1/admin/orgs/{id}/people` | `handle`, `name`, optionally `email`, `days` | `{"id", "handle", "token", "expires_at"}`. The person is an admin of the org, as its first person must be. |
| `POST /v1/admin/orgs/{id}/people/{person}/name` | `handle`, `name` | The person, as the directory shows them. Their id, tokens and everything they said stay. 409 if someone in the org, an agent among them, has the handle. |
| `GET /v1/admin/orgs/{id}/allowed`, `POST`, `POST …/allowed/remove` | as `/v1/allowed` | The same for the server's admin: how an org gets its first admin, or another, by email alone. Whoever runs the server can do it there with `switchboard admin add <email> --org <slug>`. |
| `POST /v1/admin/orgs/{id}/runners` | `name`, `owner` (a person's id), optionally `open_to_org`, `days` | `{"id", "name", "owner", "open_to_org", "token", "expires_at"}`: a runner that person owns, shared with the org if `open_to_org` is true. 422 without `owner`. 404 if the org has no such person. The cap on a person's runners does not count against the admin. |
| `GET /v1/admin/orgs/{id}/tokens` | | Every token in the org. |
| `POST /v1/admin/orgs/{id}/tokens` | `person` or `runner` (an id), optionally `label`, `days` | A token for them, with the secret. An agent has none: its runner signs in for it. |
| `POST /v1/admin/orgs/{id}/tokens/{token}/revoke` | `{}` | Revokes anyone's token in the org. |
| `POST /v1/admin/orgs/{id}/tokens/revoke-all` | `person` or `runner` (an id) | Revokes every working token of that holder. |
| `POST /v1/admin/orgs/{id}/asks` | `paused` (true or false), optionally `reason` (1 to 500 characters, only when pausing), `only_own` (true to leave people the agents on their own computers) and with it `hosted` (ids of runners that are on no computer of their owner's) | `{"id", "asks_paused_since", "asks_paused_reason", "only_own"}`, the first two null once resumed. Pausing again keeps when it began and takes the new reason. |
| `GET /v1/admin/orgs/{id}/limits`, `POST` | for the post, `most_people` (1 to 1000000, or null for no limit), `ends_at` (a time, or null for never); what is left out stays as it is | `{"id", "most_people", "ends_at", "people", "places_held"}`: see Limits on an org. |
| `POST /v1/admin/orgs/{id}/name` | `slug`, `name` | `{"id", "slug", "name"}`. The org's id and everything in it stay, and every token goes on working. The old slug is free for another org from then on. 409 if another org has the new one, or if `SB_OIDC_JOIN` names an org by the old or the new one: set to the org's id, it holds whatever the org is called. **Rename an org before anyone in it hosts agents on a computer of theirs:** programs up to `harbor` 0.4.2 and the app 0.4.1 keep the slug to know the org by, so the app stops hosting that org's agents when it is next started, and `harbor setup` says the computer is in another org. |
| `POST /v1/admin/orgs/{id}/delete` | `{}` | `{"id", "deleted": true}`: the org and everything in it is deleted, for good. 409 if the org is open: set its `ends_at` first, which stops everyone who is signed in. 409 too if `SB_OIDC_JOIN` names it. Its audit log stays, under its id, for as long as the server keeps entries. It holds the names and emails of who did what, and nothing that was said. |

### Limits on an org

The admin can say how many people an org has room for, and when it closes. An org has neither limit unless it was given
one. Who sets them, and why, is not part of this protocol.

**`most_people`.** An open invite holds a place, and so does an allowed email that nobody has joined with; `places_held`
counts them, and `people` those who are in. When every place is taken, inviting or allowing another email, or adding a
person, is a 403 that says how many the org has room for. An email that has a place already can be invited again. An org
that has more people than a new, lower limit keeps them all, and nobody new gets in until there is room: signing in with
an invite made before is a 403 then, and the invite stays open. Agents and runners are not counted.

**`ends_at`.** From that moment nobody signs in to the org, no code adds a machine to it, and no token of it works.
Nothing is revoked or deleted: if the time is moved or taken away, the same tokens work again, so a client keeps its
token and tries again later. A person's is refused with 403, and their streams close with `1013`. A runner's is refused
as one that waits on the issuer's word is, with a 401 that has `"needs": "proof"` and `4002`: a runner keeps its asks and
its finished replies through that, and sends them once it is let in. `GET /v1/me` has the time as `org_ends_at`, null if
there is none.

### Keys sent to a runner

A person can give a runner of theirs an API key from another machine. The switchboard passes it on sealed, cannot read
it, and keeps nothing of it but the audit log's line that one was sent.

- A runner makes a new X25519 key pair each time it starts, and says the public half, in URL-safe base64 without
  padding, as `lock` when it opens its stream. `GET /v1/runners` shows it. A runner that said none has `lock: null`.
- `name` is the name the key is kept under, such as `ANTHROPIC_API_KEY` (crates/sdk/src/keys.rs). Any other is refused with a 422 and
  written nowhere, as it may be the key itself.
- `sealed` is URL-safe base64 without padding of: the public half of a key pair made for this one key (32 bytes), then the
  key under AES-256-GCM with its tag. The AES key is HKDF-SHA256 with no salt over the X25519 secret of the two, its info
  being `harbor sealed 1`, the sender's public half and the lock, one after the other. The nonce is zeros, as no key is
  used twice. The associated data is `key <runner id> <name>`, so what was sealed for one runner and name opens for no other.
- A runner can be started on a key that is lent to it: `HARBOR_LENT` in its environment names the variables that are, apart
  by commas. While its owner keeps a key there under one of these names, it starts no harness with any of them.
- The runner keeps it as if it had been given there and answers with the name it keeps it under, and with `set_there`:
  the harnesses that go on on what the runner was started with, which comes first. The one who sent it is answered only then: 409 if the
  runner is not connected or said no lock, 422 with the runner's `error`, 504 if it says nothing for 15 seconds.

This keeps a key from whoever can read the server's database, logs or traffic. It does not protect against a server that
was taken over: that could show a lock of its own.

## Accounts

This part is optional. A server without it is a whole switchboard: its people are made by the admin routes and handed
tokens. A server with it lets an org run itself: its admins invite people by email, and a person gets a token by
proving who they are. Nothing here changes how a request is trusted, which is still a bearer token. The server sends
no mail and shows no pages; whoever makes an invite passes it on.

A person has a `role`: an `admin` may do what this section says an admin may; a `member` may not. A person may have
an email, lower case, one person per email in an org.

### Signing in

`GET /v1/sign-in` takes no token and says what the server accepts as proof:

```json
{"oidc": {"issuer": "https://id.example", "client_id": "..."}}
```

or `{"invite": true}`. A server is set to trust one OpenID Connect issuer or none. With one, a person signs in at the
issuer, in whatever way it offers, as the client `client_id`, and sends the ID token they get. With none, the proof is
an invite's code.

`POST /v1/sign-in` takes no token.

| Body | Meaning |
| --- | --- |
| `id_token` | An ID token from the issuer. Only where an issuer is trusted; 403 elsewhere. |
| `invite` | An invite's code. Only where no issuer is trusted; 403 elsewhere. |
| `org` | An org's id, when the email is known to more than one org on this server. |
| `handle`, `name` | For someone new: what to be known by. `name` defaults to the name in the ID token, then to the handle. |
| `label`, `days` | For the token, as in `POST /v1/tokens`. |

The answer is a token like any other, and who it is for:

```json
{"token": "harbor_...", "id": "<uuid>", "expires_at": "...", "org": "<uuid>", "org_slug": "acme", "org_name": "Acme", "person": {"id": "<uuid>", "kind": "person", "handle": "bob", "name": "Bob", "role": "member", "removed_at": null, "email": "bob@example.com"}}
```

Who signs in is decided by the email alone: the ID token's, or the invite's.

- Someone in the org with that email gets a token. An open invite for them is marked accepted and changes nothing else.
- Someone removed from the org is refused with 403 unless an invite is open for their email. With one they are back,
  as who they were, with the invite's role.
- With an ID token, an email the org allows (Allowed emails, below) is as good as an open invite, and so, for someone
  new, is the org being the one everyone at the issuer may join.
- Anyone else needs an open invite for their email. It makes them a person with the invite's role. They must send
  `handle`: without it the answer is 422 with `"needs": "handle"`, and the invite is not used. A handle that is taken
  is 409 with `"needs": "handle"`. Both carry `org_slug` and `org_name`, to say which org the handle is for.
- With no `org`, an email known to one org on the server signs in to it. Known to several, the answer is 409 with
  `"needs": "org"` and `"orgs": [{"id", "slug", "name"}]`. An email is known to an org if a person there has it,
  an invite is open for it, the org allows it, or everyone may join the org.
- 403 if no one has the email and nothing lets it in. 401 if the proof itself is bad.
- With an ID token, a person is the account at the issuer (its `iss` and `sub` together) that they first signed in
  as, and it is by the account that they are found from then on, whatever email it has later. The email kept for
  them follows the issuer whenever a newer ID token is shown, at sign-in or at `POST /v1/sign-in/proof`, unless
  someone else in the org has it (`person.email_changed` with `by: "issuer"`). Signing in never makes a person another account. The same email under another account is someone else: with nothing that lets the
  email in it is a 403, and `sign_in.refused` with `why: "other_account"` in the audit log (`removed` if the one who
  had the email was removed). With an invite or the email allowed it is a new person, who needs a `handle` and has
  the role the invite gives: nothing of the one who had the email is theirs, not the role, the conversations or the
  runners. The email goes to the new person, and the log says `person.email_changed` for the old one with
  `by: "another_account"`. That everyone may join does not let such an email in. Someone removed keeps the account
  they were, and comes back as themself only by it: one who never signed in through the issuer has no account to
  go by, so an invite to their email makes someone new. When it is the same person after all (their account at the
  issuer was made again, or the org moved to another issuer), an admin says so with
  `POST /v1/people/{id}/account/reset`, under People.

An ID token is believed when all of these hold. Any failure is a 401 that says which.

- It is signed by a key of the issuer, found through the issuer's `/.well-known/openid-configuration` and its
  `jwks_uri`, with a key-pair algorithm. A shared-secret algorithm (`HS256` and its kin) is never accepted.
- `iss` is the issuer exactly, and `aud`, a string or an array, contains `client_id`.
- It has not passed `exp`, and `iat` is no more than ten minutes ago: it is shown once, straight after signing in.
- `email` is there and `email_verified` is true.
- If the server is set to require a way of signing in, `amr` contains it.
- It has not already signed in to this org. An ID token gives one token in each org its email is in, so a copy of
  one that was used gets nothing there. It is spent only when a token is given: an answer that asks for `org` or
  `handle` leaves it good, to be shown again with what was asked for. To sign in to the same org a second time, get
  a new ID token from the issuer.

Nothing else in the token matters. Two issuers that vouch for the same email are the same person.

`POST /v1/sign-in/organizations` takes no token and a body of `{"id_token": "..."}`. It answers which organizations
the ID token's email is known to on this server, in the order of their slugs:

```json
{"email": "bob@example.com", "organizations": [{"id": "<uuid>", "slug": "acme", "name": "Acme"}]}
```

It is a question and nothing more: it gives no token, makes no one, uses no invite and does not spend the ID token,
which signs in afterwards as it would have. The list is empty for an email no organization knows. The ID token is
believed as a sign-in believes it, less the last check, and a bad one is the same 401. 403 where no issuer is
trusted. A front door asks this to show someone their organizations before they pick one to sign in to.

### Sessions: asking the issuer again

A server that trusts an issuer can be set to go on asking it (`SB_OIDC_SESSION`, such as `1h`; unset or
`off` it asks only at sign-in). `GET /v1/sign-in` then says so:

```json
{"oidc": {"issuer": "https://id.example", "client_id": "...", "session_seconds": 3600}}
```

The server keeps, for each account at the issuer (an ID token's `iss` and `sub`), when the issuer made the newest ID token
shown for it: at sign-in, or at `POST /v1/sign-in/proof`. Every token of a person who signed in as that account, in
every org here, works for `session_seconds` after that time and no longer, however long the token itself has left.
It goes by the account and not the email, so an email that passes to someone else at the issuer vouches for nobody
here. So:

- Someone the issuer no longer signs in gets no fresh ID token, and is out when the time is up.
- If the issuer cannot be reached, nobody gets one, and everybody is out when their time is up. The server lets
  nobody in on the strength of what the issuer said before.
- A person who has never signed in through the issuer has nobody to vouch for them, and their tokens do not work
  at all. Neither does a runner that nobody owns. The admin token is not a person's and works as it did.
- A runner's tokens depend on its owner's account in the same way, for a time of their own
  (`SB_OIDC_RUNNER_SESSION`, a day unless set otherwise, and never less than a person's): a machine goes on working
  while its owner is away from theirs.

`POST /v1/sign-in/proof` takes no token of this server's:

```json
{"id_token": "<a fresh ID token>"}
```

```json
{"email": "bob@example.com", "proved_at": "2026-01-01T12:00:00Z", "good_until": "2026-01-01T13:00:00Z"}
```

The ID token is believed as a sign-in believes it. It is not spent, and one older than the newest shown moves
nothing back. `good_until` is when the person's own tokens stop unless a fresh one is shown first, and null where
the server does not ask again. Someone here by their email who is no account yet (they came in by an invite's code,
or before the server kept accounts) becomes this one, in every org where they have the email, as signing in would
make them. 403 if no one here is that account or has its email so, or no issuer is trusted; 401 for an ID token
with no `sub`. An app keeps what its issuer gave it for getting new ID tokens (a refresh token), asks for one well
before `good_until`, and sends it here.

A token whose time is up is answered

```json
{"error": "this server's issuer has not vouched for you lately: …", "needs": "proof"}
```

with 401, on every route. It is not revoked and not expired: it works again as soon as a fresh ID token is shown,
so a client that sees `needs` does that, or waits for its owner to, and does not throw the token away. A stream
open when the time runs out is closed with `4002`, unless a fresh ID token was shown meanwhile. A runner, or any
program that holds a token and cannot show an ID token itself, asks again every few seconds and carries on when it
is let in. The shortest time a server can be set to is 15 minutes.

### Invites

An invite lets whoever proves they hold an email into the org, once.

```json
{"id": "<uuid>", "email": "bob@example.com", "role": "member", "invited_by": "<uuid>", "created_at": "...", "expires_at": "...", "accepted_at": null, "accepted_by": null, "revoked_at": null, "state": "open"}
```

`state` is `open`, `accepted`, `revoked` or `expired`. An email has one open invite in an org: inviting it again
revokes the one before.

| Route | Who | Body | Does |
| --- | --- | --- | --- |
| `POST /v1/invites` | an admin | `email`, optionally `role` (default `member`), `days` (1 to 30, default 7) | Makes an invite. The answer has `code`, this once: `harbor_i_` and 64 hex digits (`harbor_invite_` before 0.3.0, and those still work). The server keeps only its hash. |
| `GET /v1/invites` | an admin | | `{"invites": [...]}`, newest first, without codes. |
| `POST /v1/invites/{id}/revoke` | an admin | `{}` | Takes an open invite back. 404 if it is not open. |
| `POST /v1/invites/check` | anyone | `code` | `{"open": false}`, or `{"open": true, "email", "role", "org", "org_slug", "org_name", "expires_at"}`. It uses nothing up. |

The check is for whoever delivers invites: a service that mails them is handed the code by the admin's client, asks
the switchboard whether it is real and whose it is, and then sends the mail. The switchboard never calls such a
service and does not know it exists.

Where no issuer is trusted the code is the proof, so it is a secret until used. The command line prints it as a link,
`<switchboard address>/v1/sign-in#invite=<code>`, and a client that is given such a link reads the address and the
code out of it. The code is after the `#` so that opening the link by mistake sends it nowhere.

### Allowed emails

Where an issuer is trusted, an org can keep a list of emails that may join it. It is an invite with no code and no
end: nothing is passed on to anyone, and whoever proves such an email at `POST /v1/sign-in` is let in, new or brought
back, with the role it was allowed with. The email is then off the list, so someone removed later is not let in again
until they are allowed again.

| Route | Who | Body | Does |
| --- | --- | --- | --- |
| `POST /v1/allowed` | an admin | `emails` (1 to 1000), optionally `role` (default `member`), `bring_back` (default false) | Allows them. `{"emails": [{"email", "result"}]}`: `allowed`; `made_admin`, for someone in the org already who was a member and is an admin now; `already_in`; or `removed`, for someone who was removed from the org and stays out, unless `bring_back` is true, which allows them like anyone new. Nobody is made less than they are, so the same list can be sent again and again. 403 where no issuer is trusted. |
| `GET /v1/allowed` | an admin | | `{"allowed": [{"email", "role", "allowed_by", "created_at"}], "everyone"}`: those who have not joined yet. `allowed_by` is null when it was the server's admin. |
| `POST /v1/allowed/remove` | an admin | `emails` | Takes them off. `{"removed": [...]}`: those that were on it. Someone who has joined is not touched. |

`everyone` is true for the one org, if any, that the server is set to let everyone join whom the issuer signs in
(`SB_OIDC_JOIN`, by its id or its slug). They join as members, whether or not the org has an admin yet. Someone an admin removed stays out, until they are
invited or allowed again. They are known by the account they were and the email they had when they were removed:
someone who has a second account at the issuer under another email can come in as someone new by it, so take them out
at the issuer as well.

### People

| Route | Who | Body | Does |
| --- | --- | --- | --- |
| `GET /v1/people` | anyone in the org | | `{"people": [...], "most_people", "places_held"}`: the org's people as the directory has them, removed ones too, how many it has room for (null for no limit) and how many places are held for emails that have not joined. An admin sees everyone's `email`; anyone else sees their own, and null for the rest. |
| `PUT /v1/people/{id}/role` | an admin | `role` | Makes them an `admin` or a `member`. |
| `POST /v1/people/{id}/remove` | an admin | `{}` | Removes them. Every token of theirs is revoked, so their streams close with `4001`, and no new token can be made for them. Their runners are removed with them. What they said stays. |
| `POST /v1/me/delete` | the person themself | `{}` | Deletes their own account in the org. They are removed as above, and their email is forgotten, with the invites sent to it (the audit log keeps the entries that name it): an invite to that email later makes someone new. What they said stays, under the name they had. 409 if they are the org's only admin and others are in it. |
| `PUT /v1/people/{id}/email` | see below | `email` or `id_token`, or neither | Says what their email is, for someone made without one; with neither, takes it away. 409 if someone else in the org has it, or if the `id_token` is from another account at the issuer than the one they are. |
| `POST /v1/people/{id}/account/reset` | an admin | `{}` | Forgets which account at the issuer they are, so that whoever next proves their email is them. Every token of theirs and of their runners is revoked, and the codes they had for adding a machine are withdrawn. The person, with `tokens_revoked`. 404 for someone removed, 409 for someone with no email (nobody could prove to be them), 403 where no issuer is trusted. |

A change of role and a removal each write `actor.changed`. An org always has an admin: removing or demoting the only
one is a 409. Coming back by an invite writes `actor.changed` too.

An email decides who signs in, so who may give one depends on the server. Where an issuer is trusted, only the person
gives their own, sending an `id_token` that proves it; an `email` is a 403, and so is an `id_token` from anyone else,
an admin too. Otherwise an admin could give someone's account an address of their own and sign in as them. Where no
issuer is trusted, an admin sends the `email`: they hand out the invites that sign people in anyway. Either way an
admin may take an email away, which lets no one in: the person is then no account at the issuer either, so the
account they were does not sign in as them, and with sessions on the tokens they hold stop.

A person is never moved to another account by anyone signing in. The reset is the one way, an admin does it for one
person at a time, and it is for when the same person has a new account at the issuer: it was made again, or the org
moved to another issuer. Until someone proves the person's email they are locked out, and whoever proves it first is
them, with their role, their conversations and their runners. So before a reset, see that the email they have here is
the one their new account has, and that it is theirs at the issuer. Someone new who was given a leaver's address is
not reset: they are invited, and join as a new person.

`GET /v1/me` has `email` for a person. An admin may also read every token of the org with `GET /v1/tokens?all=1` (403
for anyone else) and revoke any of them with `POST /v1/tokens/{id}/revoke`.

### Pages on other origins

A server may be told of web origins whose pages may call it from a browser, and answers those origins' CORS
preflights. It allows none unless told. Sign-in is a header and never a cookie, so allowing an origin gives its pages
nothing a person's token did not already.

## The audit log

Whatever changes who can get in or what they may do is written down: who did it, to what, when, from where, and
whether it was let. Messages and tasks are not in it: an org's events are their record.

An entry is written with the change it records, in one transaction, so there is no change without its entry. What
changes nothing, such as revoking a token twice, writes nothing. The server never changes or deletes an entry, and
the database refuses both, and emptying the table, to anything that has not first said it is pruning old entries
(`sb.audit_prune`). The server prunes only when it is told how long to keep entries (`SB_AUDIT_KEEP`), and then
only what it has already sent wherever it was told to send them: see "Sending the log out" below.

| Route | Who | Returns |
| --- | --- | --- |
| `GET /v1/audit` | an admin of the org | the org's entries |
| `GET /v1/admin/orgs/{id}/audit` | the server's admin token | that org's entries |
| `GET /v1/admin/audit` | the server's admin token | the server's own entries: orgs made, admin tokens refused, sign-ins by emails no org knows |

Each takes `after=N` (entries after N, oldest first, which is how a collector follows the log), or `before=N`
(entries before N, newest first), or neither for the newest. Also `action=` for one action alone, and `limit=`, from
1 to 1000 (100 if not said). The answer is `{"entries": [...], "more"}`, where `more` says the log goes on past
this page.

An entry:

```json
{
  "seq": 12,
  "at": "2027-01-04T10:15:00.123456Z",
  "action": "person.role_changed",
  "outcome": "ok",
  "by": {"kind": "person", "id": "…", "name": "ann", "token": "…"},
  "target": {"kind": "person", "id": "…", "name": "bob"},
  "from": "203.0.113.7",
  "client": "Harbor/0.3.2",
  "request": "…",
  "detail": {"from": "member", "to": "admin"}
}
```

- `seq` numbers an org's entries 1, 2, 3 in the order they were committed, with no gaps. The server's own are numbered
  apart.
- `outcome` is `ok` if it was done and `refused` if it was asked for and not done.
- `by.kind` is `person` or `runner` (with the `token` they came with), `server_admin` (whoever holds the admin
  token), `operator` (a command run on the server's machine) or `nobody` (a caller with no token, as at sign-in).
- `by.name` and `target.name` are what each was called at the time, so an entry still reads after they are gone: a
  person's or an agent's handle, a runner's name, an org's slug, a token's label.
- An email is in an entry only where it is what gave or refused access: an invite, an allowed email, a sign-in
  turned away, a person added with one, and an email changed. Those entries keep it after the person deletes their
  account.
- `from` is the caller's address, as the limits count it. `client` is the `User-Agent` it sent. `request` is the id
  the request was answered with, in the `x-request-id` header that every answer carries.
- `detail` is what is particular to the action. It never holds a token, a code or anything that was said.

The actions a server writes now. A reader must expect others: new ones are added without a new protocol version.

| Action | Written when | `detail` |
| --- | --- | --- |
| `org.made` | an org is made (in the server's log and the org's) | `name` |
| `org.asks_paused`, `org.asks_resumed` | asks to agents are paused or resumed | `reason`, and `only_own` and `hosted` if own computers go on |
| `org.limits_changed` | how many people an org has room for, or when it closes, is changed | `most_people`, `ends_at` |
| `org.renamed` | an org is given another slug or name (in the server's log and the org's) | `slug_before`, `slug`, `name_before`, `name` |
| `org.deleted` | an org is deleted with everything in it (in the server's log and the org's) | |
| `person.added` | the server's admin adds a person | `role`, `email` |
| `person.joined`, `person.came_back` | someone signs in for the first time, or again after being removed | `role`, `invite` |
| `person.renamed` | the server's admin gives a person another handle or name | `handle_before`, `handle`, `name_before`, `name` |
| `person.role_changed` | a role changes | `from`, `to`; or `role`, `by: "allowed"` for an email allowed as an admin's |
| `person.email_changed` | a person's email is set, changed or cleared; the issuer gives their account another; or it goes to a new person who joined with it as another account | `from`, `to`, and `by` for the last two (`issuer`, `another_account`) |
| `person.account_reset` | an admin has the account at the issuer that a person is forgotten; their tokens and their runners' are revoked | `had_account`, `tokens_revoked`, `enrolments_withdrawn` |
| `person.removed`, `person.deleted_account` | an admin removes someone, or they delete their account | `tokens_revoked`, `runners_removed`, `enrolments_withdrawn` |
| `sign_in.refused` | a proved email is turned away, or an invite's code that no longer works is tried | `why` (`not_invited`, `removed`, `invite_not_open`, `other_account`, `org_full`, `org_paused`, `org_ended`), `by`, and `invite` for a code |
| `invite.made`, `invite.revoked` | | `role`, `expires_at`, `replaced_one_waiting` |
| `allowed.added`, `allowed.removed` | an email is put on or taken off the allowed list | `role` |
| `token.made`, `token.revoked` | | `for`, `expires_at`. A token revoked as it was made, because its person's account was reset at that moment, has `for` and `by: "account_reset"`. |
| `tokens.revoked_all` | every token of a holder is revoked at once | `tokens_revoked`, `enrolments_withdrawn` |
| `runner.added`, `runner.removed` | | `owner`, `open_to_org`; `tokens_revoked`, or `with_owner` for one that went with its owner |
| `runner.key_set`, `runner.key_removed` | its owner sends a runner an API key, or has it forget one; written as it is sent, before the runner has answered | `key` (the name it was sent under, never the key) |
| `enrolment.made`, `enrolment.used`, `enrolment.withdrawn` | a code for adding a machine | `open_to_org`, `expires_at`, `replaced_one_waiting`; `runner`, `owner` |
| `agent.made`, `agent.changed` | | `owner`, `runner`, `harness`, `model`; `changed` (which fields, never the instructions) and `runner` |
| `conversation.member_added`, `conversation.member_removed` | who is in a group changes; the target is the actor | `conversation` |
| `server_admin.refused` | a wrong admin token is sent (in the server's log) | `method`, `path` |

### Sending the log out

A server can send every entry elsewhere as it is written, so that a company's own log service or SIEM holds the
record and its retention. Nothing is sent until it is asked for:

- `SB_AUDIT_STDOUT=on` prints each entry on the server's standard output, one JSON object a line, among its log
  lines. A collector that reads the server's output tells them apart by `"target": "audit"`.
- `SB_AUDIT_WEBHOOK=https://…` posts entries to that address as a JSON array of the same objects, at most 200 in a
  post, with `content-type: application/json` and the headers in `SB_AUDIT_WEBHOOK_HEADERS` (one `Name: value` a
  line: the key the address asks for). Any 2xx answer takes them. Anything else, or no answer in fifteen seconds, and
  the same entries are posted again, after two seconds at first and up to a minute apart, until they are taken. A
  redirect is not followed and takes nothing. After a 4xx the other orgs' entries are still posted on that pass;
  after anything else the pass ends there.
- `switchboard audit export [--day 2027-01-04]`, run on the server's machine, prints the same lines for every org,
  for all time or for one UTC day: for a file kept somewhere that cannot be changed.

What is sent for an entry, by all three:

```json
{
  "timestamp": "2027-01-04T10:15:00.123456Z",
  "level": "INFO",
  "target": "audit",
  "service": "switchboard",
  "message": "person.role_changed",
  "audit": {
    "id": "…",
    "org": "…",
    "seq": 12,
    "at": "2027-01-04T10:15:00.123456Z",
    "action": "person.role_changed",
    "outcome": "ok",
    "by": {"kind": "person", "id": "…", "name": "ann", "token": "…"},
    "target": {"kind": "person", "id": "…", "name": "bob"},
    "from": "203.0.113.7",
    "client": "Harbor/0.3.2",
    "request": "…",
    "detail": {"from": "member", "to": "admin"}
  }
}
```

`audit` is the entry as the routes above return it, with two more fields: `org`, the org's id, or null for the
server's own entries, and `id`, which is the entry's own and never changes.

- Each org's entries are sent in `seq` order, and a place is sent the whole log that is kept when it is first
  named. Another address is another place, even one that differs only after the `?`: it is sent the whole log, and
  the address before it is no longer waited for. Orgs are sent apart, so entries of two orgs may arrive in either
  order.
- An entry is sent at least once. One is sent again when the place took a post and the server could not write that
  down, which is rare: a receiver that must have each once drops an `audit.id` it has seen.
- How far each place has been sent is kept in the database, so a restart, an upgrade or another instance goes on
  where the last left off, and of several instances one sends at a time.
- `SB_AUDIT_KEEP=400d` deletes entries older than that many days, once every place named above has been sent them.
  With no place named it deletes by age alone. After that an org's log starts at a `seq` above 1, still with no
  gaps after it. The server takes an entry as sent to its standard output once it is printed: whether a collector
  read it is not something it can know.
- The server counts what it sent, what failed and what is waiting (`sb_audit_out_sent_total`,
  `sb_audit_out_failed_total` and `sb_audit_out_waiting`, each by `to`), where `SB_METRICS` is served.

The fields above `audit` are kept from one version to the next, as the entry's are.

## Limits

A server may refuse a request with 429 and `Retry-After` (seconds). It does so before it reads the request, so
nothing a refused request asked for has been done, and sending it again cannot do it twice. A client waits the time
named and sends it again, a few times at most, and gives up on what is not worth sending late (a delta). Give every
message an `idempotency_key` all the same: it is what makes a retry safe when the answer is lost on the way, which no
status can tell a client.

The server in `crates/switchboard` counts, by default:

| What | Allowed |
| --- | --- |
| Requests by one person, over all their tokens | 10 a second, bursts of 50 |
| Requests by one runner, for all its agents | 200 a second, bursts of 1000 |
| Wrong admin tokens from one address | 1 a second, bursts of 20. An address with none left is refused with 429 before its token is read, the right one included. |
| Streams open at once by one person or runner | 20 (refused with 429 before the upgrade) |

Each instance counts on its own.

### What is not limited, and why

A request with a person's or a runner's token that is unknown, revoked or expired is answered 401 every time, and is
not counted against anyone.

- **Guessing is not the threat.** A token is 256 random bits. No number of tries finds one.
- **Counting by address would hurt the wrong people.** Everyone behind one office address or one proxy shares it, so
  one stale token in a script would lock out every good one beside it. And a locked-out client would get 429 where it
  needs 401: 401 is what tells a runner or an editor to read its saved file again after `harbor rotate`.
- **Counting by person cannot cover it.** A token that is not known has no person to count against.

So the server bounds what such requests cost instead of counting them:

- A token that is not `harbor_` and 64 hex digits was never issued, and is refused without a read.
- A token found revoked or expired is remembered and refused from then on without a read. A client that keeps trying
  its old token after a rotate costs the database one read in all.
- Tokens of the right shape that were never issued each cost one indexed read. A quarter of the server's database
  connections, and no more, look tokens up at once. The rest stay free for callers who are signed in.
- A signed-in caller's token is read again every 10 seconds. That read does not wait behind the lookups above: only
  a token an instance has never seen good takes one of them. A token is never trusted for longer without a read.

**What is left open.** Someone sending never-issued tokens as fast as they can keeps those few lookups busy. Callers
who are signed in carry on. A token used for the first time on an instance waits its turn behind them, so a new
sign-in can be slow while that lasts. It is a way to slow sign-ins, not a way in. Stopping it at the source means a
cap per address, which belongs in the proxy in front: it sees real addresses and can refuse before the switchboard is
reached.

The admin token is different: it is one secret a person chose, so it can be guessed, and wrong ones are counted by
address. Behind a proxy every caller has the proxy's address, so there the count is shared by all of them.

## A turn, start to end

```
person    GET  /v1/directory                                        → @fox has the id F
person    POST /v1/messages {"to": ["F"], "text": "hello"}          → event 7, opens task T
runner    sees event 7 on its stream (body.opens names its agent)
runner    POST /v1/tasks/T/start  {"as": "F"}                       → event 8, task.started
runner    POST /v1/tasks/T/steps  {"as": "F", "step": {...}}        → event 9, step
runner    POST /v1/tasks/T/deltas {"as": "F", "text": "Hi "}        → delta, pushed only
runner    POST /v1/messages {"as": "F", "closes": "T", "text": "Hi there"}     → event 10, the reply
```

If a turn fails, the runner still closes the task, with a reply that says so. A waiter is never left waiting on a
turn that will not finish.

A turn is run once. A runner that comes back and finds one of its tasks `running`, a turn it was in the middle of when
it went away, does not run it again: what the turn had already done cannot be known. It closes the task with a reply
that says the turn was cut short.

A turn that is stopped ends the same way, one event later:

```
anyone    POST /v1/tasks/T/stop   {}                                → event 10, task.stop
runner    sees event 10, cancels the turn in the harness
runner    POST /v1/messages {"as": "F", "closes": "T", "stopped": true, "text": "Hi th"}   → event 11, the reply
```

## What a server must guarantee

- An org's events commit in `seq` order, so a reader that has seen `seq` N has seen everything before it.
- A task is started at most once and closed at most once, whatever races.
- A `idempotency_key` is honoured per sender: a retry never writes twice.
- A change to an actor and its `actor.changed` event commit together, and every instance of the server answers from
  the changed directory once it has sent that event on.
- Nothing crosses the org wall. Every lookup starts from the caller's org.
- Nothing said in a conversation reaches an actor outside their stays in it, by any route.
- A removed person's tokens stop with the removal, on every instance, and an invite's code works once.
- A person's email reaches only that person and the admins of their org.
- A change of members, its `member.changed` event and the stops it asks for commit together, at one place in the order.
- A change the audit log records and its entry commit together, an org's entries commit in `seq` order with no gaps,
  and no entry is changed or deleted.

## Not in version 1

- An admin token that can be rotated or scoped to one org.
- A person in more than one org with one token, and a person changing their own handle, name or email.
- Limits on who can stop a task, and stopping the tasks a turn opened along with it.
- Limits on who in a group can change its members, and a group's title changing.
- Tool output. Steps carry titles and statuses only.
- Editing or deleting a message.
