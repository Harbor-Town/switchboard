# Contributing

Thanks for looking. This repository is two things: `PROTOCOL.md`, the switchboard protocol, and one implementation of
it, with a runner and a few clients. A change to what a client can rely on is a change to the protocol, so it starts
there.

## Setting up

You need Rust (stable), Docker, [just](https://github.com/casey/just) and
[cargo-nextest](https://nexte.st). Node is needed only to probe the real harnesses.

```
just db       # Postgres 18 in Docker on 127.0.0.1:54329
just test     # every test in the workspace; each makes a database of its own in that Postgres
```

`just serve` runs the server on 127.0.0.1:4600, and the README's "Try it" walks through an org, an agent and a turn.

## Where a test goes

- **The protocol.** `crates/conformance` is the conformance suite: it talks only HTTP and the WebSocket stream, and
  runs against any server. A case there checks what `PROTOCOL.md` promises (statuses, shapes, order, who may read
  what) and never the words of an error. `just test` runs every case against this server, each on a server of its
  own. If your change is something a client could see, it needs a case here.
- **This server.** `crates/switchboard/tests` holds what only this implementation does: its schema and database,
  rate limits and pings, more than one instance on one database, its own error wording, and the `harbor` command
  line.
- **Units.** Next to the code, in `#[cfg(test)]` modules.

Each conformance case makes an org of its own with a fresh slug, so cases run side by side on one server and must not
assume they are alone on it. List a new case in `crates/conformance/src/cases/mod.rs`; a case left out is dead code,
and the build warns of it.

## Checking another server

```
SWITCHBOARD_ADMIN_TOKEN=... cargo run -p switchboard-conformance -- https://switchboard.example.com
```

The admin token comes from the environment, never a flag. Every case leaves its org behind, so point it at a server
you can throw away. The usual test-harness arguments work after the URL: a name to run only matching cases,
`--list`, `--exact`, `--test-threads N`.

## Style

- **Do not run `cargo fmt`.** The code is formatted by hand, with long lines; match the code around your change.
  Reformatting a file buries the change in the diff.
- The build should have no warnings: `cargo build --workspace --all-targets`.
- Names and comments say what a thing is or does, in plain words. Test names are sentences about the behavior.
- Keep changes small and on one subject. A change to the protocol updates `PROTOCOL.md`, the conformance suite and
  the server in the same pull request.

## Pull requests

Open an issue first for anything larger than a fix, so we can agree on the shape before you write it. A pull request
says what changes for a client, if anything, and how you checked it.

## Licence

The switchboard is licensed under the GNU Affero General Public License, version 3 only (`AGPL-3.0-only`); see
`LICENSE`. By sending a contribution you agree that it is licensed under the same terms.

## Security

Please don't open a public issue for a vulnerability. See `SECURITY.md`.
