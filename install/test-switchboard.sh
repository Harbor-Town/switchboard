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
# refused <why> <options...>: the installer must stop before it changes anything.
refused() {
  why=$1 && shift
  if sh "$installer" --dry-run "$@" >"$out/refused" 2>&1; then fail "it took $why" "$out/refused"; fi
}

[ ! -e $dir ] || fail "this machine already has $dir: the test is for a fresh machine"

sh "$installer" --dry-run --domain sb.example.com --org acme --admin ann@example.com >"$out/dry" 2>&1 || fail "a dry run failed" "$out/dry"
[ ! -e $dir ] || fail "a dry run changed the machine"
grep -q "https://sb.example.com" "$out/dry" || fail "the plan does not name the address" "$out/dry"
ok "a dry run prints the plan and changes nothing"

refused "an issuer with no audience" --issuer https://id.example.com
refused "an audience with no issuer" --audience abc
refused "an issuer that is not https" --issuer http://id.example.com --audience abc
refused "a domain with a space in it" --domain 'sb.example.com evil'
refused "an organization with no admin" --org acme
refused "an admin that is no email" --org acme --admin ann
refused "an email with a quote in it" --org acme --admin 'a"b@example.com'
refused "a certificate with no key" --domain sb.example.com --cert /etc/hostname
refused "an address to bind with no domain" --bind 127.0.0.1
refused "an invite link with no address to put in it" --org acme --admin ann@example.com
refused "an option it does not know" --token abc
refused "a --listen with a space in it" --listen "foo bar:4600"
refused "a --listen that names two addresses" --listen '127.0.0.1:4600", "0.0.0.0:22'
refused "a --listen with no address" --listen :4600
refused "a --listen whose port is not a number" --listen 1.2.3.4:4600x
ok "what is not plainly a setting is refused"

# Its own certificate, for a name only this machine knows, on the loopback alone.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=sb.test.internal \
  -addext subjectAltName=DNS:sb.test.internal -keyout "$out/key.pem" -out "$out/cert.pem" 2>/dev/null
mkdir -p /etc/harbor-test-tls && cp "$out/cert.pem" "$out/key.pem" /etc/harbor-test-tls/

sh "$installer" "$@" --domain sb.test.internal --cert /etc/harbor-test-tls/cert.pem --key /etc/harbor-test-tls/key.pem \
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

sh "$installer" "$@" >"$out/second" 2>&1 || fail "a second run failed" "$out/second"
grep -q '^changed      nothing$' "$out/second" || fail "a second run, with nothing given, changed something" "$out/second"
grep -q 'invited already' "$out/second" && fail "a second run with no --org spoke of the organization" "$out/second"
grep -q 'https://sb.test.internal' "$out/second" || fail "a second run forgot the domain" "$out/second"
[ "$(sed -n 's/^SB_ADMIN_TOKEN=//p' $dir/secrets.env)" = "$token" ] || fail "a second run made new secrets"
ok "a second run keeps every setting and secret, and changes nothing"

sh "$installer" "$@" --org acme --admin ann@example.com >"$out/third" 2>&1 || fail "a run that names the same organization failed" "$out/third"
grep -q 'invited already' "$out/third" || fail "the same organization and admin were made again" "$out/third"
ok "naming the same organization again makes nothing"

printf '%s test switchboard installer checks passed\n' "$n"
