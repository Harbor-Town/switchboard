# switchboard

The first pass of Harbor's switchboard: the server every client and every runner talks to. Posts go up over HTTP,
events come down over a WebSocket, every event has a number that only goes up within its org, and one Postgres holds
all of it.

```
crates/switchboard   the server
crates/harbor        `harbor`, the one command for all of it on a machine (see The command harbor)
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
| `opencode` | none for its free models; `OPENCODE_API_KEY`, `OPENROUTER_API_KEY` or another provider's for the rest |

A harness with a key runs on the key. Besides the environment, a key can be kept on the machine: `harbor runner key set
claude` reads it from standard input and keeps it where the runner's token is (the keychain on a Mac and on
Windows, elsewhere a file only its owner reads), out of reach of the agents in the sandbox. `harbor runner key list` says
where each harness's key comes from, never the key, and `harbor runner key remove claude` forgets it. The Harbor app's
Keys screen does the same. opencode runs models of many providers, so it is handed every kept key it has a name
for: `harbor runner key set openrouter_api_key` keeps one by its name, and `harbor runner key list --json` names them all.

To give a key to a computer of yours that you are not sitting at: `harbor key set claude --computer <name>`, from any machine
where you are signed in. It is sealed there, and only that computer can open it.

A harness with no key runs on what it is signed in to itself on the machine: a Claude or ChatGPT plan, which is how a
person's own computer mostly runs, with nothing to set up. Give Gemini a key: Google ended its sign-in for personal
accounts, Google AI Pro and Ultra included, on June 18, 2026, and [names an API
key](https://geminicli.com/docs/resources/faq/) as the way to use Gemini from another program. A business account with
Gemini Code Assist Standard or Enterprise can still be signed in to. The order is the same on every machine: a key in
the environment, then a kept key, then the harness's own sign-in. Whose sign-in a machine holds is its owner's
business, and a personal runner takes asks from its owner alone. A harness with neither a key nor a sign-in says so
when it is asked for a session, and its agent answers with how to give it one.

A runner shared with the space (`harbor runner login --shared`) never uses a sign-in: a plan is one person's, not for a space
to spend. It starts a harness on an API key alone, from the environment or kept with `harbor runner key set`:
`ANTHROPIC_API_KEY` (or Bedrock or Vertex) for claude, `OPENAI_API_KEY` or `CODEX_API_KEY` for codex,
`GEMINI_API_KEY` for gemini. opencode on a shared runner is coming soon. A command line of your own runs there once
you say which of those keys it runs on, with `harbor runner config set harness_key <name>`. An agent whose harness has no
such key answers with why, and nothing is started. `harbor runner key list --json` says, per harness, whether a shared
runner would start it.

`harbor runner sign-in` signs a harness in, by the ways the harness itself offers, as an editor does:

```sh
harbor runner sign-in codex --list      # chat-gpt, and api-key, which is `harbor runner key set`
harbor runner sign-in codex chat-gpt    # codex opens the browser and waits for you there
harbor runner sign-in claude claude-ai-login
```

The runner knows no provider's sign-in. It starts the harness outside the sandbox, asks it to sign in or runs the
login command it names, and stops it. What comes of it is the harness's to keep, where it keeps its own; the runner
never sees it. `--list --json` gives the ways for a program to draw, each with a `kind`: `sign-in` (the harness does
it), `command` (a login command of its own), `key`, or `other`. A machine with no browser is not served yet.

Three things the runner does not check:

- **Whose sign-in it is.** Whatever a harness is signed in to as the runner's user is what it runs on with no key,
  opencode's `opencode auth login` included. On a machine that should run on keys alone, sign the harnesses out.
- **A harness given as a command line of your own** (`--harness "npx -y my-agent"`) is yours to set up. The runner
  hands it no key. A known harness at another version is still that harness.
- **A key replaces that harness's own sign-in on the machine.** `codex` and `gemini` are signed in with the key in
  their own folders (`~/.codex`, `~/.gemini`), which the same programs use outside Harbor. Someone signed in to Gemini
  with a business account who then gives the runner a Gemini key will find the Gemini CLI on that key too, and may need
  to sign in again after removing the key. And `harbor runner key remove` takes the key from the runner, not from the
  harness: `codex` goes on with the key it saved until `codex logout`.

A key kept or removed is taken up at an agent's next task: its harness starts again with the keys kept then.

`--model <name>` asks the harness for one of
the models it lists (`just runner gemini --model gemini-3.8-flash`); without it the harness picks. The runner allows
a harness's tool permission requests; started with `--no-tools` it rejects them.

A runner that is stopped in the middle of a turn does not run that turn again when it returns. It closes the task
with a reply that says it was cut short.

## The command harbor

`harbor` is one program, whichever installer put it on a machine: the runner's or the switchboard's. A word after it has
one owner, in one list (`crates/sdk/src/commands.rs`):

- `harbor runner ...` is handed to the runner on the machine, as in `harbor runner config`. `runner` works as before.
- `harbor org`, `admin`, `member`, `audit` and `telemetry` are handed to the switchboard on the machine, in its
  container.
- Everything else a person does themself, through the switchboard's API.

`harbor setup`, which `install/computer.sh` ends in, makes a computer a home for an agent, on a Mac or Linux, in one
go. It signs you in, makes the computer a runner of yours, tries the harnesses it finds (Claude Code, Codex, Gemini
with a key, opencode) in the sandbox until one answers, has the computer start the runner at login (a launch agent on a
Mac, a systemd unit of yours on Linux), and makes an agent. Run again it finishes what stopped, and changes nothing
where all is well. `--no-service` leaves the starting to you. `--remove` stops the runner and keeps it from starting;
`harbor runner logout` and `harbor computer remove <name>` then take the computer away. The runner is given no key that
only your shell has: `harbor runner key set` keeps one.

A person signs in once, and then talks to agents from any folder or script:

```sh
harbor login                                  # hosted Harbor, signing up on the way where that is open
harbor login --url https://sb.example         # a switchboard of your own; also how an invite link is used
harbor agents                                 # who there is to ask, and what each is doing
harbor ask fox "what changed this week?"      # prints the answer and nothing else; ends with 0 only if there was one
git diff | harbor ask fox "review this"       # what is piped in goes with the question (--no-input: not)
harbor ask --json fox "..."                   # the reply as the switchboard has it; --no-wait prints the task's id
harbor chat fox                               # one thing after another; Ctrl-C stops the agent, Ctrl-D leaves
harbor group new launch fox bob               # a group; `say launch "@fox look?"` asks those it names, `log launch` reads it
harbor connection add extension bookings https://tools.example/mcp   # tools for agents; `connection on bookings fox`
harbor computer add shed                      # the line to run on another computer to make it yours
harbor invite bob@example.com                 # on hosted Harbor they are mailed how to join
```

Wherever a command takes the name of an agent, a person, a group, a computer or a space, it takes its id too.

`harbor help` has the rest. What a person can do through the API and the command for it are one list (`ABILITIES` in
`crates/sdk/src/commands.rs`), for the Harbor app to be held to: it may do nothing for a person that `harbor` cannot.

The token is kept in the keychain on a Mac or Windows and elsewhere in a file only its owner can read; `harbor logout`
revokes it. A build server signs in to nothing: it sets `HARBOR_URL` and `HARBOR_TOKEN` (`harbor token new --label ci`).
An agent in the runner's sandbox cannot use its person's sign-in by running `harbor`. For someone signed in, a folder's
`.harbor.json` is used only with `--here` straight after the command (`harbor send --here fox hello`), since a folder
can come from anyone.

What is not installed says so. Both installers keep the program at `/opt/harbor-command/harbor`, apart from both, with a
link to it in `/usr/local/bin`; the newer of the two versions stays, and another program called `harbor` is left alone.
Tests hold all of this: that no word has two owners (`cargo nextest run -p harbor -p harbor-sdk`), what the installers
do about each other (`install/test-command.sh`), and both on one machine, on every candidate (`install/test-both.sh`).

## A runner on a machine of your own

`just runner` above is a developer's runner: it reads `.harbor.json` and works in the folder it is started in. A
runner that hosts agents for real is signed in once and goes by a settings file.

```sh
harbor runner login --url https://switchboard.example   # shows a code; sign in with it in any browser
harbor runner run                                       # host the agents made for this runner
harbor runner config                                    # show the settings, and the flag for each
harbor runner config set harness codex                  # change one; a running runner takes it up at the next turn
harbor runner config approve fox ask                    # have @fox ask you before it does something
harbor runner logout                                    # revoke the token and forget it
```

- **Signing in.** `harbor runner login` signs you in through the switchboard's sign-in service with a device code, makes a
  runner that you own, named after the machine (`--name`), and throws away what it signed in with. Only the runner's
  own token is kept: in the Keychain on a Mac and the Credential Manager on Windows, and elsewhere in a file only you
  can read, in a `runner-tokens` folder beside the settings file, which agents' sandbox hides whole. (One that a
  runner signed in before kept loose beside its settings is moved there when it is next renewed.) It is kept with the address of the switchboard it is for, and the runner sends it nowhere else: with
  another address in the settings file, `--url` or `HARBOR_URL`, it stops and says so. To move a runner to another
  switchboard, `harbor runner logout` and `harbor runner login` again. If you are in several spaces, `--org <slug>` says which; a runner belongs to one. A program that has
  already made the runner hands over its token with `harbor runner login --token-stdin`.
- **Who may ask.** A runner you sign in is personal: your own machine, so its agents take asks from you alone. A
  message from anyone else that addresses one is refused, though everyone still reads what the agents do.
  `harbor runner login --shared` makes one shared with the space instead, which takes asks from everyone in it and runs on
  API keys alone, as said under Try it, and `harbor init --shared` makes its runner so. A runner stays as it was made: to change
  one, remove it and sign in another. A runner from before runners had owners is the space's, and runs as a shared
  one does.
- **The settings file** is the one place a runner's settings live: the switchboard's address, where the token is
  kept (never the token), the harness and model, the switches below, and what each agent may do. It is TOML, with the
  `version` of its format first: a runner refuses a file written by a newer one instead of guessing at it. It is written whole at every change, so
  a comment typed into it is not kept. It is
  `runner.toml` in Harbor's one folder, which the app's sign-in shares: `~/Library/Application Support/town.harbor.Harbor`
  on a Mac, `~/.config/harbor` on Linux and `%LOCALAPPDATA%\Harbor\config` on Windows (`HARBOR_HOME` moves it).
  Every change to it is made under a lock, so the runner, `harbor runner config` and the app never lose each other's, and a
  file that cannot be read is never written over. `--config <file>` names another, which is how one machine runs a second runner. `harbor runner config show --json`
  describes every setting for a program that draws them. A flag on `harbor runner run` overrides a setting for that run.
- **Folders.** Each agent works in a folder of its own, `~/Harbor/agents/<agent's id>`, and there is no other to choose: put
  there what it is to work on, such as a clone of a repository. A folder that an agent had before this stays where it was, with all that is in
  it, and is the agent's no more: move over what it still needs.
