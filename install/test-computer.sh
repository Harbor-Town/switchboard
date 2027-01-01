#!/bin/sh
# Tests computer.sh as the person whose computer it is, not as root: from nothing to an agent that answers, with the
# runner kept running by launchd or systemd, and off again.
#
#   sh install/test-computer.sh <folder of the runner's release> <folder with test-switchboard and mock-harness>
#
# The first folder holds harbor-runner-<version>-<os>-<arch>.tar.gz, which computer.sh is pinned to here. The second is a
# build's (target/debug), for the switchboard and the harness, with the tests' Postgres up. On Linux it is for a machine
# made for the test: it installs in the home folder of whoever runs it. On a Mac the home folder is one of its own.
# In "a && b || fail", fail is to run when either is false:
# shellcheck disable=SC2015
set -eu
here=$(cd "$(dirname "$0")" && pwd)
files=$(cd "$1" && pwd) built=$(cd "$2" && pwd)
# Short, and not where macOS asks before a program may read: a runner started by launchd would wait for the answer.
out=$(mktemp -d /tmp/harbor-test.XXXXXX)
out=$(cd "$out" && pwd -P)
fail() {
  printf 'FAILED  %s\n' "$1" >&2
  [ -z "${2:-}" ] || cat "$2" >&2
  exit 1
}
n=0
ok() {
  n=$((n + 1))
  printf 'ok %s  %s\n' "$n" "$1"
}
case $(uname -m) in arm64) arch=aarch64 ;; *) arch=$(uname -m) ;; esac
if [ "$(uname -s)" = Darwin ]; then
  os=macos prefix=MAC
  mkdir "$out/home"
  # What bash reads on this Mac, until there is a .bash_profile.
  echo '# mine' >"$out/home/.profile"
  export HOME="$out/home"
  service=$HOME/Library/LaunchAgents/town.harbor.runner.plist
  [ ! -e "$service" ] && ! launchctl list town.harbor.runner >/dev/null 2>&1 || fail "this Mac already keeps a runner"
else
  os=linux prefix=RUNNER
  service=$HOME/.config/systemd/user/harbor-runner.service
  # A machine nobody has signed in to at a terminal has no systemd of theirs running yet.
  XDG_RUNTIME_DIR=/run/user/$(id -u)
  export XDG_RUNTIME_DIR
  [ -S "$XDG_RUNTIME_DIR/bus" ] || sudo loginctl enable-linger "$(id -un)"
  for _ in $(seq 60); do [ -S "$XDG_RUNTIME_DIR/bus" ] && break || sleep 0.5; done
fi
place=$HOME/.local/share/harbor link=$HOME/.local/bin/harbor
[ ! -e "$place" ] && [ ! -e "$link" ] || fail "this computer already has Harbor: the test is for one without"
end() {
  [ ! -e "$service" ] || "$link" setup --remove >/dev/null 2>&1 || :
  [ -z "${switchboard:-}" ] || kill "$switchboard" 2>/dev/null || :
  rm -rf "${out:?}" "${HOME:?}/.local/share/harbor" "${HOME:?}/.local/bin/harbor"
}
trap end EXIT
export HARBOR_HOME="$out/settings" HARBOR_TOKEN_STORE=file

