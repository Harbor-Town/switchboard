#!/bin/sh
# Makes this Linux machine a Harbor runner: the machine where agents live. Run it as root:
#
#   sh install.sh --url https://switchboard.example
#
# It does the same things in the same order every time, and a second run changes only what is not yet as it should be:
#
#   1. checks the machine, and installs the few system commands that are missing (the sandbox is bubblewrap);
#   2. downloads Node, which the harnesses run on, and keeps it only if it is the file pinned below;
#   3. downloads the runner, and keeps it only if it is the file pinned below. The command harbor comes with it from
#      0.4.2 on, and goes in /usr/local/bin;
#   4. lets bubblewrap make its sandbox where AppArmor would stop it (Ubuntu 24.04 and later);
#   5. makes the user `harbor`, which the runner and its agents run as, and checks that the sandbox works for it;
#   6. signs the runner in to the switchboard, when --url is given;
#   7. runs it as a service that starts with the machine, once it is signed in.
#
# Everything it downloads is named below with its SHA-256, so this file says exactly what ends up on the machine.
# `--dry-run` prints what it would do and changes nothing. Nothing here reads, prints or stores a token or a code:
# `--token-stdin` and `--code-stdin` hand this script's standard input to `runner login` untouched, and the code of
# `--code` is handed to it the same way, so it is on no command line but this script's own.
#
#   --url URL        the switchboard to sign in to. `runner login` then shows a short code and a page to type it into,
#                    in a browser on any machine. Without --url the machine is set up and nothing is signed in.
#   --code CODE      with --url: the code that "Add a machine" in the Harbor app gave. Nothing is typed anywhere: the
#                    machine becomes a runner of whoever asked for the code, under the name they gave it there. A code
#                    works once, and for some minutes. Other users of this machine can read a command line while it
#                    runs: where that matters, use --code-stdin
#   --code-stdin     the same, with the code on standard input
#   --name NAME      the runner's name in its org (default: the machine's name). Not with a code, which has its name
#   --harness NAME   what an agent that names no harness runs on: claude, codex, gemini, opencode, or a command line
#   --token-stdin    with --url: the runner is already made, and its token is on standard input
#   --from URL       the folder the runner is downloaded from, such as a release candidate's on GitHub (default: its
#                    release's folder on dl.harbor.town). It is still kept only if it is the file pinned below
#   --dry-run        print the plan and stop
set -eu
# What is installed is for the user harbor to run, not for root alone: a shell with a tight umask would otherwise
# leave a runner nobody but root can start. What is secret is kept by `runner login` itself, with its own rights.
umask 022

# What is installed. Only install/pins.sh changes these lines, and `pins.sh --check` compares them with the lists
# their publishers serve.
RUNNER_VERSION=0.4.0
RUNNER_SHA256_x86_64=7d4af1eaee3c88621517625ec01a1c355b0af058ae26720c86daa16c0fd265c6
RUNNER_SHA256_aarch64=9d7fc82a2fa39685bbb0f834545121305534c81ec7e2fba754dd599a7f6122ce
NODE_VERSION=22.12.0
NODE_SHA256_x64=22982235e1b71fa8850f82edd09cdae7e3f32df1764a9ec298c72d25ef2c164f
NODE_SHA256_arm64=8cfd5a8b9afae5a2e0bd86b0148ca31d2589c0ea669c2d0b11c132e35d90ed68
RUNNER_FROM=https://dl.harbor.town/harbor
NODE_FROM=https://nodejs.org/dist

# Where it goes.
PREFIX=/opt/harbor
RUN_AS=harbor
UNIT=/etc/systemd/system/harbor-runner.service
SERVICE_PATH=$PREFIX/node/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

say() { printf '%s\n' "$*"; }
step() { printf '\n== %s\n' "$*"; }
die() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

