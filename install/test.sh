#!/bin/sh
# Tests install.sh on the machine it runs on, which it changes: for a machine made for the test (CI's, or a container
# from `just install-test`). Run it as root. It needs the network: it installs what the installer pins, and starts a
# real harness in the sandbox.
#
#   sh install/test.sh [--container]
#
# --container: a container may be refused user namespaces by its host, and then no sandbox can work in it. There the
# test is that the installer says so and stops, with the pinned programs installed. A machine must pass all of it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
installer=$here/install.sh
pin() { sed -n "s/^$1=//p" "$installer"; }
runner_version=$(pin RUNNER_VERSION) node_version=$(pin NODE_VERSION)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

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

[ ! -e /opt/harbor ] || fail "this machine already has /opt/harbor: the test is for a fresh machine"

sh "$installer" --dry-run >"$out/dry" 2>&1 || fail "a dry run failed" "$out/dry"
if [ -e /opt/harbor ] || id harbor >/dev/null 2>&1; then fail "a dry run changed the machine"; fi
grep -q "$(pin "RUNNER_SHA256_$(uname -m)")" "$out/dry" || fail "the plan does not name the runner's SHA-256" "$out/dry"
ok "a dry run prints the plan and changes nothing"

sh "$installer" --dry-run --from https://example.invalid/rc/ >"$out/from" 2>&1 || fail "a dry run with --from failed" "$out/from"
grep -q "runner *https://example.invalid/rc/harbor-runner-$runner_version-linux-$(uname -m).tar.gz" "$out/from" ||
  fail "the plan does not download the runner from the folder --from names" "$out/from"
ok "--from names the folder the runner comes from, and the pinned file is still the one asked for"

sh "$installer" --token-stdin >"$out/args" 2>&1 && fail "--token-stdin without --url was taken"
sh "$installer" --code harbor_e_0 >"$out/args" 2>&1 && fail "--code without --url was taken"
sh "$installer" --url http://127.0.0.1:9 --code '' >"$out/args" 2>&1 && fail "a code of nothing was taken"
sh "$installer" --url http://127.0.0.1:9 --code harbor_e_0 --token-stdin >"$out/args" 2>&1 && fail "a code and a token were both taken"
sh "$installer" --url http://127.0.0.1:9 --code harbor_e_0 --name other >"$out/args" 2>&1 && fail "a name was taken beside a code"
sh "$installer" --nonsense >"$out/args" 2>&1 && fail "an unknown option was taken"
[ ! -e /opt/harbor ] || fail "options that were refused changed the machine"
ok "options it does not know, or that cannot work together, are refused"

# A download that is not the pinned file is never installed.
sed 's/^\(NODE_SHA256_[a-z0-9_]*\)=.*/\1=0000000000000000000000000000000000000000000000000000000000000000/' "$installer" >"$out/tampered.sh"
sh "$out/tampered.sh" >"$out/tampered" 2>&1 && fail "a Node with another SHA-256 was installed" "$out/tampered"
grep -q 'is not the file this installer pins' "$out/tampered" || fail "it failed, but not for the SHA-256" "$out/tampered"
[ ! -e /opt/harbor/node ] || fail "a Node with another SHA-256 was left on the machine"
ok "a download with another SHA-256 is refused and nothing of it is kept"