file=$(cd "$files" && ls harbor-runner-*-$os-"$arch".tar.gz)
version=${file#harbor-runner-} version=${version%-"$os"-*}
if command -v sha256sum >/dev/null 2>&1; then sha=$(sha256sum "$files/$file"); else sha=$(shasum -a 256 "$files/$file"); fi
# pinned <sha256>: computer.sh for these files.
pinned() { sed "s|^${prefix}_VERSION=.*|${prefix}_VERSION=$version|; s|^${prefix}_SHA256_$arch=.*|${prefix}_SHA256_$arch=$1|" "$here/computer.sh"; }
pinned "${sha%% *}" >"$out/computer.sh"
pinned 0000000000000000000000000000000000000000000000000000000000000000 >"$out/other.sh"
# Where there is no Node, for its own to be used.
install() { PATH=/usr/bin:/bin:/usr/sbin:/sbin SHELL=/bin/bash sh "$out/computer.sh" --from "$files" "$@"; }

install --dry-run >"$out/dry" 2>&1 || fail "a dry run failed" "$out/dry"
[ ! -e "$place" ] || fail "a dry run changed the computer"
grep -q "${sha%% *}" "$out/dry" || fail "the plan does not name the SHA-256" "$out/dry"
ok "a dry run prints the plan and changes nothing"

# node_is <version>: what the plan says of Node on a computer that has this one.
mkdir -p "$out/theirs"
printf '#!/bin/sh\n' >"$out/theirs/npx"
node_is() {
  printf '#!/bin/sh\necho %s\n' "$1" >"$out/theirs/node"
  chmod +x "$out/theirs/node" "$out/theirs/npx"
  PATH=$out/theirs:/usr/bin:/bin:/usr/sbin:/sbin sh "$out/computer.sh" --from "$files" --dry-run | sed -n 's/^ *node  *//p'
}
case $(node_is v20.19.0) in https://nodejs.org/*) ;; *) fail "a Node too old for the agents' programs is used" ;; esac
case $(node_is v22.1.0) in yours:*) ;; *) fail "a Node that is new enough is not used" ;; esac
ok "the Node there is used from 22 on, and one from before is not"

if sh "$out/other.sh" --from "$files" --no-setup --no-path >"$out/other" 2>&1; then fail "a file with another SHA-256 was installed"; fi
grep -q 'is not the file this installer pins' "$out/other" || fail "it does not say the file is another" "$out/other"
[ ! -e "$place/bin" ] || fail "a file with another SHA-256 was installed"
ok "a file with another SHA-256 is refused"

# Only to try Harbor: `harbor try` says no to an option it does not know, which shows that it was reached.
if install --try --not-an-option >"$out/try" 2>&1; then fail "harbor try took what it was given" "$out/try"; fi
grep -q 'harbor try \[--no-browser\]' "$out/try" || fail "it does not end in harbor try" "$out/try"
"$link" --version | grep -q '^harbor [0-9]' || fail "harbor is not there to be tried"
[ ! -e "$place/node" ] && [ ! -e "$service" ] || fail "more than harbor was installed to try it" "$out/try"
echo older >"$place/harbor.sha256"
install --no-setup >"$out/update" 2>&1 || fail "what was tried is not updated" "$out/update"
[ ! -e "$place/node" ] && [ ! -e "$place/restart" ] || fail "an update made it more than it was" "$out/update"
rm -rf "$place" "$link"
ok "to try Harbor it installs the command and nothing else, and an update leaves it so"

[ "$os" = macos ] && shell=$HOME/.profile || shell=$HOME/.bashrc
install --no-setup >"$out/first" 2>&1 || fail "it does not install" "$out/first"
"$link" --version | grep -q '^harbor [0-9]' || fail "harbor does not start from its link"
"$place/node/bin/node" --version >/dev/null || fail "Node was not installed where there was none" "$out/first"
"$link" runner --version | grep -q '^runner [0-9]' || fail "harbor does not reach the runner beside it"
install --no-setup >"$out/second" 2>&1 || fail "a second run fails" "$out/second"
[ "$(grep -c 'already installed' "$out/second")" = 2 ] || fail "a second run installs again" "$out/second"
[ "$(grep -c 'Added by Harbor' "$shell")" = 1 ] || fail "the line for the shell is not there once" "$shell"
[ "$os" = linux ] || [ ! -e "$HOME/.bash_profile" ] || fail "a new .bash_profile hides the .profile there was"
if install --try >"$out/try" 2>&1; then fail "harbor try took the place of a computer that hosts agents"; fi
grep -q 'has Harbor already' "$out/try" || fail "it does not say that Harbor is there" "$out/try"
(cd "$files/.." && install --no-setup --from "${files##*/}") >"$out/relative" 2>&1 || fail "a folder named from here is not found" "$out/relative"
ok "it installs harbor, the runner and Node, without root, and once"

