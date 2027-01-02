#!/bin/sh
# Tests switchboard.sh on the machine it runs on, which it changes: for a machine made for the test (CI's, or a
# container that has Docker in it). Run it as root. It needs the network: it pulls the images the installer names.
#
#   sh install/test-switchboard.sh [image]
#
# With no image it runs the switchboard the installer pins. A candidate's image tests this installer against it:
#   sh install/test-switchboard.sh ghcr.io/harbor-town/switchboard:0.2.5-rc.5
set -eu
here=$(cd "$(dirname "$0")" && pwd)
installer=$here/switchboard.sh
dir=/opt/harbor-switchboard
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
set -- ${1:+--image "$1"}

n=0
ok() {
  n=$((n + 1))
  printf 'ok %s  %s\n' "$n" "$1"
}
fail() {
  printf 'FAILED  %s\n' "$1" >&2
  [ -z "${2:-}" ] || cat "$2" >&2
  exit 1
}
# refused <why> <options...>: the installer must stop before it changes anything. Each is given a database, so
# that it is refused for what it is.
refused() {
  why=$1 && shift
  if sh "$installer" --dry-run --database-here "$@" >"$out/refused" 2>&1; then fail "it took $why" "$out/refused"; fi
}

[ ! -e $dir ] || fail "this machine already has $dir: the test is for a fresh machine"

sh "$installer" --dry-run --database-url-file /root/database-url --domain sb.example.com --org acme --admin ann@example.com >"$out/dry" 2>&1 || fail "a dry run failed" "$out/dry"
[ ! -e $dir ] || fail "a dry run changed the machine"
grep -q "https://sb.example.com" "$out/dry" || fail "the plan does not name the address" "$out/dry"
grep -q "^database     yours, named in /root/database-url, over TLS" "$out/dry" || fail "the plan does not say the database is the company's own" "$out/dry"
ok "a dry run prints the plan and changes nothing"

if sh "$installer" --dry-run --domain sb.example.com >"$out/refused" 2>&1; then fail "it chose a database nobody named" "$out/refused"; fi
grep -q -e '--database-url-file' "$out/refused" || fail "it does not say how to name the database" "$out/refused"
if sh "$installer" --dry-run --database-here --database-url-file /root/database-url >"$out/refused" 2>&1; then fail "it took two databases" "$out/refused"; fi
if sh "$installer" --dry-run --database-here --database-ca /etc/hostname >"$out/refused" 2>&1; then fail "it took a certificate authority for the database it runs itself" "$out/refused"; fi
[ ! -e $dir ] || fail "a refused run changed the machine"
ok "the database is named, or asked for here: none is assumed"

refused "an issuer with no audience" --issuer https://id.example.com
refused "an audience with no issuer" --audience abc
refused "an issuer that is not https" --issuer http://id.example.com --audience abc
refused "emails taken as verified with no issuer to say them" --email-verified assumed
refused "a word for --email-verified that it does not know" --issuer https://id.example.com --audience abc --email-verified yes
sh "$installer" --dry-run --database-here --issuer https://id.example.com --audience abc --email-verified assumed >"$out/assumed" 2>&1 || fail "a dry run with --email-verified assumed failed" "$out/assumed"
grep -q 'taken as verified' "$out/assumed" || fail "the plan does not say emails are taken as verified" "$out/assumed"
refused "a word for --log that it does not know" --log xml
sh "$installer" --dry-run --database-here --log json >"$out/log" 2>&1 || fail "a dry run with --log json failed" "$out/log"
grep -q 'one JSON object a line' "$out/log" || fail "the plan does not say the logs are JSON" "$out/log"
refused "a word for --audit-stdout that it does not know" --audit-stdout yes
refused "an audit address that is no web address" --audit-webhook ftp://logs.example.com
refused "an audit address with a quote in it" --audit-webhook 'https://logs.example.com/"x'
refused "a header for an audit address nobody gave" --audit-webhook-header-file /root/header
refused "a header file not named from the root" --audit-webhook https://logs.example.com/in --audit-webhook-header-file header
refused "an --audit-keep that is no number of days" --audit-keep 13months
refused "an --audit-keep of no days" --audit-keep 0d
refused "an --audit-keep longer than a century" --audit-keep 40000d
sh "$installer" --dry-run --database-here --audit-stdout on --audit-webhook 'https://logs.example.com/in?ddsource=switchboard' \
  --audit-webhook-header-file /root/header --audit-keep 400d >"$out/audit" 2>&1 || fail "a dry run with the audit options failed" "$out/audit"
