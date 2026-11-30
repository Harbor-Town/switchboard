# switchboard

The first pass of Harbor's switchboard: the server every client and every runner talks to. Posts go up over HTTP,
events come down over a WebSocket, every event has a number that only goes up within its org, and one Postgres holds
all of it.

```
crates/switchboard   the server, and `harbor`, a small command-line client
crates/sdk           what every client shares: retries after a 429, and reading a rotated token again
crates/runner        the runner, its ACP client, and `mock-harness`
crates/harbor-acp    Harbor as an ACP agent, for editors
crates/bench         `load`, for measuring a running server
crates/conformance   `switchboard-conformance`, the protocol's tests, run against any server by URL
migrations/          the schema and `sb_append`, the one write path
PROTOCOL.md          the switchboard protocol: every route, event and rule a client relies on
```

PROTOCOL.md is the contract between this server and every client, including Harbor's own apps, which live
elsewhere. Anyone can write another client, or another server: `switchboard-conformance` says whether a server
keeps the contract.

## Try it

Needs Docker, Rust and [just](https://github.com/casey/just). The harness probes other than `mock` also need Node.

```
just db                      # Postgres 18 on 127.0.0.1:54329
just serve                   # the switchboard on 127.0.0.1:4600

just init                    # org `demo`, person @me, runner `local`; tokens go to .harbor.json
just harbor agent fox --instructions "You are Fox. Be brief."
just runner mock             # host @fox on the mock harness
just harbor send fox hello   # shows the turn start, its steps, the reply as it is typed, and the reply
```

Ctrl-C during `send` asks the agent to stop, and `just harbor stop <task id>` does the same from another terminal.
`just harbor rename fox otter` gives an agent a new handle, and `just harbor set fox --harness claude --model <name>` moves it
to another harness or model. A running runner hears of both on its stream: it hosts a new agent the moment it is made,
and starts a changed agent's next turn in a new session.

Swap `mock` for `claude`, `codex`, `gemini` or `opencode` to host the agent on a real harness. The harness a runner
is started with is its default; an agent made with `--harness` or `--model` runs on its own. Nothing needs
installing: the runner starts each one through `npx`. Each needs its provider's key, which `just` reads from a
git-ignored `.env` here or in the folder above:

| Harness | Key |
| --- | --- |
| `claude` | `ANTHROPIC_API_KEY` |
| `codex` | `OPENAI_API_KEY` |
| `gemini` | `GEMINI_API_KEY` |
| `opencode` | none for its free models |

The runner signs in with a harness's API-key method when it offers one. `--model <name>` asks the harness for one of
the models it lists (`just runner gemini --model gemini-3.8-flash`); without it the harness picks. The runner rejects
a harness's tool permission requests unless it is started with `--allow-tools`.

A runner that is stopped in the middle of a turn does not run that turn again when it returns. It closes the task
with a reply that says it was cut short.

## Tokens

Every token expires, after 90 days unless `--days` says otherwise. The tokens in `.harbor.json` are never printed.

```
just harbor tokens [--runner]           # the person's tokens, or the runner's, and which one .harbor.json holds
just harbor rotate                      # new tokens for both into .harbor.json, then the old ones revoked
just harbor token new --label ci        # another token for the person, printed once and kept nowhere
just harbor token revoke <id> [--runner]
```

`rotate` saves the new tokens before it revokes the old ones. If it fails before the save, it revokes whatever it had
made and the file is as it was. If it fails after, the file works and it names the old token left to revoke.

A runner or `harbor-acp` that took its token from `.harbor.json` reads the file again when the switchboard refuses
the token, and carries on with the new one: a turn under way is still answered, and nothing is restarted. If the
file has nothing new, it says so and checks the file every second, without asking the switchboard again. One given
its token in a variable has no file to read: the runner stops, and `harbor-acp` answers prompts with
an error. The runner warns when its token has 14 days or fewer left.

A token is never a flag, because a command line is shown to everyone on the machine. The runner reads
`HARBOR_RUNNER_TOKEN` and `harbor-acp` reads `HARBOR_TOKEN`, each before the file. `.harbor.json` is written readable
by its owner only.

`rotate` signs in with the tokens in the file, so it cannot replace one that has already expired or been revoked.
Then the admin makes a new one, with `POST /v1/admin/orgs/{id}/tokens`.

The server's limits are set with `SB_RATE_PERSON`, `SB_RATE_RUNNER`, `SB_RATE_ADMIN` (each `<per second>/<burst>` or
`off`) and `SB_STREAMS`; see `crates/switchboard/src/main.rs` for the defaults. Each instance counts on its own.
Wrong person and runner tokens are refused but not counted. What they can cost the database is bounded instead;
`PROTOCOL.md` says how, and what that leaves to the proxy.

## Harbor in an editor

`harbor-acp` makes Harbor an agent in any editor that speaks ACP. The editor starts it and talks ACP on stdio; it
turns each prompt into a message to a Harbor agent and plays that agent's turn back as ACP updates. The agent runs
wherever its runner is, on whatever harness that runner uses.

```
editor ──ACP──► harbor-acp ──HTTP + WebSocket──► switchboard ──► runner ──ACP──► harness
```