# A switchboard, and someone signed in to it as `harbor login` leaves them.
mkfifo "$out/hold"
"$built/test-switchboard" <"$out/hold" >"$out/switchboard" 2>"$out/switchboard.err" &
switchboard=$!
exec 9>"$out/hold"
for _ in $(seq 60); do [ -s "$out/switchboard" ] && break || sleep 0.5; done
said() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$2" | head -n 1; }
url=$(said url "$out/switchboard")
[ -n "$url" ] || fail "the test switchboard did not start" "$out/switchboard.err"
mkdir -p "$out/dev" "$HARBOR_HOME"
(cd "$out/dev" && SB_ADMIN_TOKEN=$(said admin_token "$out/switchboard") "$link" init --url "$url" --org computer >/dev/null)
tr -d ' \n' <"$out/dev/.harbor.json" >"$out/dev/flat"
printf '{"url":"%s","org":"computer","person":"me"}' "$url" >"$HARBOR_HOME/person.json"
printf '%s %s' "$(said person_token "$out/dev/flat")" "$url" >"$HARBOR_HOME/person-cli.token"
cp "$built/mock-harness" "$place/bin/"

running() { pgrep -f "$place/bin/runner run" || :; }
: >"$place/only-harbor"
install --harness mock --computer mine --agent scout </dev/null >"$out/setup" 2>&1 || fail "it does not end with an agent" "$out/setup"
[ -f "$service" ] && [ -n "$(running)" ] || fail "no service keeps the runner" "$out/setup"
"$link" ask --no-input scout "hello there" >"$out/answer" 2>&1 || fail "the agent does not answer" "$out/answer"
grep -q 'hello there' "$out/answer" || fail "the agent answers something else" "$out/answer"
[ ! -e "$place/only-harbor" ] || fail "setting it up leaves it marked as only for trying"
ok "it ends with an agent that answers, on a runner the computer keeps running"

first=$(running)
install </dev/null >"$out/again" 2>&1 || fail "it cannot be run again" "$out/again"
[ "$(running)" = "$first" ] || fail "running it again stopped a runner that was well" "$out/again"
ok "run again it leaves the runner alone"

echo older >"$place/harbor.sha256"
# Cut short after the programs were replaced: the next run has nothing to install, and starts the new runner all the same.
install --no-setup >"$out/short" 2>&1 || fail "another version cannot be put in its place" "$out/short"
[ "$(running)" = "$first" ] || fail "--no-setup stopped the runner" "$out/short"
install </dev/null >"$out/newer" 2>&1 || fail "another version cannot be put in its place" "$out/newer"
[ -n "$(running)" ] && [ "$(running)" != "$first" ] || fail "the runner is still the one from before" "$out/newer"
"$link" ask --no-input scout "and now" >"$out/answer" 2>&1 || fail "the agent does not answer after an update" "$out/answer"
ok "another version is the one that then runs"

# What `harbor update` does once the installer has replaced the programs. The download before it is the lab's to test.
before=$(running)
: >"$place/restart"
"$link" update --started >"$out/started" 2>&1 || fail "an update does not start the new runner" "$out/started"
grep -q 'started and connected' "$out/started" && [ ! -e "$place/restart" ] || fail "an update does not see the runner back" "$out/started"
[ -n "$(running)" ] && [ "$(running)" != "$before" ] || fail "an update left the runner from before" "$out/started"
[ "$(cat "$place/version")" = "$version" ] || fail "the version is not written down for harbor update"
"$link" ask --no-input scout "after it" >"$out/answer" 2>&1 || fail "the agent does not answer after harbor update" "$out/answer"
ok "harbor update starts the new runner, and its agent answers"

"$link" setup --remove >"$out/remove" 2>&1 || fail "it cannot be taken off" "$out/remove"
for _ in $(seq 20); do [ -z "$(running)" ] && break || sleep 0.5; done
[ ! -e "$service" ] && [ -z "$(running)" ] || fail "the runner still runs" "$out/remove"
ok "harbor setup --remove stops it"