# == The command harbor. These lines are the same in install.sh and switchboard.sh, and test-command.sh holds them to
# it: either installer may be the first on a machine, or the only one. It is one program for both, in a folder of its
# own, so that taking one of the two off the machine leaves the other its command.
HARBOR=/opt/harbor-command/harbor
COMMAND=/usr/local/bin/harbor
# harbors_own <path>: whether it is Harbor's: the program, a link to it or to its link, even one that leads nowhere
# now, or the short script switchboard.sh writes where the program does not run.
harbors_own() {
  [ "$1" = "$HARBOR" ] || [ "$(readlink -f "$1" 2>/dev/null)" = "$HARBOR" ] && return
  case $(readlink "$1" 2>/dev/null) in "$HARBOR" | "$COMMAND") return ;; esac
  grep -q "^# Written by Harbor's installer (switchboard.sh)" "$1" 2>/dev/null
}
# another_harbor: another program by that name, where the command goes or where this shell finds it, which the command
# could come before. One only on somebody else's PATH is not seen from here.
another_harbor() {
  for found in "$COMMAND" "$(command -v harbor 2>/dev/null || :)"; do
    if [ -e "$found" ] || [ -L "$found" ]; then
      harbors_own "$found" || { printf '%s' "$found" && return; }
    fi
  done
}
# version_of <program>: what it says it is, or nothing.
version_of() { "$1" --version 2>/dev/null | sed -n '1s/^harbor \([0-9][^ ]*\).*/\1/p'; }
# put_harbor <file>: keep this one, unless a newer one is there: the other installer may be ahead of this one.
put_harbor() {
  (umask 022 && mkdir -p "${HARBOR%/*}" && cp "$1" "$HARBOR.new" && chmod 755 "$HARBOR.new") 2>/dev/null || return 1
  new=$(version_of "$HARBOR.new") has=$(version_of "$HARBOR")
  if [ -z "$new" ]; then
    rm -f "$HARBOR.new"
    return 1
  elif [ -n "$has" ] && [ "$has" != "$new" ] && [ "$(printf '%s\n' "$has" "$new" | sort -V | tail -n 1)" = "$has" ]; then
    rm -f "$HARBOR.new"
    say "command      harbor $has is here already and newer than $new, so it stays"
  else
    mv -f "$HARBOR.new" "$HARBOR"
  fi
}
# link_harbor: have it found by its name, and leave in $command what to type for it.
link_harbor() {
  command=$HARBOR
  theirs=$(another_harbor)
  if [ -n "$theirs" ]; then
    say "left alone   $theirs, which is another program: Harbor's is $HARBOR"
    return
  fi
  # A system whose /usr is read-only goes without the short name.
  if [ "$(readlink "$COMMAND" 2>/dev/null)" != "$HARBOR" ] &&
    ! { (umask 022 && mkdir -p "${COMMAND%/*}") && ln -sf "$HARBOR" "$COMMAND"; } 2>/dev/null; then
    say "went without $COMMAND, which cannot be written here: use $HARBOR"
    return
  fi
  # Where sudo does not look in /usr/local/bin (Fedora, Amazon Linux), the whole path is what works.
  case ":$PATH:" in *":${COMMAND%/*}:"*) command=harbor ;; *) command=$COMMAND ;; esac
}
# == The end of the lines that are the same.

url='' name='' harness='' code='' from='' given='' dry_run=0
# give <how>: how the sign-in is handed over, which is one way at most.
give() {
  [ -z "$given" ] || [ "$given" = "$1" ] || die "--$given and --$1 are two ways to sign in: give one"
  given=$1
}
while [ $# -gt 0 ]; do
  case $1 in
    --url | --name | --harness | --code | --from)
      [ $# -ge 2 ] || die "$1 needs a value"
      case $1 in
        --url) url=$2 ;; --name) name=$2 ;; --harness) harness=$2 ;; --code) code=$2 && give code ;; --from) from=$(printf '%s' "$2" | sed 's:/*$::'); [ -n "$from" ] || die "--from needs the folder the runner is in" ;;
      esac
      shift 2
      ;;
    --token-stdin) give token-stdin && shift ;;
    --code-stdin) give code-stdin && shift ;;
    --dry-run) dry_run=1 && shift ;;
    -h | --help)
      sed -n '2,/^set -eu$/p' "$0" | sed '$d; s/^# \{0,1\}//'
      exit 0
      ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
done
[ -z "$given" ] || [ -n "$url" ] || die "--$given needs --url: the switchboard it is for"
[ "$given" != code ] || [ -n "$code" ] || die "--code needs the code"
case $given in code*) [ -z "$name" ] || die "--name is not for a machine added with a code: its name was given where the code was asked for" ;; esac
# A runner from before 0.2.4 knows no codes, and would sign in by the browser instead. Until this file pins a later
# one, it refuses a code; pins.sh then leaves this check with nothing to refuse, and it goes.
case $given:$RUNNER_VERSION in
  code*:0.[01].* | code*:0.2.[0-3]) die "this installer pins the runner $RUNNER_VERSION, which is from before codes. Use the installer of a release from 0.2.4 on: harbor-install-<version>-linux.sh among its files" ;;
esac
# Standard input is kept aside for the sign-in alone, so that no other command here can read a token from it.
exec 3<&0 </dev/null