programs() {
  case $(/opt/harbor/bin/runner --version) in "runner $runner_version "* | "runner $runner_version") ;; *) false ;; esac || fail "the runner is not $runner_version: $(/opt/harbor/bin/runner --version)"
  [ "$(/opt/harbor/node/bin/node --version)" = "v$node_version" ] || fail "Node is not $node_version"
  id harbor >/dev/null 2>&1 || fail "there is no user harbor"
}
done_on() { printf '\nall %s passed on %s, %s\n' "$n" "$(uname -m)" "$(sed -n 's/^PRETTY_NAME="\{0,1\}\([^"]*\)"\{0,1\}$/\1/p' /etc/os-release)"; }

if [ "${1:-}" = --container ] && ! runuser -u nobody -- unshare -Ur true 2>/dev/null; then
  sh "$installer" >"$out/first" 2>&1 && fail "it went on where no sandbox can work" "$out/first"
  grep -q 'the sandbox does not work here' "$out/first" || fail "it failed, but not for the sandbox" "$out/first"
  programs
  ok "where the host allows no user namespaces, it installs the runner $runner_version and Node $node_version, says the sandbox cannot work, and stops"
  done_on
  exit 0
fi

# Run as CI's machines do, with another user's settings folder named in the environment: the runner's own are used.
# And from a shell that keeps what it makes to itself, as a careful root's does: the user harbor must still run it.
(umask 077 && XDG_CONFIG_HOME=/root/.config sh "$installer") >"$out/first" 2>&1 || fail "the install failed" "$out/first"
programs
runuser -u harbor -- /opt/harbor/bin/runner --version >/dev/null 2>&1 || fail "the user harbor cannot run the runner that root installed under a tight umask"
grep -q 'the sandbox works for it' "$out/first" || fail "the sandbox was not checked" "$out/first"
grep -q 'not signed in' "$out/first" || fail "it did not say that nothing is signed in" "$out/first"
ok "it installs the runner $runner_version and Node $node_version, and the sandbox works for the user harbor"

sh "$installer" >"$out/second" 2>&1 || fail "a second run failed" "$out/second"
grep -q '^changed      nothing' "$out/second" || fail "a second run changed something" "$out/second"
ok "a second run changes nothing"

# A token the switchboard does not take (here: no switchboard at all) is an error, and leaves nothing signed in.
printf 'harbor_r_not-a-token' | sh "$installer" --url http://127.0.0.1:9 --token-stdin >"$out/refused" 2>&1 &&
  fail "a sign-in that could not have worked was reported as done" "$out/refused"
sh "$installer" >"$out/third" 2>&1 || fail "the run after a refused sign-in failed" "$out/third"
grep -q 'not signed in' "$out/third" || fail "a refused sign-in left the runner signed in" "$out/third"
# The same for a code, and by what the runner says of it: that it was the code it was handed, by standard input.
# The runner pinned here until 0.2.4 is out knows no codes, and then the installer must say so itself.
case $runner_version in
  0.2.[0-3]) by_hand='is from before codes' by_stdin='is from before codes' ;;
  *) by_hand='could not reach the switchboard' by_stdin='no code came on standard input' ;;
esac
sh "$installer" --url http://127.0.0.1:9 --code harbor_e_not-a-code >"$out/refused" 2>&1 &&
  fail "a code that could not have worked was reported as done" "$out/refused"
grep -q "$by_hand" "$out/refused" || fail "the code failed, but not as a code does" "$out/refused"
sh "$installer" --url http://127.0.0.1:9 --code-stdin </dev/null >"$out/refused" 2>&1 &&
  fail "a code that never came was reported as done" "$out/refused"
grep -q "$by_stdin" "$out/refused" || fail "the code on standard input failed, but not as a code does" "$out/refused"
sh "$installer" >"$out/third" 2>&1 || fail "the run after a refused code failed" "$out/third"
grep -q 'not signed in' "$out/third" || fail "a refused code left the runner signed in" "$out/third"
ok "a sign-in that fails is an error, and leaves the runner signed out"

home=$(getent passwd harbor | cut -d: -f6)
(cd "$home" && runuser -u harbor -- env -i HOME="$home" PATH="/opt/harbor/node/bin:/usr/local/bin:/usr/bin:/bin" \
  runner probe opencode --handshake-only --sandbox --timeout 300) >"$out/probe" 2>&1 || fail "a harness did not start in the sandbox" "$out/probe"
ok "a harness starts in the sandbox, on the installed Node"
done_on
