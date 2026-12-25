# Keys for the harnesses, read from a git-ignored .env here or in the folder above: OPENAI_API_KEY, GEMINI_API_KEY,
# ANTHROPIC_API_KEY.
set dotenv-load := true

db_url := "postgres://harbor:harbor@127.0.0.1:54329/switchboard"
pg := "harbor-switchboard-pg"
test_pg := "harbor-switchboard-test-pg"

# Start Postgres 18 in Docker (plain `docker run`, so no compose plugin is needed).
db:
    docker start {{pg}} 2>/dev/null || docker run -d --name {{pg}} -e POSTGRES_USER=harbor -e POSTGRES_PASSWORD=harbor -e POSTGRES_DB=switchboard -p 127.0.0.1:54329:5432 -v {{pg}}:/var/lib/postgresql postgres:18 -c max_connections=300 -c shared_buffers=1GB

# Postgres for the tests alone, on 127.0.0.1:54330: in memory and never flushed to disk, which nothing of a test needs
# and which costs it time. `just test` starts it; a restart empties it. Waits until it takes connections.
test-db:
    docker start {{test_pg}} >/dev/null 2>&1 || docker run -d --name {{test_pg}} -e POSTGRES_USER=harbor -e POSTGRES_PASSWORD=harbor -p 127.0.0.1:54330:5432 --tmpfs /var/lib/postgresql:rw,size=4g postgres:18 -c max_connections=300 -c shared_buffers=512MB -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
    for i in $(seq 1 60); do docker exec {{test_pg}} pg_isready -q -U harbor -h 127.0.0.1 && exit 0; sleep 0.5; done; echo "the test Postgres did not start" >&2; exit 1

# Throw the database away and make an empty one. The server applies the schema when it starts.
db-reset:
    docker exec -i {{pg}} psql -U harbor -q -d postgres -c 'DROP DATABASE IF EXISTS switchboard WITH (FORCE)' -c 'CREATE DATABASE switchboard'

# Write crates/switchboard/src/schema.rs from the migrations, applied to a scratch database. Run it after adding a
# migration; a test fails until you do. Needs diesel_cli: cargo install diesel_cli --no-default-features --features postgres-bundled
schema:
    docker exec -i {{pg}} psql -U harbor -q -d postgres -c 'DROP DATABASE IF EXISTS sb_schema WITH (FORCE)' -c 'CREATE DATABASE sb_schema'
    for f in migrations/*.sql; do docker exec -i {{pg}} psql -U harbor -q -v ON_ERROR_STOP=1 -d sb_schema < $f || exit 1; done
    diesel print-schema --database-url postgres://harbor:harbor@127.0.0.1:54329/sb_schema > crates/switchboard/src/schema.rs
    docker exec -i {{pg}} psql -U harbor -q -d postgres -c 'DROP DATABASE sb_schema WITH (FORCE)'

psql:
    docker exec -it {{pg}} psql -U harbor -d switchboard

# Run the switchboard on 127.0.0.1:4600.
serve:
    DATABASE_URL={{db_url}} cargo run --release -p switchboard --bin switchboard

# Make an org, a person and a runner, and save their tokens to .harbor.json.
init org="demo":
    cargo run -q --release -p switchboard --bin harbor -- init --org {{org}}

# The command-line client: `just harbor agent fox`, `just harbor send fox hello`, `just harbor tokens`, `just harbor rotate`.
harbor *args:
    cargo run -q --release -p switchboard --bin harbor -- {{args}}

# Harbor as an ACP agent, the way an editor starts it. Reads .harbor.json, or HARBOR_URL, HARBOR_TOKEN and HARBOR_AGENT.
acp *args:
    cargo build -q --release -p harbor-acp && ./target/release/harbor-acp {{args}}

# Check harbor-acp as an editor would use it: the runner's probe is the ACP client, and a runner must be hosting the agent.
probe-harbor agent="fox" *args:
    cargo build -q --release -p harbor-acp -p runner && ./target/release/runner probe "./target/release/harbor-acp --agent {{agent}}" {{args}}

# Run the runner for the agents in .harbor.json's org. harness: what an agent that names none of its own runs on: mock, claude,
# codex, gemini, opencode, or a command line.
# `--model M` asks the harness for one of the models it lists.
runner harness="mock" *args:
    cargo build -q --release -p runner && ./target/release/runner run --harness "{{harness}}" {{args}}

# Check a harness without a switchboard: handshake, session, one prompt.
probe harness="mock" *args:
    cargo build -q --release -p runner && ./target/release/runner probe "{{harness}}" {{args}}

# Probe every harness the runner knows.
probe-all:
    cargo build -q --release -p runner
    for h in mock claude codex gemini opencode; do ./target/release/runner probe $h || true; done

# Load a running switchboard through its API: `just load --orgs 1 --posters 32 --subs 100 --secs 5`.
load *args:
    cargo run --release -p bench --bin load -- {{args}}

# Check a running switchboard against the protocol: `just conformance http://127.0.0.1:4600`. Reads SWITCHBOARD_ADMIN_TOKEN.
conformance url *args:
    cargo run -q --release -p switchboard-conformance -- {{url}} {{args}}

# Every test in the workspace, each on a database of its own in `just test-db`'s Postgres. The runner's and
# harbor-acp's tests start test-switchboard as a program (see harbor_sdk::testing), so it is built first: nextest
# builds only the tests. How many run at once is in .config/nextest.toml.
test *args: test-db
    cargo build -q --locked -p switchboard --features testing --bin test-switchboard
    cargo nextest run --workspace --locked {{args}}

# Format the workspace (rustfmt.toml).
fmt:
    cargo fmt --all

# Formatting and clippy, with any warning an error. Needs no database.
lint: fmt-check clippy

# Whether every file is formatted as `just fmt` leaves it.
fmt-check:
    cargo fmt --all --check

clippy:
    cargo clippy --workspace --all-targets --locked -- -D warnings

# What CI runs on a pull request (.github/workflows/check.yml). Needs Docker, for `just test-db`.
check: lint test

# The installers (install/), the runner's and the switchboard's: lint the shell, and compare the pins with what their publishers serve.
install-check:
    shellcheck install/*.sh
    sh install/pins.sh --check

# Test install.sh in a fresh container of a distribution: `just install-test debian:13`. See install/README.md.
install-test image="ubuntu:24.04":
    docker run --rm --privileged -v "$PWD/install:/src/install:ro" {{image}} sh /src/install/test.sh --container