- **The sandbox** is on unless you turn it off. An agent reads and writes its folder, and nothing else of yours. To read a
  file or a folder elsewhere it asks with a tool that Harbor gives it, `read_outside`. You are asked each time, whatever the agent is set to, and on a yes it
  is given a copy, in `~/Harbor/outside`, until its session ends. What it reads without asking is the system, the programs it is started with and how git, ssh and npm are set up. It
  writes besides
  in temporary folders and where its harness keeps its own state, which it reads too. It can never read SSH private keys, cloud
  credentials, browser profiles or Harbor's own files, nor the runner's settings and token file where `--config`
  puts them. (On Linux a token kept in a file is in a folder of its own, which is hidden whole; elsewhere only the files are, so a `--config` in `/etc` or `~/.config` hides nothing a harness needs.) On a Mac this is `sandbox-exec`, and on Linux `bwrap`
  (bubblewrap), which must be installed and allowed to make user namespaces. On a server, use the runner's image
  instead (see the `Dockerfile`): the container is the sandbox, and inside it the runner is root while agents are
  another user, so the runner's settings and token in `/data` are not an agent's to read or change. A machine with none of these runs no agent until
  `harbor runner config set sandbox off` or `--unrestricted` says it may run as you. Windows has no sandbox yet.
  A harness that sandboxes its own commands (Codex does, and Claude Code can) cannot start a second sandbox inside
  the Mac one: turn the harness's own off, or run that runner unrestricted. `harbor runner probe <harness> --sandbox` tries
  a harness inside the sandbox.