grep -q 'audit log  printed too' "$out/audit" || fail "the plan does not say the audit log is printed" "$out/audit"
grep -q 'audit log  posted to https://logs.example.com/in?ddsource=switchboard, with the header in /root/header' "$out/audit" || fail "the plan does not say where the audit log is posted" "$out/audit"
grep -q 'audit log  entries older than 400d are deleted, once sent' "$out/audit" || fail "the plan does not say how long audit entries are kept" "$out/audit"
grep -q 'both ways: .* that$' "$out/audit" || fail "the plan does not say that both ways can be each entry twice" "$out/audit"
sh "$installer" --dry-run --database-here --audit-stdout off --audit-webhook none --audit-keep forever >"$out/audit" 2>&1 || fail "a dry run taking the audit options back failed" "$out/audit"
if grep -q 'audit log' "$out/audit"; then fail "the audit options could not be taken back" "$out/audit"; fi
refused "a connection origin with a path" --connection-origins https://tools.example.com/mcp
refused "a connection origin that is not https" --connection-origins https://a.example,http://b.example
refused "a connection origin with a quote in it" --connection-origins 'https://a.example"'
sh "$installer" --dry-run --database-here --connection-origins https://a.example,https://b.example:8443 >"$out/outside" 2>&1 || fail "a dry run with --connection-origins failed" "$out/outside"
grep -q 'connected at https://a.example,https://b.example:8443' "$out/outside" || fail "the plan does not say where connections may be" "$out/outside"
refused "a word for --telemetry that it does not know" --telemetry yes
sh "$installer" --dry-run --database-here >"$out/usage" 2>&1 || fail "a dry run failed" "$out/usage"
if grep -qi 'usage\|telemetry' "$out/usage"; then fail "a usage report is planned that nobody asked for" "$out/usage"; fi
sh "$installer" --dry-run --database-here --telemetry on >"$out/usage" 2>&1 || fail "a dry run with --telemetry on failed" "$out/usage"
grep -q 'usage      a report a day to its makers' "$out/usage" || fail "the plan does not say a usage report is sent" "$out/usage"
sh "$installer" --dry-run --database-here --telemetry off >"$out/usage" 2>&1 || fail "a dry run with --telemetry off failed" "$out/usage"
if grep -q 'usage  ' "$out/usage"; then fail "--telemetry could not be taken back" "$out/usage"; fi
refused "a domain with a space in it" --domain 'sb.example.com evil'
refused "an admin of no organization" --admin ann@example.com
refused "everyone joining with no issuer to say who they are" --join acme
refused "everyone joining one organization while another is made" --issuer https://id.example.com --audience abc --join acme --org beta
refused "a --join that is no organization's name" --issuer https://id.example.com --audience abc --join 'a"b'
sh "$installer" --dry-run --database-here --issuer https://id.example.com --audience abc --join acme >"$out/join" 2>&1 || fail "a dry run with --join failed" "$out/join"
grep -q 'everyone it signs in may join acme' "$out/join" || fail "the plan does not say that everyone may join" "$out/join"
grep -q '^organization acme, with no admin yet$' "$out/join" || fail "the plan does not make the organization everyone joins" "$out/join"
refused "an admin that is no email" --org acme --admin ann
refused "an email with a quote in it" --org acme --admin 'a"b@example.com'
refused "a certificate with no key" --domain sb.example.com --cert /etc/hostname
refused "an address to bind with no domain" --bind 127.0.0.1
if sh "$installer" --dry-run --database-url-file /root/database-url --org acme --admin ann@example.com >"$out/refused" 2>&1; then fail "it took an invite link with no address to put in it" "$out/refused"; fi
refused "an invite link only another machine could open, over plain HTTP" --listen 10.0.0.5:4600 --org acme --admin ann@example.com
sh "$installer" --dry-run --database-here --org acme --admin ann@example.com >"$out/trial" 2>&1 || fail "one being tried out needed an address for its admin" "$out/trial"
refused "an option it does not know" --token abc
refused "a --listen with a space in it" --listen "foo bar:4600"
refused "a --listen that names two addresses" --listen '127.0.0.1:4600", "0.0.0.0:22'
refused "a --listen with no address" --listen :4600
refused "a --listen whose port is not a number" --listen 1.2.3.4:4600x
refused "a --metrics with no port" --metrics 127.0.0.1
refused "a --metrics that names two addresses" --metrics '127.0.0.1:4601", "0.0.0.0:22'
refused "metrics on the address people reach" --listen 127.0.0.1:4600 --metrics 127.0.0.1:4600
refused "metrics on the port people reach, at another address" --listen 127.0.0.1:4600 --metrics 0.0.0.0:4600
ok "what is not plainly a setting is refused"

