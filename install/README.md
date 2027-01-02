# Your own computer

`computer.sh` makes your own Mac or Linux computer a home for an agent, and ends with one you can talk to:

```sh
sh harbor-install-computer-<version>-linux.sh   # a release's own: computer.sh here pins the one before
```

It is run as you, not as root. It puts Node (unless you have 22 or later), the runner and the command `harbor` in
`~/.local/share/harbor`, links `~/.local/bin/harbor` to it, and runs `harbor setup`: you sign in or sign up, it finds a
Claude Code, Codex or other harness that answers, has your computer start the runner when you log in, and makes the
agent. The runner and its agents run as you, in the sandbox, so an agent can use the plan you are signed in to. On
Linux it asks for sudo only if the sandbox, bubblewrap, is not there or not allowed to start.

Run again it leaves alone what is well; a later release's puts its own version in place and starts the runner anew.
`harbor update` does that by itself (see Bringing a machine up to date).
To take it off: `harbor setup --remove`, `harbor runner logout`, then delete those two.

`--try` puts only the command there and runs `harbor try`: no Node, no sandbox, no sudo, and nothing keeps running. This is
what `curl -fsSL https://harbor.town/try | sh` does. `harbor update` keeps it that way, until
`harbor setup` makes it a home for agents. A computer that has Harbor already is left as it is.

Windows has no sandbox, so there is none of this for it yet: its Linux (WSL) can be used, or the next part.

A release has it as `harbor-install-computer-<version>-linux.sh`. The Mac's programs are signed with the Harbor app's
release, so the Mac's is among that release's files, pinned with `pins.sh --mac`. `sh install/test-computer.sh` tests it.

# Adding a machine

For a server, or any machine whose agents are to have a user of their own. One file makes it a Harbor runner:
`install.sh` on Linux, `install.ps1` on Windows. Download it, read it, and run it:

```sh
sudo sh install.sh --url https://switchboard.example
```

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1 -Url https://switchboard.example
```

It shows a short code and a page to type it into, in a browser on any machine, and the machine is then a runner of
the person who typed it. The machine needs no open port: it only calls out.

With a code from "Add a machine" in the Harbor app, nothing is typed anywhere. This needs the installer of a release
from 0.2.4 on (see below):

```sh
sudo sh install.sh --url https://switchboard.example --code harbor_e_…
```

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1 -Url https://switchboard.example -Code harbor_e_…
```

The machine is then a runner of whoever asked for the code, under the name they gave it there. A code works once, and
for some minutes, and adds one machine: it is no token, and what it gives the machine is a runner's token of its own.

Every release has its own installers among its files, pinned to that release's runner and listed in its
`SHA256SUMS`: `harbor-install-<version>-linux.sh` and `harbor-install-<version>-windows.ps1`. The two files here
pin the release before.

## What it does

Each file begins by saying what it does, step by step, and is short enough to read whole. In brief:

- It names every file it downloads with its SHA-256: the runner, from `dl.harbor.town`, and Node, from
  `nodejs.org`. A download that is not the pinned file is refused and nothing of it is kept. So one version of the
  installer always puts the same programs on a machine.
- `--dry-run` (`-DryRun`) prints the plan (each address, SHA-256 and folder) and changes nothing.
- A second run changes only what is not yet as it should be, and says `changed      nothing` when that is nothing.
- A machine that is signed in stays signed in as it is: a token handed to it is refused, not dropped. To move a
  machine, sign it out first (`harbor runner logout`).
- It ends with the runner running, or with an error: a runner that stops as soon as it starts is not reported as started.
- On Windows the settings folder is open to the system account and administrators alone, and a folder someone else
  made there first is refused.
- It never prints or stores a token or a code itself. With `--token-stdin` (`-TokenStdin`), for a runner made
  already, the token is read from standard input and handed to `harbor runner login`. A code goes to `harbor runner login` by
  standard input too. Given with `--code`, though, it is on the installer's own command line: other users of the
  machine can read it while that runs, and the shell's history and sudo's log keep it. It works once and for some
  minutes, so what they keep is a spent code. Where even that must not be, `--code-stdin` (`-CodeStdin`) takes it
  from standard input.
- A machine that is signed in already uses no code: the same line run again finishes what an earlier run began.
- On Linux it checks that the sandbox works for the user the agents run as, and stops if it does not.