- **Tools** are allowed unless `tools` is off (`--no-tools`), which refuses every permission a harness asks for.
- **Its token** is replaced by the runner itself when it has 45 days or fewer left, and the old one revoked.
- **Stopping.** A stopped runner (Ctrl-C, SIGTERM, a closed terminal) closes the tasks it was working as failed and
  takes every harness, and whatever those started, with it. Started with `--parent-pipe` it also ends when its
  standard input closes, which is how an app that starts it makes sure it never outlives the app. One copy of a
  runner runs on a machine at a time. A Mac is kept awake while a task is being worked (`keep_awake`),
  and between tasks too where `stay_awake` says so: `plugged` or `always`.
- `runner --version --json` says the version, the protocol it speaks, where it keeps tokens and which sandbox this
  machine has.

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

Wrong admin tokens are counted per address. Behind a proxy every caller has the proxy's address, so guesses from
anyone would lock out the admin too. Name the proxy in `SB_TRUSTED_PROXIES` (addresses or blocks, such as
`172.16.0.0/12`) and each caller is counted as the address the proxy says it heard from in `X-Forwarded-For`. Name
only proxies that add to that header: from anyone named, the header is believed.

The connection to Postgres is over TLS whenever Postgres offers it, and its certificate is then checked like any
server's. Add `?sslmode=require` to `DATABASE_URL` for a Postgres on another machine, so that one without TLS is
refused, and name its authority's certificates in `SB_DATABASE_CA` when the system does not trust them already: RDS
is signed by Amazon's own, at https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem. See
`crates/switchboard/src/postgres.rs`.

