#!/bin/sh
# Tests a runner and a switchboard on one machine, each put there by its own installer: that the command harbor is one
# program which reaches both, whichever came first, and that one of them taken off leaves the other as it was.
#
#   sh install/test-both.sh <runner|switchboard> <folder of the runner's release> [image]
#
# The first word is which is installed first. The folder holds the runner's .tar.gz and a SHA256SUMS, which install.sh is
# pinned to here. Run it as root on a machine made for the test, with Docker.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
first=$1 files=$(cd "$2" && pwd) image=${3:-}
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
fail() {
  printf 'FAILED  %s\n' "$1" >&2
  [ -z "${2:-}" ] || cat "$2" >&2
  exit 1
}
ok() { printf 'ok  %s\n' "$1"; }
for there in /opt/harbor /opt/harbor-command /opt/harbor-switchboard; do
  [ ! -e $there ] || fail "this machine already has $there: the test is for a fresh machine"
done

# The runner is not published yet, and its installer takes https alone: this curl gives it the files of the folder, and
# everything else is the real one's.
mkdir "$out/bin"
# shellcheck disable=SC2016 # What is written is for that curl to expand.
printf '#!/bin/sh\nfor a in "$@"; do case $a in https://release.test/*) want=${a##*/} ;; esac; done\n[ -n "${want:-}" ] || exec %s "$@"\nwhile [ "$1" != -o ]; do shift; done\nexec cp "%s/$want" "$2"\n' \
  "$(command -v curl)" "$files" >"$out/bin/curl"
chmod 755 "$out/bin/curl"
cp "$here/install.sh" "$here/pins.sh" "$here/switchboard.sh" "$here/computer.sh" "$here/install.ps1" "$out/"
version=$(sed -n 's/.*harbor-runner-\(.*\)-linux-x86_64\.tar\.gz$/\1/p' "$files/SHA256SUMS")
sh "$out/pins.sh" --from "$files/SHA256SUMS" "$version" >/dev/null || fail "the runner's installer could not be pinned to $version"

put_runner() { PATH="$out/bin:$PATH" sh "$out/install.sh" --from https://release.test >"$out/runner" 2>&1 || fail "the runner's installer failed" "$out/runner"; }
put_switchboard() {
  sh "$here/switchboard.sh" --database-here --org acme ${image:+--image "$image"} >"$out/switchboard" 2>&1 ||
    fail "the switchboard's installer failed" "$out/switchboard"
}
runner_answers() { harbor runner --version | grep -q '^runner [0-9]' || fail "harbor does not reach the runner"; }
switchboard_answers() { [ "$(harbor org add acme)" = 'acme is there already' ] || fail "harbor does not reach the switchboard"; }

if [ "$first" = runner ]; then
  put_runner
  runner_answers
  if harbor org add acme >"$out/none" 2>&1; then fail "harbor found a switchboard where there is none" "$out/none"; fi
  grep -q 'there is none on this machine' "$out/none" || fail "it does not say there is no switchboard" "$out/none"
  put_switchboard
else
  put_switchboard
  switchboard_answers
  if harbor runner --version >"$out/none" 2>&1; then fail "harbor found a runner where there is none" "$out/none"; fi
  grep -q 'there is no runner on this machine' "$out/none" || fail "it does not say there is no runner" "$out/none"
  put_runner
fi
runner_answers
switchboard_answers
ok "with the $first put there first, harbor reaches both"

runner --version >/dev/null || fail "the command runner is gone"
put_runner
put_switchboard
grep -q '^changed      nothing' "$out/switchboard" || fail "the switchboard's installer found something to change after the runner's" "$out/switchboard"
grep -q '^changed      nothing' "$out/runner" || fail "the runner's installer found something to change after the switchboard's" "$out/runner"
ok "each installer run again changes nothing of the other's"

# As the guides take each off a machine.
if [ "$first" = runner ]; then
  rm -rf /opt/harbor /usr/local/bin/runner
  switchboard_answers
  if harbor runner --version >/dev/null 2>&1; then fail "harbor runs a runner that is gone"; fi
else
  docker compose -p harbor-switchboard down -v >/dev/null 2>&1
  rm -rf /opt/harbor-switchboard
  runner_answers
  if harbor org add acme >/dev/null 2>&1; then fail "harbor reached a switchboard that is gone"; fi
fi
ok "with one taken off, harbor still reaches the other and says the first is gone"