[ "$(uname -s)" = Linux ] || die "this is the installer for Linux. On Windows use install.ps1; on a Mac the runner comes with the Harbor app"
case $(uname -m) in
  x86_64) arch=x86_64 node_arch=x64 runner_sha=$RUNNER_SHA256_x86_64 node_sha=$NODE_SHA256_x64 ;;
  aarch64 | arm64) arch=aarch64 node_arch=arm64 runner_sha=$RUNNER_SHA256_aarch64 node_sha=$NODE_SHA256_arm64 ;;
  *) die "there is no runner for a $(uname -m) machine: only x86_64 and aarch64" ;;
esac
runner_file=harbor-runner-$RUNNER_VERSION-linux-$arch
runner_url=${from:-$RUNNER_FROM/$RUNNER_VERSION}/$runner_file.tar.gz
node_file=node-v$NODE_VERSION-linux-$node_arch
node_url=$NODE_FROM/v$NODE_VERSION/$node_file.tar.xz

# The commands this needs, each with the package that has it where apt-get or dnf installs packages.
#   command:apt package:dnf package
NEEDS='curl:curl:curl tar:tar:tar gzip:gzip:gzip xz:xz-utils:xz sha256sum:coreutils:coreutils
useradd:passwd:shadow-utils runuser:util-linux:util-linux bwrap:bubblewrap:bubblewrap'
missing_commands='' apt_packages='' dnf_packages=''
for need in $NEEDS; do
  command=${need%%:*} packages=${need#*:}
  command -v "$command" >/dev/null 2>&1 && continue
  missing_commands="$missing_commands $command"
  apt_packages="$apt_packages ${packages%%:*}"
  dnf_packages="$dnf_packages ${packages#*:}"
done
# Without the certificate authorities no download can be checked to come from where it says.
[ -e /etc/ssl/certs/ca-certificates.crt ] || [ -e /etc/pki/tls/certs/ca-bundle.crt ] || {
  missing_commands="$missing_commands (certificate-authorities)"
  apt_packages="$apt_packages ca-certificates"
  dnf_packages="$dnf_packages ca-certificates"
}

step "The plan"
say "machine      $(uname -m), $(sed -n 's/^PRETTY_NAME="\{0,1\}\([^"]*\)"\{0,1\}$/\1/p' /etc/os-release 2>/dev/null)"
say "missing      ${missing_commands:- nothing}"
say "node         $node_url"
say "  sha256     $node_sha"
say "  into       $PREFIX/node"
say "runner       $runner_url"
say "  sha256     $runner_sha"
say "  into       $PREFIX/bin/runner"
say "command      harbor, from 0.4.2 on: $HARBOR, with a link to it at $COMMAND"
say "runs as      the user $RUN_AS"
case $given in
  token-stdin) how=', with the token on standard input' ;;
  code-stdin) how=', with the code on standard input' ;;
  code) how=', with the code given' ;;
  *) how='' ;;
esac
say "sign-in      ${url:-none: set up only}$how"
say "service      $UNIT"
if [ "$dry_run" = 1 ]; then
  say
  say "A dry run: nothing was changed."
  exit 0
fi
[ "$(id -u)" = 0 ] || die "run this as root: it installs programs, makes a user and a service"

changed=0

step "1. System commands"
if [ -z "$missing_commands" ]; then
  say "all here"
elif command -v apt-get >/dev/null 2>&1; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  # shellcheck disable=SC2086 # a list of packages, one word each
  apt-get install -y -qq --no-install-recommends $apt_packages >/dev/null
  say "installed:$apt_packages"
  changed=1
elif command -v dnf >/dev/null 2>&1; then
  # shellcheck disable=SC2086
  dnf install -y -q $dnf_packages >/dev/null
  say "installed:$dnf_packages"
  changed=1
else
  die "these are missing and this machine has neither apt-get nor dnf to install them: $missing_commands. Install them and run this again"
fi

# fetch <url> <sha256> <file>: download a file, and keep it only if it is the one pinned.
fetch() {
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$3" "$1" || die "could not download $1"
  got=$(sha256sum "$3" | cut -d' ' -f1)
  [ "$got" = "$2" ] || die "$1 is not the file this installer pins: its SHA-256 is $got, not $2. Nothing of it was installed"
}

