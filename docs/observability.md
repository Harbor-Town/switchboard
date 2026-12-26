# Watching a switchboard with your own tools

A switchboard offers two things to whatever you already watch your servers with, and both are off until you ask:

- **Metrics**, at `GET /metrics` on an address of its own, in the text format Prometheus reads (`SB_METRICS`, or the
  installer's `--metrics 127.0.0.1:4601`). They name no person, org or message. The README lists them under
  "Watching a switchboard", with what is worth an alert.
- **Logs**, as one JSON object a line on standard output (`SB_LOG=json`, or the installer's `--log json`). Under
  Docker they are what `docker logs` shows, so a collector that reads containers' logs has them. A line has
  `timestamp`, `level`, `message` and `target`. A request the server failed has its `request_id` beside them, and
  whatever else was logged while a request was answered has it as `span.request_id`. Logs can name
  people: an email that was refused at sign-in, for one.

Nothing here sends anything anywhere. Your collector comes to the switchboard, and the settings below are all it
needs. The metric names, their labels and the fields of a log line are kept from one version to the next.

The audit log, of who changed who can get in, is a third thing, and the one a switchboard does send when asked:
see [The audit log](#the-audit-log) below.

## Datadog

The Agent's OpenMetrics check reads the metrics. In `conf.d/openmetrics.d/conf.yaml`:

```yaml
instances:
  - openmetrics_endpoint: http://127.0.0.1:4601/metrics
    namespace: harbor
    metrics:
      - sb_.+
      - process_start_time_seconds
```

They arrive as `harbor.sb_db_up`, `harbor.sb_http_requests.count`, `harbor.sb_task_wait_seconds.bucket` and so on:
Datadog drops `_total` from a counter and adds `.count`. Datadog bills them as custom metrics, and each bound of a
histogram is one: `harbor.sb_http_request_seconds.bucket` alone is eleven for every route and method that was asked
for. They carry the labels, the endpoint and the Agent's host, and no `service`, unless the instance is given one
under `tags`.

For the logs, turn on `logs_enabled: true` in `datadog.yaml` and tell the Agent which container to read. It finds
one by its image's short name, so in `conf.d/harbor.d/conf.yaml`:

```yaml
ad_identifiers:
  - switchboard
logs:
  - service: switchboard
    source: harbor
```

The same can be a label on the container, `com.datadoghq.ad.logs: '[{"source": "harbor", "service": "switchboard"}]'`.
A `type: docker` entry with only a `name` is not enough: the Agent takes it and reads nothing ("has no container
identifier" in its own log). Either way the Agent reads every container of that image on the machine, so a second
switchboard there is read too, and one without `SB_LOG=json` arrives as lines Datadog cannot open. An Agent that runs in a container needs `/var/run/docker.sock` and
`/var/lib/docker/containers` given to it, read-only, as Datadog's own instructions for Docker say.

Datadog reads `timestamp`, `level` and `message` from a JSON line by itself: a `WARN` line is `status:warn` there,
and the rest of the line is under `@`, as in `@target:audit` or `@audit.action:person.added`.

On Kubernetes the same two go on the pod as annotations (`ad.datadoghq.com/switchboard.checks` and
`ad.datadoghq.com/switchboard.logs`).

### A dashboard and monitors to start from

[docs/datadog](datadog) has both, for metrics that arrive under the names above (`namespace: harbor`):

- `dashboard.json`: whether it is well, requests, agents' tasks, streams, the database and the audit log, for one
  host or all. In Datadog make a new dashboard, open its settings menu, choose "Import dashboard JSON" and paste it.
- `monitors/`: one file for each thing worth waking someone for: the database away, instances that do not hear each
  other, requests waiting for the database, failures, an audit log that is not arriving, tasks that no runner
  starts, and tasks that wait long for one. In Monitors, New Monitor, choose "Import" and paste one. They notify nobody until you add a name such as
  `@slack-ops` to the message, and the thresholds are a start: set yours.

Or with an API key and an application key, from this folder. `site` is your Datadog site's API, such as
`api.datadoghq.eu` or `api.us5.datadoghq.com`:

```sh
site=api.datadoghq.com
post() { curl -fsS "https://$site/api/v1/$1" -H "DD-API-KEY: $DD_API_KEY" -H "DD-APPLICATION-KEY: $DD_APP_KEY" -H 'content-type: application/json' -d @"$2" >/dev/null; }
post dashboard datadog/dashboard.json
for monitor in datadog/monitors/*.json; do post monitor "$monitor"; done
```

## Prometheus and Grafana

```yaml
scrape_configs:
  - job_name: switchboard
    static_configs:
      - targets: ["127.0.0.1:4601"]
```

Grafana Alloy and the Grafana Agent take the same target in `prometheus.scrape`. For the logs, Alloy's
`loki.source.docker` or Promtail's Docker discovery reads the container, and `| json` in a query opens the fields.

## The OpenTelemetry Collector

For anything that takes OpenTelemetry (Honeycomb, New Relic, Splunk, Elastic, Dynatrace and most others), the
Collector's `prometheus` receiver reads the metrics and its `filelog` receiver the logs. With Docker's default
`json-file` logging the file is the container's under `/var/lib/docker/containers/`, and the `container` operator
goes first to unwrap Docker's own line.

```yaml
receivers:
  prometheus:
    config:
      scrape_configs:
        - job_name: switchboard
          static_configs:
            - targets: ["127.0.0.1:4601"]
  filelog:
    include: [/var/lib/docker/containers/*/*-json.log]
    operators:
      - type: container
      - type: json_parser
        timestamp:
          parse_from: attributes.timestamp
          layout_type: gotime
          layout: "2006-01-02T15:04:05.999999Z07:00"
        severity:
          parse_from: attributes.level
      - type: move
        from: attributes.message
        to: body
```

Add your exporter and name both receivers in `service.pipelines`.

## The audit log

The audit log is the record of who was let in, invited, removed or made an admin, and by whom. It lives in the
switchboard's database, and a company usually wants it where its other audit records are, under that place's
retention. There are three ways out, all off until asked for. PROTOCOL.md, under "Sending the log out", has the
exact shape of what is sent.

**Through the collector that reads the logs.** `SB_AUDIT_STDOUT=on` (the installer's `--audit-stdout on`) prints
each entry among the log lines, as a JSON object with `"target": "audit"` and the entry under `audit`. Whatever
reads the switchboard's logs above has them with no more settings. Route them by `target`: in Datadog, a
pipeline or index filter of `@target:audit`; in the Collector, a `filter` or `routing` processor on
`attributes.target`. Turn `SB_LOG=json` on too, so that every line is JSON.

**Straight to an intake.** `SB_AUDIT_WEBHOOK` (the installer's `--audit-webhook` and
`--audit-webhook-header-file`) posts entries as a JSON array, and posts the same ones again until a 2xx answer
takes them, so an intake that was down misses nothing. The switchboard must be able to reach the address. Change
the address, even what follows its `?`, and the new one is sent the whole log again.

| To | `SB_AUDIT_WEBHOOK` | `SB_AUDIT_WEBHOOK_HEADERS` |
| --- | --- | --- |
| Datadog Logs | `https://http-intake.logs.datadoghq.com/api/v2/logs?ddsource=harbor&service=switchboard` (your site's address, such as `datadoghq.eu`) | `DD-API-KEY: …` |
| Vector, and through it Loki, Elastic, Splunk and others | your Vector's `http_server` source, with `decoding.codec: json` | what you set it to ask for |
| A service of your own | any address that takes a `POST` of a JSON array and answers 2xx once it has kept it | what it asks for, such as `Authorization: Bearer …` |

Splunk's HTTP Event Collector and Elastic's `_bulk` each want a body of their own shape, not a plain array, which
is why they are behind a collector here, or read the lines from standard output.

**As a file a day.** `switchboard audit export --day 2027-01-04` prints one UTC day's entries, every org's, as the
same lines. Under the installer's layout:

```sh
sudo harbor-switchboard audit export --day "$(date -u -d yesterday +%F)" >audit.jsonl
```

Kept in a bucket with S3 Object Lock, or any store that cannot be rewritten, that is a copy even an admin of the
server cannot change.

`SB_AUDIT_KEEP=400d` (the installer's `--audit-keep 400d`) then lets the switchboard delete what is older than that
and already sent. Watch `sb_audit_out_waiting`: above zero for minutes means the log is not arriving.

An entry can be sent twice, rarely. Each has `audit.id`, which a receiver that must have each once can tell by.

Choose one way to one place. With `SB_AUDIT_STDOUT=on` and an Agent reading the logs, and `SB_AUDIT_WEBHOOK` at the
same Datadog, every entry is there twice. The two copies differ: the Agent's has the machine as its host and the
container's tags, and the one the switchboard posted has neither, only `source:harbor` and `service:switchboard`.

## What was tried

The Datadog Agent (7.87) was run in a container beside a switchboard under Docker Compose, with the settings above,
first with a receiver of our own in the place of Datadog's intake and then against a Datadog account. The second
time the switchboard was 0.4.0, put there by its installer with `--metrics`, `--log json`, `--audit-stdout on`,
`--audit-webhook` and `--audit-webhook-header-file`. Every metric arrived under the names above. The Agent read the
container's log and Datadog opened each line: a search for `@target:audit` found the audit entries, and one for
`status:warn` the warning a stopped database caused. The switchboard's own posts of the audit log to Datadog's
intake were taken too, and against our own receiver the ones made while it was down arrived once it was up. No line
at `ERROR` was made, so that one is `status:error` there is not seen. The label was not tried, nor was `tags` on
the metrics.

The Collector (contrib 0.141) was run against a switchboard with these settings: every metric arrived, and it read
each log line's time, level and message. The `container` operator was not tried against Docker's own files, nor was
Vector tried.

The dashboard and the monitors were checked against Datadog's published API schema, and a test holds the metrics and
labels they ask for to what the server serves. They have not been imported into a Datadog account yet.