# Its own certificate, for a name only this machine knows, on the loopback alone.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=sb.test.internal \
  -addext subjectAltName=DNS:sb.test.internal -keyout "$out/key.pem" -out "$out/cert.pem" 2>/dev/null
mkdir -p /etc/harbor-test-tls && cp "$out/cert.pem" "$out/key.pem" /etc/harbor-test-tls/

sh "$installer" "$@" --database-here --domain sb.test.internal --cert /etc/harbor-test-tls/cert.pem --key /etc/harbor-test-tls/key.pem \
  --bind 127.0.0.1 --org acme --admin ann@example.com >"$out/first" 2>&1 || fail "the first run failed" "$out/first"
curl -fsS http://127.0.0.1:4600/healthz >/dev/null || fail "the switchboard does not answer on the loopback" "$out/first"
ok "the first run ends with the switchboard answering"

modes="$(stat -c %a $dir) $(stat -c %a $dir/secrets.env) $(stat -c %a $dir/.env)"
[ "$modes" = "700 600 600" ] || fail "the secrets can be read by others than root: the folder, secrets.env and .env are $modes"
token=$(sed -n 's/^SB_ADMIN_TOKEN=//p' $dir/secrets.env)
[ ${#token} = 64 ] || fail "the admin token is not 32 random bytes"
if grep -q -e "$token" -e "$(sed -n 's/^POSTGRES_PASSWORD=//p' $dir/secrets.env)" "$out/first" $dir/compose.yaml; then
  fail "a secret was printed, or written into compose.yaml"
fi
ok "the secrets are root's alone, and are not printed nor in compose.yaml"

# Caddy is on the machine's own network, so its admin port would be open to everyone on the machine.
grep -q 'admin off' $dir/Caddyfile || fail "Caddy's admin port is not turned off" $dir/Caddyfile
if curl -fsS -m 3 http://127.0.0.1:2019/config/ >/dev/null 2>&1; then fail "Caddy's admin port answers on this machine"; fi
ok "Caddy takes no orders from the machine it is on"

tries=0
until curl -fsS --cacert "$out/cert.pem" --resolve sb.test.internal:443:127.0.0.1 https://sb.test.internal/v1/sign-in >"$out/https" 2>&1; do
  tries=$((tries + 1))
  [ "$tries" -lt 30 ] || fail "Caddy does not serve the switchboard over HTTPS with the certificate given" "$out/https"
  sleep 1
done
grep -q '"invite":true' "$out/https" || fail "over HTTPS it is not the switchboard that answers" "$out/https"
ok "Caddy serves it over HTTPS with the certificate given"

link=$(sed -n 's/^  \(https:\/\/sb\.test\.internal\/v1\/sign-in#invite=.*\)$/\1/p' "$out/first")
[ -n "$link" ] || fail "no invite link was printed for the first admin" "$out/first"
printf '{"invite":"%s","handle":"ann"}' "${link#*#invite=}" >"$out/body"
curl -fsS -X POST http://127.0.0.1:4600/v1/sign-in -H 'content-type: application/json' -d @"$out/body" >"$out/signed" 2>&1 ||
  fail "the invite link's code did not sign anyone in" "$out/signed"
grep -q '"role":"admin"' "$out/signed" || fail "the invite did not make an admin" "$out/signed"
grep -q '"org_slug":"acme"' "$out/signed" || fail "the invite was not for acme" "$out/signed"
ok "the invite link makes the first admin of the organization"

printf 'authorization: Bearer %s\n' "$token" >"$out/admin"
org=$(cat $dir/org.acme.id)
curl -fsS "http://127.0.0.1:4600/v1/admin/orgs/$org/tokens" -H @"$out/admin" >"$out/tokens"
setup=$(cat $dir/setup.acme.id)
tr '{' '\n' <"$out/tokens" | grep "$setup" >"$out/setup-tokens" || fail "the switchboard lists no token of the setup person" "$out/tokens"
if grep -q '"revoked_at":null' "$out/setup-tokens"; then fail "the setup person still has a working token" "$out/setup-tokens"; fi
ok "the person that made the invite has no working token left"

# The release's installer before the release: its version has no image, and its candidate's is one that is there.
if [ $# = 0 ]; then
  runs=$(sed -n 's|^ *image: .*/switchboard:\(.*\)$|\1|p' $dir/compose.yaml)
  sed "s/^SWITCHBOARD_VERSION=.*/SWITCHBOARD_VERSION=0.0.0-none/; s/^SWITCHBOARD_CANDIDATE=.*/SWITCHBOARD_CANDIDATE=$runs/" "$installer" >"$out/candidate.sh"
  sh "$out/candidate.sh" >"$out/candidate" 2>&1 || fail "a candidate's installer did not run its candidate" "$out/candidate"
  grep -q '^not out yet  0.0.0-none is not released' "$out/candidate" || fail "it does not say it runs a candidate" "$out/candidate"
  grep -q '^changed      nothing$' "$out/candidate" || fail "it ran something other than the candidate" "$out/candidate"
  ok "a candidate's installer runs the candidate until the version is released"
fi

# The command harbor, which is in the image from 0.4.2 on. test-command.sh has what happens beside other programs of that
# name and other versions; this is that it reaches this switchboard.
short=/usr/local/bin/harbor
if docker cp harbor-switchboard-switchboard-1:/usr/local/bin/harbor "$out/harbor" >/dev/null 2>&1; then
  [ "$(readlink $short)" = /opt/harbor-command/harbor ] || fail "the command harbor is not there"
  [ "$(stat -Lc %a $short)" = 755 ] || fail "the command harbor is not there for everyone to run"
  $short >"$out/short" 2>&1 || fail "the command with no words failed" "$out/short"
  grep -q 'harbor admin|member add' "$out/short" || fail "the command with no words does not list the commands" "$out/short"
  $short org add acme >"$out/short" 2>&1 || fail "the command failed" "$out/short"
  grep -q '^acme is there already$' "$out/short" || fail "the command did not reach the switchboard" "$out/short"
  if $short org no such command >"$out/short" 2>&1; then fail "the command hides that a command failed" "$out/short"; fi
  rm $short
  printf '#!/bin/sh\necho theirs\n' >$short && chmod 755 $short
  sh "$installer" --dry-run >"$out/theirs" 2>&1 || fail "a dry run beside someone else's command failed" "$out/theirs"
  grep -q '^command      /opt/harbor-command/harbor, as /usr/local/bin/harbor is another program' "$out/theirs" || fail "the plan promises a command it will not make" "$out/theirs"
  sh "$installer" "$@" >"$out/theirs" 2>&1 || fail "a run beside someone else's command failed" "$out/theirs"
  [ "$($short)" = theirs ] || fail "it wrote over a command that is not its own"
  grep -q '^  commands   /opt/harbor-command/harbor --help' "$out/theirs" || fail "it does not say what to use in its place" "$out/theirs"
  rm $short
  mount --bind /usr/local/bin /usr/local/bin && mount -o remount,bind,ro /usr/local/bin
  sh "$installer" "$@" >"$out/theirs" 2>&1 || { umount -l /usr/local/bin; fail "it stopped where the command cannot be written" "$out/theirs"; }
  umount -l /usr/local/bin
  grep -q '^went without /usr/local/bin/harbor,' "$out/theirs" || fail "it does not say it went without the command" "$out/theirs"
  sh "$installer" "$@" >"$out/theirs" 2>&1 || fail "a run that puts the command back failed" "$out/theirs"
  [ -x $short ] || fail "the command was not put back"
  ok "harbor reaches the switchboard, and one that is not Harbor's is left alone"
else
  $short org add acme >"$out/short" 2>&1 || fail "the short script failed" "$out/short"
  grep -q '^acme is there already$' "$out/short" || fail "the short script did not reach the switchboard" "$out/short"
  ok "with an older image, which has no program harbor, a short script does for it"
fi

sh "$installer" "$@" >"$out/second" 2>&1 || fail "a second run failed" "$out/second"
grep -q '^changed      nothing$' "$out/second" || fail "a second run, with nothing given, changed something" "$out/second"
grep -q 'invited already' "$out/second" && fail "a second run with no --org spoke of the organization" "$out/second"
grep -q 'https://sb.test.internal' "$out/second" || fail "a second run forgot the domain" "$out/second"
grep -q '^database     postgres:' "$out/second" || fail "a second run forgot where the database is" "$out/second"
[ "$(sed -n 's/^SB_ADMIN_TOKEN=//p' $dir/secrets.env)" = "$token" ] || fail "a second run made new secrets"
ok "a second run keeps every setting and secret, and changes nothing"

sh "$installer" "$@" --domain none --org acme --admin zoe@example.com >"$out/here" 2>&1 || fail "an admin could not be invited with no address" "$out/here"
grep -q '^  http://127.0.0.1:4600/v1/sign-in#invite=' "$out/here" || fail "the invite's link is not for this machine" "$out/here"
sh "$installer" "$@" --domain sb.test.internal --cert /etc/harbor-test-tls/cert.pem --key /etc/harbor-test-tls/key.pem --bind 127.0.0.1 --org acme --admin zoe@example.com >"$out/there" 2>&1 || fail "an admin could not be invited again at the new address" "$out/there"
grep -q '^  https://sb.test.internal/v1/sign-in#invite=' "$out/there" || fail "the invite for this machine stood in for the one at the address" "$out/there"
printf 'ann@example.com\n' >$dir/org.acme.invited
ok "a trial's invite is for that machine, and one for the address follows once there is one"

sh "$installer" "$@" --org acme --admin ann@example.com >"$out/third" 2>&1 || fail "a run that names the same organization failed" "$out/third"
grep -q 'invited already' "$out/third" || fail "the same organization and admin were made again" "$out/third"
ok "naming the same organization again makes nothing"

sh "$installer" "$@" --admin ann@example.com >"$out/alone" 2>&1 || fail "an admin of the one organization made here needed it named" "$out/alone"
grep -q '^organization acme, with ann@example.com as an admin$' "$out/alone" || fail "the admin was not taken as acme's" "$out/alone"
grep -q 'invited already' "$out/alone" || fail "the admin named alone was invited again" "$out/alone"
ok "an admin named alone is one of the only organization made here"

# What follows needs a switchboard that can be asked what it has, and that reaches Postgres over TLS: 0.2.6 on.
status=$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:4600/v1/admin/organizations?slug=acme" -H @"$out/admin")
if [ "$status" != 200 ]; then
  printf 'skipped  the checks of a stopped run and of a database over TLS: this switchboard is from before them\n'
  printf '%s test switchboard installer checks passed\n' "$n"
  exit 0
fi

# A run that stopped after the switchboard made the organization and its setup person, before either was kept.
rm $dir/org.acme.id $dir/setup.acme.id $dir/org.acme.invited
sh "$installer" "$@" --org acme --admin bob@example.com >"$out/again" 2>&1 || fail "a run could not go on from one that stopped part way" "$out/again"
grep -q '^found        the organization acme$' "$out/again" || fail "it did not find the organization it had made" "$out/again"
[ "$(cat $dir/org.acme.id)" = "$org" ] || fail "it took another organization for acme"
[ "$(cat $dir/setup.acme.id)" = "$setup" ] || fail "it made a second setup person" "$out/again"
grep -q '#invite=' "$out/again" || fail "it printed no invite link for the admin it was given" "$out/again"
ok "a run goes on from one that stopped before it kept what it made"

# With an issuer: an organization with no admin, and its admins added later, by a run and by the server's command.
curl -sS -o "$out/none" -w '%{http_code}' "http://127.0.0.1:4600/v1/admin/orgs/$org/allowed" -H @"$out/admin" >"$out/status"
if [ "$(cat "$out/status")" = 200 ]; then
  issuer="--issuer https://id.example.com --audience abc"
  # shellcheck disable=SC2086  # two options and their values
  sh "$installer" "$@" $issuer --join later >"$out/later" 2>&1 || fail "a run with no admin failed" "$out/later"
  grep -q '^made         the organization later$' "$out/later" || fail "the organization everyone joins was not made" "$out/later"
  grep -q ' admin add you@example.com --org later' "$out/later" || fail "it does not say how to add an admin" "$out/later"
  grep -q 'SB_OIDC_JOIN: "later"' $dir/compose.yaml || fail "the switchboard is not told who joins" $dir/compose.yaml
  sh "$installer" "$@" --org later --admin ann@example.com >"$out/admin1" 2>&1 || fail "an admin could not be added later" "$out/admin1"
  grep -q '^admin        ann@example.com can sign in, as an admin of later$' "$out/admin1" || fail "the admin was not let in" "$out/admin1"
  sh "$installer" "$@" --org later --admin ann@example.com >/dev/null 2>&1 || fail "the same admin could not be named again"
  harbor admin add bob@example.com --org later >"$out/command" 2>&1 || fail "the server's command failed" "$out/command"
  later=$(cat $dir/org.later.id)
  if sh "$installer" "$@" --admin cy@example.com >"$out/which" 2>&1; then fail "an admin was added with two organizations to choose from" "$out/which"; fi
  grep -q 'has made acme, later, so say which' "$out/which" || fail "it does not name the organizations to choose from" "$out/which"
  curl -fsS "http://127.0.0.1:4600/v1/admin/orgs/$later/allowed" -H @"$out/admin" >"$out/listed"
  [ "$(tr '{' '\n' <"$out/listed" | grep -c '"role":"admin"')" = 2 ] || fail "the two admins are not on the list, once each" "$out/listed"
  [ ! -e $dir/setup.later.id ] || fail "it made a setup person where none was needed"
  sh "$installer" "$@" --issuer none >"$out/none" 2>&1 || fail "the issuer could not be taken back" "$out/none"
  if grep -q SB_OIDC $dir/compose.yaml; then fail "who joins outlived the issuer" $dir/compose.yaml; fi
  ok "with an issuer an organization needs no admin, and its admins are added later"
else
  printf 'skipped  the checks of admins added later: this switchboard is from before them\n'
fi

# What the switchboard counts, for whoever runs it to watch. A port that something else has (here Caddy) is refused
# before anything is changed: it would stop the switchboard that is running.
if sh "$installer" "$@" --metrics 127.0.0.1:443 >"$out/metrics-taken" 2>&1; then
  fail "it took a --metrics port that Caddy is listening on" "$out/metrics-taken"
fi
grep -q 'something is listening on 127.0.0.1:443 already' "$out/metrics-taken" || fail "a taken --metrics port is refused for another reason" "$out/metrics-taken"
if grep -q '^METRICS=.' $dir/settings.env; then fail "a refused --metrics was kept" $dir/settings.env; fi
curl -fsS http://127.0.0.1:4600/healthz >/dev/null || fail "the switchboard stopped answering after a refused --metrics"
ok "a --metrics port that is taken is refused, and the switchboard goes on answering"

if sh "$installer" "$@" --metrics 127.0.0.1:4601 >"$out/metrics" 2>&1; then
  curl -fsS -m 5 http://127.0.0.1:4601/metrics >"$out/counted" 2>&1 || fail "metrics are not served where --metrics said" "$out/counted"
  grep -q '^sb_db_up 1$' "$out/counted" || fail "the metrics do not say the database answers" "$out/counted"
  grep -q 'route="/healthz"' "$out/counted" || fail "the metrics do not count requests by route" "$out/counted"
  if curl -fsS -m 5 http://127.0.0.1:4600/metrics >/dev/null 2>&1; then fail "metrics are served where people reach the switchboard"; fi
  sh "$installer" "$@" >"$out/metrics-kept" 2>&1 || fail "a run after --metrics failed" "$out/metrics-kept"
  grep -q '^changed      nothing$' "$out/metrics-kept" || fail "a second run forgot --metrics" "$out/metrics-kept"
  sh "$installer" "$@" --metrics none >"$out/metrics-none" 2>&1 || fail "--metrics could not be taken back" "$out/metrics-none"
  if curl -fsS -m 3 http://127.0.0.1:4601/metrics >/dev/null 2>&1; then fail "metrics are still served after --metrics none"; fi
  ok "--metrics serves what the switchboard counts on an address of its own, and none takes it back"
elif grep -q 'from before them' "$out/metrics"; then
  sh "$installer" "$@" --metrics none >"$out/metrics-none" 2>&1 || fail "--metrics could not be taken back" "$out/metrics-none"
  printf 'skipped  the check of metrics: this switchboard is from before them\n'
else
  fail "the run with --metrics failed" "$out/metrics"
fi

# The audit log, printed for a collector and posted to an address with its key. Nothing listens at the address: what
# is checked here is what is kept, and that the switchboard runs with it.
printf 'DD-API-KEY: test-only\n' >"$out/header"
if sh "$installer" "$@" --audit-stdout on --audit-webhook 'http://127.0.0.1:9/in?ddsource=switchboard' --audit-webhook-header-file "$out/header" --audit-keep 400d >"$out/audit" 2>&1; then
  grep -q "^SB_AUDIT_WEBHOOK_HEADERS='DD-API-KEY: test-only'$" $dir/secrets.env || fail "the header was not kept with the secrets" "$out/audit"
  if grep -q 'test-only' $dir/compose.yaml $dir/settings.env; then fail "the header's key is kept outside the secrets"; fi
  tries=0
  until docker logs harbor-switchboard-switchboard-1 2>/dev/null | grep -q '"target":"audit"'; do
    tries=$((tries + 1))
    [ "$tries" -lt 30 ] || fail "the audit log was not printed with --audit-stdout on" "$out/audit"
    sleep 1
  done
  sh "$installer" "$@" >"$out/audit-kept" 2>&1 || fail "a run after the audit options failed" "$out/audit-kept"
  grep -q '^changed      nothing$' "$out/audit-kept" || fail "a second run forgot the audit options" "$out/audit-kept"
  sh "$installer" "$@" --audit-stdout off --audit-webhook none --audit-keep forever >"$out/audit-none" 2>&1 || fail "the audit options could not be taken back" "$out/audit-none"
  if grep -q 'SB_AUDIT' $dir/compose.yaml $dir/secrets.env $dir/.env; then fail "an audit setting outlived being taken back" $dir/compose.yaml; fi
  ok "the audit log is printed and posted where asked, its key is kept with the secrets, and all of it is taken back"
elif grep -q 'from before that' "$out/audit"; then
  sh "$installer" "$@" --audit-stdout off --audit-webhook none --audit-keep forever >"$out/audit-none" 2>&1 || fail "the audit options could not be taken back" "$out/audit-none"
  printf 'skipped  the check of the audit log: this switchboard is from before it is sent anywhere\n'
else
  fail "the run with the audit options failed" "$out/audit"
fi

# Usage reports: off until asked for, kept from run to run once they are, and off again when taken back.
if grep -q 'SB_TELEMETRY' $dir/compose.yaml $dir/.env; then fail "usage reports are set that nobody asked for" $dir/compose.yaml; fi
if sh "$installer" "$@" --telemetry on >"$out/usage" 2>&1; then
  # The first report is ten minutes after a start and this takes seconds, so none is sent. Whatever is wrong
  # is said only after reports are off again, so that a failure here never leaves a test server reporting.
  wrong='' shows=''
  grep -q 'SB_TELEMETRY: "on"' $dir/compose.yaml || wrong="--telemetry on did not reach the switchboard" shows="$out/usage"
  docker compose -f $dir/compose.yaml exec -T switchboard switchboard telemetry show >"$out/usage-shown" 2>&1 || wrong="the usage report could not be shown" shows="$out/usage-shown"
  grep -q '^Sent once a day to ' "$out/usage-shown" || wrong="the switchboard does not say its usage report is sent" shows="$out/usage-shown"
  sh "$installer" "$@" >"$out/usage-kept" 2>&1 || wrong="a run after --telemetry on failed" shows="$out/usage-kept"
  grep -q '^changed      nothing$' "$out/usage-kept" || wrong="a second run forgot --telemetry on" shows="$out/usage-kept"
  sh "$installer" "$@" --telemetry off >"$out/usage-none" 2>&1 || fail "--telemetry could not be taken back" "$out/usage-none"
  [ -z "$wrong" ] || fail "$wrong" "$shows"
  if grep -q 'SB_TELEMETRY' $dir/compose.yaml; then fail "usage reports outlived being taken back" $dir/compose.yaml; fi
  ok "usage reports are sent only when asked for, kept through a second run, and taken back"
elif grep -q 'from before them' "$out/usage"; then
  sh "$installer" "$@" --telemetry off >"$out/usage-none" 2>&1 || fail "--telemetry could not be taken back" "$out/usage-none"
  printf 'skipped  the check of usage reports: this switchboard is from before them\n'
else
  fail "the run with --telemetry on failed" "$out/usage"
fi

# A Postgres of the company's own, with a certificate from the company's own authority.
tls=/etc/harbor-test-db
mkdir -p $tls
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj "/CN=Harbor test authority" \
  -keyout "$out/ca.key" -out $tls/ca.pem 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=owndb -keyout $tls/key.pem -out "$out/db.csr" 2>/dev/null
printf 'subjectAltName=DNS:owndb\nbasicConstraints=CA:FALSE\n' >"$out/db.ext"
openssl x509 -req -in "$out/db.csr" -CA $tls/ca.pem -CAkey "$out/ca.key" -CAcreateserial -days 2 -extfile "$out/db.ext" -out $tls/cert.pem 2>/dev/null
# Postgres reads its key only when it is its own and nobody else's.
chown 999 $tls/key.pem && chmod 600 $tls/key.pem
docker run -d --name harbor-test-owndb --network harbor-switchboard --network-alias owndb \
  -e POSTGRES_PASSWORD=test-only -e POSTGRES_DB=switchboard -v $tls/cert.pem:/tls/cert.pem:ro -v $tls/key.pem:/tls/key.pem:ro \
  postgres:19 -c ssl=on -c ssl_cert_file=/tls/cert.pem -c ssl_key_file=/tls/key.pem >/dev/null
tries=0
until docker exec harbor-test-owndb psql -U postgres -d switchboard -c 'select 1' >/dev/null 2>&1; do
  tries=$((tries + 1))
  [ "$tries" -lt 60 ] || fail "the test's own Postgres did not start"
  sleep 1
done
printf 'postgres://postgres:test-only@owndb:5432/switchboard\n' >$tls/url

if sh "$installer" "$@" --database-url-file $tls/url >"$out/untrusted" 2>&1; then
  fail "it reached a database whose certificate is from an authority nobody named" "$out/untrusted"
fi
chmod 600 $tls/ca.pem
if sh "$installer" "$@" --database-url-file $tls/url --database-ca $tls/ca.pem >"$out/unread" 2>&1; then
  fail "it took an authority's certificate that the switchboard, which is not root, cannot read" "$out/unread"
fi
grep -q 'chmod 644' "$out/unread" || fail "it does not say how to let the switchboard read the certificate" "$out/unread"
chmod 644 $tls/ca.pem
sh "$installer" "$@" --database-url-file $tls/url --database-ca $tls/ca.pem >"$out/own" 2>&1 || fail "the run with a database of its own failed" "$out/own"
grep -q "^DATABASE_URL='postgres://postgres:test-only@owndb:5432/switchboard?sslmode=require'$" $dir/secrets.env ||
  fail "the database's address was not kept as one that asks for TLS"
if grep -q -e test-only "$out/own" $dir/compose.yaml; then fail "the database's password was printed, or written into compose.yaml" "$out/own"; fi
if grep -q '^  db:$' $dir/compose.yaml; then fail "a Postgres is still run here beside the company's own" $dir/compose.yaml; fi
docker compose -p harbor-switchboard logs switchboard 2>&1 | grep -q 'Postgres is reached over TLS' ||
  fail "the switchboard does not say it reaches Postgres over TLS"
[ "$(docker exec harbor-test-owndb psql -U postgres -d switchboard -Atc 'select count(*) from pg_stat_ssl s join pg_stat_activity a using (pid) where s.ssl and a.usename is not null and a.pid <> pg_backend_pid()')" -gt 0 ] ||
  fail "Postgres itself counts no connection over TLS"
sh "$installer" "$@" >"$out/own-again" 2>&1 || fail "a second run with a database of its own failed" "$out/own-again"
grep -q '^changed      nothing$' "$out/own-again" || fail "a second run with a database of its own changed something" "$out/own-again"
ok "a database of the company's own is reached over TLS, by its own authority's certificate, and no other is run"

printf '%s test switchboard installer checks passed\n' "$n"
