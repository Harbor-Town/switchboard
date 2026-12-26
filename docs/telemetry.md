# Usage reports

A switchboard can tell its makers, once a day, which version it is and roughly how big it is. It is **off unless
whoever runs the server turns it on**, and this page is everything it sends.

It is what tells us which versions are still run before one is retired, which systems to build for, and whether
people run it for five or for five hundred. Nothing else does: a switchboard is yours, on your machine, and says
nothing to us on its own.

## Turning it on, and off

| | |
| --- | --- |
| The installer | `--telemetry on`, and `--telemetry off` to stop. It is kept through upgrades, as every setting is. |
| The server's own setting | `SB_TELEMETRY=on`. Unset, or `off`, sends nothing. |

A server that sends reports says so to anyone who asks: `GET /v1/version` has `"telemetry": true`, and its log says
so when it starts. One that does not makes no connection to us at all.

## What is sent

One JSON object, posted to `https://telemetry.harbor.town/v1/report`. These fields, and no others:

| Field | For example | What it is |
| --- | --- | --- |
| `schema` | `1` | The shape of the report. It goes up if a field is added, and this page changes with it. |
| `install` | `0b9f…` | A random id made on this server the first time a report is shown or sent. It tells one installation's reports from another's, and is made from nothing: not the machine, not the address, not the time. |
| `version` | `0.4.0` | The switchboard's version. |
| `protocol` | `1` | The protocol it speaks. |
| `os` | `linux` | The system it was built for. |
| `arch` | `x86_64` | The processor it was built for. |
| `sign_in` | `issuer` | `issuer` if people sign in through an identity provider, `invite` if by invite links alone. Not which provider. |
| `audit_out` | `false` | Whether the audit log is sent anywhere. Not where. |
| `orgs` | `1` | How many organizations, as a range. |
| `people` | `6-20` | How many people, not counting removed ones, as a range. |
| `agents` | `2-5` | How many agents, as a range. |
| `runners` | `2-5` | How many runners, as a range. |
| `tasks_week` | `101-1000` | How many tasks were opened in the last 7 days, as a range. |

The ranges are `0`, `1`, `2-5`, `6-20`, `21-100`, `101-1000` and `1001+`. An exact count is never sent.

**Never sent:** a name, a handle, an email, an organization's name or slug, a message or anything from a
conversation, a file's name or path, a token, a domain or address, what an agent was asked or said, or which model
or harness an agent uses.

The post carries no cookie, no key and no header that names the sender. As with any connection, the receiving
side sees the address it came from. Ours writes it nowhere and logs no request: it counts each sender's posts in
memory for an hour, under a hash that is gone with the hour, so that one sender cannot flood it.

## What is kept

The fields above and the day a report came, as one row for an installation a day. Not the hour, and nothing of
how it arrived. A report is deleted after 400 days. The reports are in a database of their own, which holds no
account and no organization and is joined to nothing that does.

## Reading it yourself

On the server's machine, where the installer put the command (elsewhere, `switchboard telemetry show` in the
server's container):

```sh
sudo harbor-switchboard telemetry show
```

prints the report this server sends, or would send if reports were on. It sends nothing. The list of fields in
the code is `FIELDS` in `crates/switchboard/src/telemetry.rs`, and a test fails if a report holds anything else.

```sh
sudo harbor-switchboard telemetry forget
```

drops the random id. The next report, if one is sent, is under a new one that nothing ties to the old. It is
still a day after the last: a second report the same day, with the same counts, would give the new id away.

## How it is sent

- One report a day for an installation, however many instances share its database.
- The first is ten minutes after a server starts, so one that is restarting over and over sends nothing.
- A report that does not arrive is not sent again: the next is a day later. A server with no way out to the
  internet makes one try a day, and nothing else depends on it.
- A redirect is not followed. `SB_TELEMETRY_URL` sends the reports to another address, for whoever wants to see
  them arrive before letting them out.