It reads `--url` and `--agent`, or `HARBOR_URL`, `HARBOR_TOKEN` (a person's token) and `HARBOR_AGENT`, or
`.harbor.json` in its working directory. `--config <path>` (or `HARBOR_CONFIG`) says where that file is, so an editor
that starts it in another folder needs no token in its own settings. For Zed, in `settings.json`:

```json
"agent_servers": {
  "Harbor": {
    "type": "custom",
    "command": "/path/to/switchboard/target/release/harbor-acp",
    "args": ["--config", "/path/to/switchboard/.harbor.json", "--agent", "fox"]
  }
}
```

- A chat is with one agent, and there are two ways to say which. With `--agent fox`, as above, every chat is with
  `@fox`: one entry in the editor's list per agent. Without `--agent`, a chat starts with no agent, and the org's
  agents are offered as an `agent` option, which an editor can show as a picker. One must be picked before the
  first prompt; none is picked for you. From the first prompt the picker holds that agent only; open a new chat to
  talk to another.
- An agent has one conversation, kept by its runner. A new chat with `@fox` carries on where the last one stopped.
- The agent works on its runner's machine, which need not be this one. When that runner is not connected (the
  machine is off, or the runner is not started), the prompt is still sent and kept. The chat shows a step that says
  which runner it is waiting for and when it was last connected, and the turn begins when the runner returns. Cancel
  stops waiting.
- A turn that fails, in the harness or because the runner restarted partway, ends the prompt with an error that says
  what happened. If the switchboard cannot be reached, opening a chat or sending a prompt is an error that says so.
- Files attached to a prompt are sent as text; a link to a local file is
  only a name to it. Tool permission requests are answered by the runner, not shown in the editor.
- Cancel asks the agent to stop. Its runner cancels the turn in the harness, and what it had written so far lands in
  the conversation as a stopped reply.

`just probe-harbor fox` checks it without an editor: the runner's probe plays the editor.

## Tests

```
just db       # the tests make a database of their own for each test in this Postgres
just test     # cargo nextest run --workspace
```

The protocol's own tests are in `crates/conformance`, and talk to a server only over HTTP and the stream. `just test`
runs them against this server. To check any other server that says it implements `PROTOCOL.md`:

```
SWITCHBOARD_ADMIN_TOKEN=... cargo run -p switchboard-conformance -- https://switchboard.example.com
```

Each case makes an org of its own and leaves it there, so use a server you can throw away. Cases need only the core
protocol, not the optional Accounts part.

## Testing harnesses

`just probe <harness>` starts a harness and runs the ACP handshake, a new session and one prompt, with no switchboard
involved. `just probe-all` does it for every harness the runner knows. `--handshake-only` stops after `initialize`,
`--trace` prints every line in and out, and any command line that speaks ACP on stdio works in place of a name:

```
just probe "npx -y some-acp-agent" --trace
```

## Measuring

```
just load --orgs 1 --posters 32 --subs 100 --secs 5
```

## How it works

- **The org is the wall.** Every row carries `organization_id` and every link between rows is a composite key that includes
  it. Every table has a uuid `id`, and what must be one of a kind is unique in the database, not only in the server. A token belongs to one org, and every query starts from the caller's org.
- **One log.** The `event` table is everything a client is ever pushed. A message is an event. `(organization_id, seq)` is the
  only order.
- **One write path.** `sb_append` bumps the org's counter first, which takes the org row's lock, then checks and
  writes under it. So an org's events commit in `seq` order, and a task cannot be started or closed twice.
- **A task is a debt.** A message addressed to an agent opens a task: the sender is waiting on that agent. The agent's
  reply closes it. An agent's inbox is its tasks that are not closed.
- **Stop is a request.** Asking a task to stop is an event, kept on the task. The agent's runner cancels the turn and
  closes the task with what it had, so a task still ends one way. A runner that was away honours it when it returns.
- **Ids in, handles out.** A request names actors, runners and orgs by id. Handles are for people to read and type,
  and the clients turn one into the other with the directory.
- **The directory is in the log.** A change to who is in an org is an `actor.changed` event, written with the change.
  Clients keep their directory right from the stream. The server's instances tell each other with `NOTIFY` and drop
  their cached directory, so a rename shows everywhere at once and nothing waits on a timer.
- **Fan-out reads the log.** Each org has one tail that reads rows after its cursor and sends them to that org's
  connections. A post pokes the tail; so does `NOTIFY` from another instance. A connection that falls behind goes
  back to the database from the last `seq` it sent.
- **Deltas pass through.** Text as it is typed is pushed with `seq` 0 and never stored. The reply that follows is.
- **Here is a held stream.** A runner is here while its stream is open, and gone the moment it closes. A stream that
  answers no ping for 25 seconds is closed, so a machine that lost power reads as gone within half a minute.
- **Credits are checked at the ask.** An org out of credits is refused, with 402, any post that would open a task.
  Replies owed still close their tasks, and nothing about an agent changes. Only the admin route sets it so far.

## Not in this pass

- Billing. Whether an org is out of credits is set by hand, with `POST /v1/admin/orgs/{id}/credits`.
- Sign-in beyond bearer tokens. The admin token is one shared secret from `SB_ADMIN_TOKEN`, not rotated or scoped.
- Limits shared between instances. A cap per address on requests with wrong tokens: that is the proxy's (see
  `PROTOCOL.md`, Limits).
- Limits on who can stop a task: anyone in the org can. Stopping the tasks a turn opened along with it.
- TLS in the server. The clients speak HTTPS and `wss`; put a proxy that ends TLS in front of the switchboard.
- Addressing by handle in a request.
- The owner-only relay for tool output. Steps carry a tool call's title and status only.
- A way for an agent to message another agent from inside a turn (an MCP `send_message` tool).
- Limits on who in a group can change its members: anyone in it can. Renaming a group.
- Deltas across instances. They reach only connections on the instance the runner posted to.

## Contributing

See `CONTRIBUTING.md`, and `SECURITY.md` to report a vulnerability.

## Licence

GNU Affero General Public License, version 3 only (`AGPL-3.0-only`); see `LICENSE`. If you run a changed copy of the
server for others to use over a network, you must offer them its source.