| | Linux | Windows |
| --- | --- | --- |
| Programs | `/opt/harbor`, with `runner` and `harbor` in `/usr/local/bin` | `C:\Program Files\Harbor`, `harbor` on the Path |
| Settings and token | the home of the user `harbor` | `C:\ProgramData\Harbor`, closed to all but administrators |
| Runs as | the user `harbor`, agents in a sandbox | the system account; agents only with `-Unrestricted`, unsandboxed |
| Starts with the machine | the systemd service `harbor-runner` | the scheduled task `HarborRunner` |

It does not give the machine a key for any model, and a new machine is signed in to nothing, so a harness there needs
a key (or a sign-in of its own, made as the runner's user). On Linux give the runner its key with `sudo -H -u harbor
harbor runner key set claude`, which reads the key from standard input and keeps it in a file only `harbor` reads; the agents
in the sandbox cannot. Or put it in `/etc/harbor/keys.env`, as a line such as `ANTHROPIC_API_KEY=...`, readable by
root alone, and restart `harbor-runner`. On Windows `harbor runner ...`, as an administrator, is on this runner's
settings, so `harbor runner key set claude` keeps it there. A kept key is taken up at an agent's next task, with no
restart. Until there is one, an agent answers that its harness is not signed in, and how to give it a key.

## Keeping it true

- `sh install/pins.sh --check` compares the pinned SHA-256s with the lists the publishers serve.
- `sh install/pins.sh 0.2.4` pins another release in both files. Do it after a release is out, and read the diff.
  A release pins its own installers the same way, from its own list of checksums (`pins.sh --from`, in
  `.github/workflows/release.yml`).
- `sh install/test.sh` and `install/test.ps1` test an installer on the machine they run on, which they change: a dry
  run changes nothing, a file with another SHA-256 is refused, the pinned programs are installed, a second run
  changes nothing, a sign-in that fails is an error, and a real harness starts in the sandbox.
  `.github/workflows/install.yml` runs them on Ubuntu (x86 and arm), Windows, and containers of Debian, Amazon
  Linux, Fedora and Rocky Linux. `just install-test debian:13` runs one in a container here.
- The sign-in that works and the service it starts need a switchboard, and are tested in the lab
  (`infrastructure/lab`), not yet in CI.

# Bringing a machine up to date

A switchboard, a server's runner and a person's own computer are brought up to date the same way: the installer of the
release they are to become is run again. It keeps every setting, sign-in, token and agent, and changes nothing where
all is as it leaves it. From 0.4.3 the command does it:

```sh
harbor update --check          # what is here, and what is newest
harbor update                  # the newest release
harbor update --to 0.4.3-rc.1  # one release, or a candidate for one
```

It reads the newest version from latest.json at dl.harbor.town, which Harbor signs, downloads that release's installers
for what is on this machine, and runs them, with sudo where they need root (on Windows, from a terminal opened as an
administrator): the switchboard first, then the runner. A machine from before 0.4.3 is brought up by the line that
installed it, run again. A switchboard that runs from a registry of your own needs the new image there, named with
`--image`. A Mac takes releases of the app, and no candidates.

- **Order across machines**: the switchboard first, then the runners and the apps. A switchboard answers the runners and
  apps of the releases before it, from 0.4.2 on; a runner is not promised an older switchboard.
- **Before a switchboard**: take a backup of its database. The newer one changes the database as it starts.
- **Going back** is not an update: an older release is not promised to read what a newer one wrote, and `harbor update`
  refuses it. Restore the backup from before, and install the older release on it.
- **A runner's turns** end when it is replaced, and the agent says so to whoever asked. A machine that is up to date
  already keeps its runner, and its turns.
- **Before 0.3.0** a runner's settings were another file (`runner.json`), which nothing reads now: sign that runner in
  anew.
- A container (Helm, the images) is brought up to date by its tag, and the Harbor app by its own download.

What a release may change, so that this stays true, is in [CLAUDE.md](../CLAUDE.md).

# Running a switchboard

One file runs a switchboard on a Linux machine of your own: `switchboard.sh`. It needs Docker with its compose
plugin, root, and a Postgres of yours (18 or newer) that the machine can reach, such as Amazon RDS. Write the
database's address in a file, download the installer, read it, and run it:

```sh
sudo sh switchboard.sh --database-url-file /root/database-url --domain switchboard.example.com \
  --org acme --admin ann@example.com
```

With no options, at a terminal, it asks instead: whether this is a trial or for a team, the name, the database, how
people sign in, the organization and its first admin. It checks each answer, shows the plan, changes nothing until you
say yes, and prints the options that say the same. A machine that has a switchboard is changed by options.

It ends with the switchboard answering at `https://switchboard.example.com`, an organization `acme`, and an invite
for its first admin. Every release from 0.3.0 on has its own among its files, naming that release's image:
`harbor-install-switchboard-<version>-linux.sh`. A release candidate's runs the candidate's image until the version
is released, and says so. `curl -fsSL https://harbor.town/install/switchboard | sh` downloads the one the site offers
and runs it, passing on whatever it is given.

- It keeps everything in `/opt/harbor-switchboard`, which only root can read: `compose.yaml`, which it writes anew
  each run, and `secrets.env`: the admin token, made on the machine, and the database's address. Neither is
  printed.
- The switchboard is `ghcr.io/harbor-town/switchboard` at the version the file pins.
- The database is yours, and no run assumes one. `--database-url-file` names a file whose one line is its address,
  `postgres://user:password@host:5432/database`. It is reached over TLS with its certificate checked
  (`sslmode=require` is added to an address that names no `sslmode`), by the public authorities or the one in
  `--database-ca`. For an address at `rds.amazonaws.com`, Amazon's own authorities are downloaded and used.
  `--database-here` is for trying it out: Postgres in a container on the machine, kept in a Docker volume that
  nothing backs up.
- It listens on the machine alone, `127.0.0.1:4600`, in plain HTTP. With `--domain` Caddy serves it over HTTPS:
  with a certificate from Let's Encrypt, or your own (`--cert`, `--key`) for a name only your network knows, and
  on one address alone (`--bind`), such as the machine's address on your VPN.
- `--issuer` and `--audience` name the OpenID Connect issuer your people sign in at. With neither, people join by an
  invite link. `--ca-bundle` is for an issuer whose certificate is from a CA of your own.
- `--join acme` lets everyone the issuer signs in join `acme`, as a member and with no invite, so who may is chosen at
  the issuer alone. It is for an issuer of your own: at one where anyone can have an account, anyone could join.
- `--org` makes an organization, which needs no admin yet. `--admin`, now or on a later run, adds one. With an issuer
  they sign in with that email, and nothing is sent to them; without one an invite link is printed once, and the
  person that makes the invite, `setup`, is left with no token.
- Admins are also added on the machine at any time, where there is an issuer:
  `sudo harbor admin add ann@example.com --org acme`. It can be run again with the same emails, as a
  deploy does. With no issuer, run the installer again with `--admin`, which prints an invite link. From elsewhere, `POST /v1/admin/orgs/{id}/allowed` with the server's admin
  token does the same (PROTOCOL.md, Admin).
  The switchboard is asked what it has first, so a run that stopped part way goes on where it stopped.
- `harbor`, which it puts in `/usr/local/bin`, hands the switchboard's own commands to its container:
  `harbor help` lists them. It is the same program the runner's installer puts there, kept at
  `/opt/harbor-command/harbor`: a machine with both has one, the newer. Where sudo does not look in `/usr/local/bin`
  (Fedora, Amazon Linux), or where the machine has another program called `harbor`, which is left alone, give that
  whole path. Where the program does not start (a system with an older C
  library) or the image is from before 0.4.2, it is a short script that does the switchboard's own commands alone.
- To try one out with no address yet, `--database-here --org acme --admin ann@example.com` is enough: the invite's
  link is then for the Harbor app on that machine, or on yours through the `ssh -L` line it prints.
- `--metrics 127.0.0.1:4601` serves what the switchboard counts at `http://127.0.0.1:4601/metrics`, for your
  monitoring to read (the README's Watching a switchboard lists it). It needs no token, so give it an address only
  your monitoring reaches.
- `--log json` has the switchboard log one JSON object a line, for a log collector to read from Docker
  (docs/observability.md has the collectors' settings). `--log text` goes back to lines for a person.
- `--audit-stdout on` prints every entry of the audit log among those lines, for the same collector.
  `--audit-webhook URL` posts every entry to your log service or SIEM instead, or as well, until it is taken, and
  `--audit-webhook-header-file FILE` gives the header it asks for, such as `DD-API-KEY: …` on FILE's one line: it is
  kept with the secrets, so delete FILE after. `--audit-keep 400d` deletes entries older than that once they are
  sent. `off`, `none` and `forever` take each back. docs/observability.md has the addresses for Datadog and others.
- `--connection-origins https://tools.example.com` lists the addresses, separated by commas, that your organization's
  admins may connect extensions and modules at. The switchboard calls no other, and none until you give it.
  `--connection-origins none` takes it back.
- `--telemetry on` has the switchboard send its makers one usage report a day: version, system and rough counts,
  under a random id, and never a name, an email or a message. It is off unless you give it, and `--telemetry off`
  stops it. `sudo harbor telemetry show` prints the report (docs/telemetry.md).
- `--dry-run` prints the plan and changes nothing. A second run keeps every setting and secret, changes only what
  is said, and says `changed      nothing` when that is nothing. A newer installer run on the same machine starts
  the newer switchboard, which applies its own changes to the database.
- `--help` lists every option.

## Backing it up, and getting it back

Everything a switchboard knows is in its Postgres: the organizations, the people and their roles, every message and
task, and the tokens people and runners are signed in with (as hashes). The machine it runs on holds nothing that
cannot be made again. So backing up a switchboard is backing up that database, and getting one back is pointing a new
switchboard at the database restored.

**What to back up**

- **The database.** With one of your own, use what it offers: on Amazon RDS, automated backups with point-in-time
  recovery, and a snapshot before each upgrade. Anywhere, `pg_dump` works while the switchboard runs. Give it the
  database's address without the password, which it then asks for:

  ```sh
  pg_dump --format=custom --file=switchboard.dump --dbname "postgres://switchboard@db.example.com:5432/switchboard"
  ```

  To run it on a timer, keep the password in a [`.pgpass` file](https://www.postgresql.org/docs/current/libpq-pgpass.html)
  and never on the command line, which everyone on the machine can read. The address the switchboard uses is in
  `/opt/harbor-switchboard/secrets.env`. A dump holds every message and every token's hash: keep it as you keep
  the database.
- **`--database-here`** keeps its Postgres in the Docker volume `harbor-switchboard_db`, which nothing backs up and
  which is lost with the machine. It is for trying a switchboard out. To keep what is in one:

  ```sh
  docker compose -p harbor-switchboard exec -T db pg_dump -U postgres --format=custom switchboard > switchboard.dump
  ```

- **The options you ran the installer with**, which are in `/opt/harbor-switchboard/settings.env` and hold no
  secret, and your own certificate and key if you gave `--cert`. `secrets.env` beside it holds the admin token and
  the database's address. The token need not be kept: a new machine makes its own, and the old one stops working.

**Getting it back on a new machine**

1. Restore the database: from a snapshot or to a point in time, as your database does it, or from a dump into an
   empty database on Postgres of the same version or newer:

   ```sh
   pg_restore --no-owner --dbname "postgres://switchboard@db.example.com:5432/switchboard" switchboard.dump
   ```

2. Write the restored database's address, with its password, as the one line of a file that only root can read
   (here `/root/database-url`), and run the installer of **the same release as before or a newer one**, with the
   options you ran it with before:

   ```sh
   sudo sh switchboard.sh --database-url-file /root/database-url --domain switchboard.example.com
   ```

   A switchboard older than the one that last used the database refuses to start on it.
3. Point the name (`switchboard.example.com`) at the new machine. Everyone who was signed in when the backup was
   taken still is, and every runner too: their tokens came back with the database. Nothing is made again, so no
   `--org` or `--admin` is needed.

**What a restore takes back.** A database restored to an earlier time has nothing from after it: messages, people
who joined, and tokens made since, so whoever signed in since signs in again. Someone removed since is back, and is
removed again. An app that stayed open across such a restore has not been tested yet: have people quit and open it
again, and restore to the latest point you can.

**Try it before you need it.** Restore a backup into a spare database, start a switchboard on it with
`--listen 127.0.0.1:4700` on a spare machine, and read a conversation. A backup nobody has restored is a hope.

`sh install/test-switchboard.sh` tests it on the machine it runs on, which it changes: a dry run changes nothing,
bad settings are refused, the switchboard answers, the secrets are root's alone and unprinted, Caddy serves it with
a certificate given, the invite makes the first admin, and a second run changes nothing. Against a switchboard from
0.2.6 on it also checks that an organization can have its admins added later, that a run goes on from one that stopped before it kept what it made, and that a Postgres of
the company's own is reached over TLS by its own authority's certificate.
`install/test-guide.py` answers the questions at a terminal, on a fresh machine too.
`.github/workflows/install.yml` runs both on Ubuntu, and `release.yml` runs them on each candidate, x86 and arm.