# What is installed is remembered by its SHA-256, so a second run downloads nothing.
installed() { [ "$(cat "$1" 2>/dev/null)" = "$2" ]; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$PREFIX/bin"

step "2. Node $NODE_VERSION"
if installed "$PREFIX/node.sha256" "$node_sha" && [ -x "$PREFIX/node/bin/node" ]; then
  say "already installed"
else
  fetch "$node_url" "$node_sha" "$work/node.tar.xz"
  rm -rf "$PREFIX/node" "$PREFIX/node.sha256"
  mkdir "$PREFIX/node"
  tar -xJf "$work/node.tar.xz" -C "$PREFIX/node" --strip-components=1 --no-same-owner
  say "$node_sha" >"$PREFIX/node.sha256"
  say "installed in $PREFIX/node"
  changed=1
fi
"$PREFIX/node/bin/node" --version >/dev/null || die "this Node does not start on this machine"

step "3. The runner $RUNNER_VERSION"
# with-harbor: this release came with the command harbor, so one that is gone or broken is fetched again.
if installed "$PREFIX/runner.sha256" "$runner_sha" && [ -x "$PREFIX/bin/runner" ] &&
  { [ ! -e "$PREFIX/with-harbor" ] || [ -n "$(version_of "$HARBOR")" ]; }; then
  say "already installed"
else
  fetch "$runner_url" "$runner_sha" "$work/runner.tar.gz"
  tar -xzf "$work/runner.tar.gz" -C "$work" --no-same-owner
  rm -f "$PREFIX/runner.sha256"
  # Put beside the old one and renamed over it, so a runner that is running keeps the file it started from.
  install -m 755 "$work/$runner_file/runner" "$PREFIX/bin/runner.new"
  mv -f "$PREFIX/bin/runner.new" "$PREFIX/bin/runner"
  # The command harbor comes with the runner from 0.4.2 on.
  rm -f "$PREFIX/with-harbor"
  if [ -f "$work/$runner_file/harbor" ]; then
    put_harbor "$work/$runner_file/harbor" || die "the command harbor does not start on this machine, or $HARBOR cannot be written"
    : >"$PREFIX/with-harbor"
  fi
  say "$runner_sha" >"$PREFIX/runner.sha256"
  say "installed in $PREFIX/bin"
  changed=1
fi
"$PREFIX/bin/runner" --version >/dev/null || die "this runner does not start on this machine: its C library may be too old"
ln -sf "$PREFIX/bin/runner" /usr/local/bin/runner
command=''
if [ -x "$HARBOR" ]; then link_harbor; fi

step "4. AppArmor"
# Ubuntu 24.04 and later refuse user namespaces to a program without an AppArmor profile, and bubblewrap has none.
if [ -d /etc/apparmor.d ] && [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null)" = 1 ]; then
  profile='abi <abi/4.0>,
include <tunables/global>
profile bwrap /usr/bin/bwrap flags=(unconfined) {
  userns,
}'
  # Later releases of Ubuntu come with a profile of their own for bubblewrap, which must stay the one in force.
  theirs=$(grep -lsE '^[[:space:]]*profile[^{]*[[:space:]]/usr/bin/bwrap[[:space:]]' /etc/apparmor.d/* | grep -vx /etc/apparmor.d/bwrap | head -n 1 || true)
  if [ -n "$theirs" ]; then
    say "this system has its own profile for bubblewrap: $theirs"
  elif [ "$(cat /etc/apparmor.d/bwrap 2>/dev/null)" = "$profile" ]; then
    say "bubblewrap already has its profile"
  else
    command -v apparmor_parser >/dev/null || die "this machine keeps user namespaces from programs with no AppArmor profile, and has no apparmor_parser to load one for bubblewrap. Install the package apparmor"
    # Kept only once it is loaded: a profile that is there is taken as loaded by the next run.
    say "$profile" >"$work/bwrap.profile"
    apparmor_parser -r "$work/bwrap.profile" || die "AppArmor did not take the profile for bubblewrap"
    install -m 644 "$work/bwrap.profile" /etc/apparmor.d/bwrap
    say "gave bubblewrap a profile that lets it make user namespaces: /etc/apparmor.d/bwrap"
    changed=1
  fi
else
  say "nothing to do here"
fi

step "5. The user $RUN_AS"
if id "$RUN_AS" >/dev/null 2>&1; then
  say "already here"
else
  useradd --create-home --shell /bin/sh "$RUN_AS"
  say "made"
  changed=1
fi
home=$(getent passwd "$RUN_AS" | cut -d: -f6)
# as_runner <command>: run it as that user, in its home, with this installer's Node first on the path, and with
# nothing else of the environment this was started in: where the runner keeps its settings must not depend on who
# ran the installer, or how.
as_runner() {
  (cd "$home" && runuser -u "$RUN_AS" -- env -i HOME="$home" USER="$RUN_AS" LOGNAME="$RUN_AS" PATH="$SERVICE_PATH" "$@")
}
# The sandbox lets a harness write its own state only in folders that are there already, and a first npx needs ~/.npm.
as_runner mkdir -p .claude .codex .gemini .config/opencode .local/share/opencode .local/state .cache .npm
as_runner bwrap --ro-bind / / --dev /dev --proc /proc true 2>"$work/bwrap" ||
  die "the sandbox does not work here, so no agent would run: $(cat "$work/bwrap"). This machine must let its users make user namespaces"
say "the sandbox works for it"

step "6. Sign-in"
# Whether the runner is signed in, by what it says of itself. If it cannot say, that is an error, not a no.
signed_in() {
  settings=$(as_runner runner config show) || die "the runner could not read its settings"
  case $settings in
    *'signed in as runner'*) return 0 ;;
    *'not signed in'*) return 1 ;;
    *) die "the runner did not say whether it is signed in: $settings" ;;
  esac
}
if signed_in; then
  as_runner runner config show | sed -n 2p
  # A token handed to a machine that is signed in already would be dropped, and the machine not moved.
  [ "$given" != token-stdin ] || die "this machine is signed in already, so the token was not used. To sign it in anew: runuser -u $RUN_AS -- runner logout, then this again"
  # A code is not an error here: the same line run again, after a run that signed in and then failed, must finish
  # the machine. Signing out for it would lose the machine, as a code that was used adds no other.
  case $given in code*) say "signed in already, so the code was not used. If it is this machine's own, it is spent; if not, withdraw it where it was asked for" ;; esac
  [ -z "$url" ] || [ -n "$given" ] || say "signed in already, so --url was not used. To sign in elsewhere, sign out first: runuser -u $RUN_AS -- runner logout"
elif [ -z "$url" ]; then
  say "not signed in, as no --url was given. To sign in: run this again with --url <switchboard>"
elif [ "$given" = token-stdin ]; then
  as_runner runner login --url "$url" --token-stdin <&3
  changed=1
elif [ "$given" = code-stdin ]; then
  as_runner runner login --url "$url" --code-stdin <&3
  changed=1
elif [ "$given" = code ]; then
  # By standard input, so that the code is on no command line but the one this was started with.
  printf '%s' "$code" | as_runner runner login --url "$url" --code-stdin
  changed=1
else
  [ -t 3 ] || die "signing in shows a code for a person to type into a browser, and this is not a terminal. Run it from one, or give it the code from \"Add a machine\" in the Harbor app: --code"
  if [ -n "$name" ]; then
    as_runner runner login --url "$url" --no-browser --name "$name" <&3
  else
    as_runner runner login --url "$url" --no-browser <&3
  fi
  changed=1
fi
if [ -n "$harness" ]; then
  as_runner runner config set harness "$harness"
  say "harness: $harness"
fi

step "7. The service"
unit="[Unit]
Description=Harbor runner
After=network-online.target
Wants=network-online.target

[Service]
User=$RUN_AS
Environment=PATH=$SERVICE_PATH
# Keys for the models, which each harness needs its provider's of: lines of NAME=value, readable by root alone.
EnvironmentFile=-/etc/harbor/keys.env
ExecStart=$PREFIX/bin/runner run
Restart=always
RestartSec=5
# Without this, one harness out of memory takes the runner and every other agent's turn with it.
OOMPolicy=continue

[Install]
WantedBy=multi-user.target"
if [ ! -d /run/systemd/system ]; then
  say "this machine does not run systemd, so no service was made. Start the runner yourself, as $RUN_AS: runner run"
elif ! signed_in; then
  say "not started: the runner is not signed in yet"
else
  if [ "$(cat "$UNIT" 2>/dev/null)" != "$unit" ]; then
    say "$unit" >"$UNIT"
    systemctl daemon-reload
    changed=1
  fi
  systemctl enable -q harbor-runner
  # Started again only when something of it changed: a start ends the turns that are running.
  if [ "$changed" = 1 ] || ! systemctl is-active -q harbor-runner; then
    systemctl restart harbor-runner
    # A runner that cannot start says so and stops within a second, and is then between two tries, not active.
    sleep 3
    systemctl is-active -q harbor-runner || die "the runner did not stay running. It says why in: journalctl -u harbor-runner"
    say "started"
  else
    say "already running"
  fi
fi

step "Done"
say "runner       $("$PREFIX/bin/runner" --version)"
say "node         $("$PREFIX/node/bin/node" --version)"
say "sandbox      $(bwrap --version)"
[ -z "$command" ] || say "command      $command, as in $command help"
if [ "$changed" = 1 ]; then say "changed      yes"; else say "changed      nothing: the machine was already as this installer leaves it"; fi
