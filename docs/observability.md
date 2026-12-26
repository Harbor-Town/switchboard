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

The audit log, of who changed who can get in, is a third thing with its own way out: see "The audit log" in the
README.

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
Datadog drops `_total` from a counter and adds `.count`. Datadog bills them as custom metrics.

For the logs, turn on `logs_enabled: true` in `datadog.yaml` and have the Agent read the container. With the
installer's layout that is a label on the service, or in `conf.d/harbor.d/conf.yaml`:

```yaml
logs:
  - type: docker
    name: harbor-switchboard-switchboard-1
    service: switchboard
    source: harbor
```

Datadog reads `timestamp`, `level` and `message` from a JSON line by itself.

On Kubernetes the same two go on the pod as annotations (`ad.datadoghq.com/switchboard.checks` and
`ad.datadoghq.com/switchboard.logs`).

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

## What was tried

The Datadog Agent (7.87) and the Collector (contrib 0.141) were each run against a switchboard with these settings:
every metric arrived under the names above, and the Collector read each log line's time, level and message. The
Datadog log settings and the `container` operator were not tried against a real account or Docker's own files.