## Watching a switchboard

`SB_METRICS=127.0.0.1:4601` serves `GET /metrics` on that address, in the text format Prometheus reads and most
monitoring tools take (the installer's `--metrics`). It is off until an address is given, is never served where people
reach the switchboard, and needs no token: it names no person, org or message, and a request is counted under the
route it matched (`/v1/tasks/{id}`), never the path that was sent. Each instance reports for itself.

| Metric | What it says |
| --- | --- |
| `sb_http_requests_total{method,route,status}` | Requests. 5xx are the server's faults, 429 are callers past their limit, 401 on `/v1/admin/...` are wrong admin tokens, and 499 is a caller that went away before the answer. |
| `sb_http_request_seconds{method,route}` | How long an answer took, as a histogram. |
| `sb_streams_open{who}` | Streams open now, people's and runners'. `sb_streams_opened_total` counts every one opened. |
| `sb_streams_behind_total` | Times a stream read too slowly and went back to the database for what it missed. |
| `sb_orgs_live` | Orgs with a stream open on this instance now. |
| `sb_listening`, `sb_listens_total`, `sb_listen_heard_timestamp_seconds` | Whether the connection that hears the other instances is up, how often it was made, and when it last heard anything. It is asked every ten seconds, and one that does not hear is made again. |
| `sb_tasks_opened_total`, `sb_tasks_started_total`, `sb_tasks_closed_total{outcome}` | Tasks: an agent was asked, a runner started the turn, and the reply came, as `answered`, `stopped` or `failed`. |
| `sb_task_wait_seconds`, `sb_task_run_seconds` | How long a task waited for a runner to start it, and how long its turn took, as histograms. |
| `sb_audit_out_sent_total{to}`, `sb_audit_out_failed_total{to}`, `sb_audit_out_waiting{to}` | The audit log as it is sent out, to `stdout` or `webhook`: entries sent, tries the place failed (not ones the database did), and entries not yet sent, as this instance last counted them. Only when it is sent somewhere. |
| `sb_db_up`, `sb_db_ping_seconds` | Whether Postgres answered this scrape within two seconds, and how fast, on a connection kept for scrapes: one more than `SB_POOL`. A busy pool shows in `sb_db_waiting`, not here. |
| `sb_db_connections{state}`, `sb_db_waiting` | The pool: `max`, `open` and `idle` connections, and requests waiting for one. |
| `sb_build_info{version,protocol}`, `process_start_time_seconds` | What is running, and since when. |

Worth an alert: `sb_db_up == 0`; `sb_listening == 0` for a minute (what other instances post is not reaching this
one's streams); `sb_db_waiting > 0` for minutes (raise `SB_POOL`, or the database is slow); any steady rate of 5xx;
the 99th percentile of `sb_http_request_seconds` for `POST /v1/messages` above a second; a rising share of
`sb_tasks_closed_total{outcome="failed"}`; `sb_task_wait_seconds` growing, which is runners that are away or
have too much to do; and `sb_audit_out_waiting` above zero for minutes, which is an audit log that is not
arriving where you keep it.

`GET /healthz` says only that the process answers: what restarts a switchboard asks it. `GET /readyz` answers 200
while Postgres answers within two seconds and 503 while it does not, and is what a load balancer or a readiness
probe asks, to send requests elsewhere meanwhile. Neither needs a token.

`SB_LOG=json` (the installer's `--log json`) makes each line the server logs one JSON object, for a log collector:
`timestamp`, `level`, `message` and `target`. A request the server failed is logged as `a request failed` with its
`request_id`, `method`, `route`, `status` and `seconds`; the `request_id` is the `x-request-id` the request was
answered with and the `request_id` of what it wrote in the audit log. Whatever else is logged while a request is
answered has the same id as `span.request_id`. `RUST_LOG=debug` logs more.

The metric names and labels above, and the fields of a JSON log line, are kept from one version to the next as the
protocol is: your dashboards and alerts are built on them. [docs/observability.md](docs/observability.md) has the
settings for Datadog, Prometheus and Grafana, and the OpenTelemetry Collector.

## Asking the identity provider again

With an issuer set (`SB_OIDC_ISSUER`), signing in is the issuer's to allow, and with `SB_OIDC_SESSION` set the
server goes on asking it. At `1h` a person's tokens work for an hour after the issuer last gave them an ID token, and
their app shows a fresh one in the background before the hour is up. Someone taken out at the issuer is out of Harbor
within the hour, with nothing to do here. If the issuer is down, nobody can get a fresh ID token, and within the hour
nobody gets in: the server does not fall back on what it was told before. It is off unless set, because an app that
cannot show a fresh ID token is signed out each time: set it once the apps in use can.

| Setting | Default | |
| --- | --- | --- |
| `SB_OIDC_SESSION` | `off` | How long the issuer's word for a person lasts: `30m`, `1h`, `7d`, from `15m` to `366d`. `off` asks only at sign-in. Set it once the apps in use can show a fresh ID token: one that cannot is signed out each time. |
| `SB_OIDC_RUNNER_SESSION` | `24h` | The same for a person's runners, which work while their owner's app is closed. At least `SB_OIDC_SESSION`, and only with it: set alone, the server says so and does not start. |

The issuer has to give the apps a refresh token (the `offline_access` scope, at most issuers), and a refresh token
there should stop working when the account is disabled, which is what makes this a gate. On a server set this way,
someone made with the admin token and no email cannot get in; give them an email the issuer signs in. The admin
token itself works whatever the issuer does. PROTOCOL.md has the rest under Sessions.

A person here is their account at the issuer, not their email: the first sign-in ties the two. Someone whose email
changes at the issuer is still themself, with nothing to do here. A different account with the same email, such as a
new hire given a leaver's address, is someone else: they are turned away until an admin invites them, and then join as
a new person with nothing of the old one's. When it is the same person with a new account (theirs was made again, or
you moved to another issuer), an admin resets their account here and the next to sign in with their email is them;
the tokens they had, and their runners', are revoked by the reset, so the runners are signed in again. PROTOCOL.md
has this under People.

A runner needs nothing set for any of this. While the issuer's word for its owner is out, it waits and tries again
on its own, and carries on once the owner's app has renewed. An answer it had ready is kept and sent then.

## The audit log

Whatever changes who can get in, or what they may do, is written to an audit log with the change itself: people
added, removed and made admins, sign-ins turned away, invites, tokens made and revoked, runners, and wrong admin
tokens. Each entry says who did it, to what, when, from which address and with which token. Entries are never
changed or deleted. Messages are not in it.

An org's admins read their org's (`GET /v1/audit`). With the admin token you read any org's, and the server's own:

```sh
curl -H "Authorization: Bearer $SB_ADMIN_TOKEN" "$URL/v1/admin/orgs/$ORG/audit?after=0"
curl -H "Authorization: Bearer $SB_ADMIN_TOKEN" "$URL/v1/admin/audit"
```

To keep a copy elsewhere, have the server send it. Nothing is sent until you ask:

| Setting | What it does |
| --- | --- |
| `SB_AUDIT_STDOUT=on` | Prints every entry with the server's logs, one JSON object a line with `"target": "audit"`, for the collector that already reads them. |
| `SB_AUDIT_WEBHOOK=https://…` | Posts every entry there as a JSON array, in each org's order, again and again until it is taken: Datadog's, Splunk's or Elastic's intake, or a service of your own. `SB_AUDIT_WEBHOOK_HEADERS` holds the key it asks for, as `Name: value`. |
| `SB_AUDIT_KEEP=400d` | Deletes entries older than that, once they have been sent everywhere named above. Without it every entry is kept. |

The installer has them as `--audit-stdout`, `--audit-webhook`, `--audit-webhook-header-file` and `--audit-keep`, and
keeps them through upgrades. `switchboard audit export --day 2027-01-04`, run on the server's machine, prints a
day's entries as the same lines, for a file kept where nothing can change it. A place is sent the whole log from its
first entry, and an entry at least once: each has an `id` to tell a second copy by.
[docs/observability.md](docs/observability.md#the-audit-log) has the settings for Datadog, Splunk and collectors, and
[PROTOCOL.md](PROTOCOL.md#the-audit-log) lists what an entry holds, every action, and exactly what is sent.

You can also read it yourself: ask again with `after=` set to the last `seq` you have. Entries are numbered with
no gaps, so nothing is missed.

## Usage reports

A switchboard says nothing to its makers unless you turn that on. With `SB_TELEMETRY=on` (the installer's
`--telemetry on`) it sends one report a day: its version, its system and a few rough counts such as `6-20` people,
under a random id. Never a name, an email, a message or an address. `switchboard telemetry show` prints the report,
`GET /v1/version` says whether a server sends one, and [docs/telemetry.md](docs/telemetry.md) lists every field.

## Harbor in an editor

`harbor acp` makes Harbor an agent in any editor that speaks ACP. The editor starts it and talks ACP on stdio; it
turns each prompt into a message to a Harbor agent and plays that agent's turn back as ACP updates. The agent runs
wherever its runner is, on whatever harness that runner uses.

```
editor ──ACP──► harbor acp ──HTTP + WebSocket──► switchboard ──► runner ──ACP──► harness
```

It acts as whoever `harbor login` signed in, so no token goes in the editor's settings. For Zed, in `settings.json`:

```json
"agent_servers": {
  "Harbor": { "type": "custom", "command": "harbor", "args": ["acp", "--agent", "fox"] }
}
```

An editor that does not find `harbor` is given its whole path, which `which harbor` prints. `HARBOR_URL` and
`HARBOR_TOKEN` (a person's token) stand in for a sign-in, `HARBOR_AGENT` for `--agent`, and `--config <path>` takes the
address and the token from a `.harbor.json` instead of either.

`harbor-acp`, a download of its own, is the same thing for an editor already set up with it. It knows nothing of
`harbor login`: it reads `--url` and `--agent`, or those variables, or `.harbor.json` in its working directory or where
`--config` (or `HARBOR_CONFIG`) says.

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
just test     # cargo nextest run --workspace, after starting `just test-db`: Postgres in memory on 127.0.0.1:54330,
              # in which each test makes a database of its own
```

They are few and fast, and stay so:

- A test is there for something that matters and that no other test covers. Before adding one, look for one that is
  nearly it, and add a line to that instead. When two show the same thing, one goes.
- Check a thing once, at the lowest level that shows it. What a unit test shows is not shown again through a server.
- Nothing waits on a clock when it could wait on what it is waiting for, and what is measured once is measured by hand
  and written in the pull request, not run by CI for ever.
- What a change adds to the time `just test` takes is part of the change.

On Linux those of `harbor setup` run an agent in the sandbox, so bubblewrap must be installed and allowed to start.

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
- **Asks can be paused.** While the admin has paused asks in an org, any post that would open a task is refused
  with 423 and the admin's reason. Replies owed still close their tasks, and nothing about an agent changes. A pause
  can leave each person the agents on their own computers (`only_own`), and stop messages to others and invites.
- **A person's machine takes asks from that person.** A runner with an owner refuses, with 403, a message from
  anyone else that would open a task for one of its agents. Reading is not limited by this. Every runner a
  switchboard makes has an owner, who may make it shared with the org (`open_to_org`), which is said once as it is made. A shared runner takes everyone's
  asks once it has connected saying it runs on API keys alone (`keys_only`), so a runner from before that, which
  would run on its owner's sign-in, is never asked by anyone else.

## Not in this pass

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
