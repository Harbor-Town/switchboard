#!/bin/sh
# Makes your own computer, a Mac or one with Linux, a home for a Harbor agent. Run it as yourself, not as root:
#
#   sh computer.sh
#
# It ends with an agent you can talk to. A second run changes only what is not yet as it should be:
#
#   1. checks the computer. On Linux the agents' sandbox is bubblewrap: where that is missing or not allowed to start,
#      this says so and uses sudo for it. Nothing else here needs an administrator;
#   2. downloads Node, which the harnesses run on, unless you have Node 22 or later;
#   3. downloads the command harbor and the runner. Each file is kept only if it is the one pinned below;
#   4. has your shell find harbor, by a line in its settings if it needs one;
#   5. runs `harbor setup`: you sign in, or sign up, and it finds an agent program here that answers (Claude Code, Codex
#      and others), keeps the runner running from your login on, and makes your agent.
#
# The runner and its agents run as you, in the sandbox, so that an agent can use the Claude or Codex you are signed in to.
# A server, where they are to have a user of their own, is what install.sh is for.
#
# `harbor update` brings it to a later release: it runs that release's own computer.sh, and starts the runner anew.
#
# To take it off: `harbor setup --remove`, `harbor runner logout`, then delete ~/.local/share/harbor and
# ~/.local/bin/harbor.
#
#   --try          only the command harbor, which step 5 then runs as `harbor try`: an agent on a computer of Harbor's.
#                  No Node, no sandbox and no sudo, and nothing is left running here. Run again without it,
#                  this does the rest
#   --no-setup     stop after step 4
#   --no-path      change no settings of your shell
#   --from FOLDER  take Harbor's files from a folder here or an https address, such as a release candidate's. They are
#                  still kept only if they are the files pinned below
#   --dry-run      print the plan and stop
#
# Anything else is for `harbor setup`, which `harbor setup --help` lists: --url for a switchboard of your own, --agent
# for your agent's name.
set -eu
umask 022

# What is installed. Only install/pins.sh changes these lines. The Mac's files come with the Harbor app's release, where
# they are signed, and that has a version of its own.
RUNNER_VERSION=0.4.0
RUNNER_SHA256_x86_64=7d4af1eaee3c88621517625ec01a1c355b0af058ae26720c86daa16c0fd265c6
RUNNER_SHA256_aarch64=9d7fc82a2fa39685bbb0f834545121305534c81ec7e2fba754dd599a7f6122ce
MAC_VERSION=0.4.0
MAC_SHA256_x86_64=
MAC_SHA256_aarch64=
NODE_VERSION=22.12.0
NODE_SHA256_linux_x64=e05a4d65232ae2b27b3d77da2e368522fb46b923335b8e0d5f77624c32484044
NODE_SHA256_linux_arm64=9e7905fdee722f9650a03ae644b51c4c6effd3b98ac93c588700072ab35c9ddb
NODE_SHA256_darwin_x64=52bc25dd026db7247c3c00439afdb83e95087248267f02d6c1a7250d1f896173
NODE_SHA256_darwin_arm64=293dcc6c2408da21562d135b0412525e381bb6fe150d688edb58fe850d0f3e13
RUNNER_FROM=https://dl.harbor.town/harbor
NODE_FROM=https://nodejs.org/dist

say() { printf '%s\n' "$*"; }
step() { printf '\n== %s\n' "$*"; }
die() {
  printf 'harbor: %s\n' "$*" >&2
  exit 1
}

from='' dry_run=0 setup=1 path=1 try=0
# What is for `harbor setup` goes round to the end of the list, in its order.
left=$#
while [ "$left" -gt 0 ]; do
  left=$((left - 1))
  case $1 in
    --dry-run) dry_run=1 ;;
    --no-setup) setup=0 ;;
    --try) try=1 ;;
    --no-path) path=0 ;;
    --from)
      [ "$left" -gt 0 ] || die "--from needs a folder or an address"
      from=${2%/} left=$((left - 1))
      # A folder here, by its whole path: what is not one is an address.
      [ ! -d "$from" ] || from=$(cd "$from" && pwd)
      shift
      ;;
    -h | --help)
      sed -n '2,/^set -eu$/p' "$0" | sed '$d; s/^# \{0,1\}//'
      exit 0
      ;;
    *) set -- "$@" "$1" ;;
  esac
  shift
done

[ "$(id -u)" != 0 ] || die "run this as yourself, not as root: the agents here run as whoever sets them up"
[ -d "${HOME:-/nowhere}" ] || die "there is no home folder to install in"
case $(uname -m) in
  x86_64) arch=x86_64 node_arch=x64 ;;
  aarch64 | arm64) arch=aarch64 node_arch=arm64 ;;
  *) die "there is no runner for a $(uname -m) computer" ;;
esac
os=$(uname -s)
# A shell started under Rosetta says Intel on Apple silicon.
if [ "$os" = Darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then arch=aarch64 node_arch=arm64; fi
case $os-$arch in
  Linux-x86_64) version=$RUNNER_VERSION file=linux sha=$RUNNER_SHA256_x86_64 node_os=linux node_sha=$NODE_SHA256_linux_x64 ;;
  Linux-aarch64) version=$RUNNER_VERSION file=linux sha=$RUNNER_SHA256_aarch64 node_os=linux node_sha=$NODE_SHA256_linux_arm64 ;;
  Darwin-x86_64) version=$MAC_VERSION file=macos sha=$MAC_SHA256_x86_64 node_os=darwin node_sha=$NODE_SHA256_darwin_x64 ;;
  Darwin-aarch64) version=$MAC_VERSION file=macos sha=$MAC_SHA256_aarch64 node_os=darwin node_sha=$NODE_SHA256_darwin_arm64 ;;
  *) die "this is for a Mac or Linux. For Windows: https://harbor.town/docs" ;;
esac
[ -n "$sha" ] || die "this installer names no files for this computer"
# The first with the command harbor are the switchboard's 0.4.2 and the app's 0.4.1.
case $os-$version in
  *-0.[0-3].* | *-0.4.0 | Linux-0.4.1) die "this installer pins $version, which is from before the command harbor. Use a release's own: harbor-install-computer-<version>-$file.sh among its files" ;;
esac
{ [ ! -e /etc/systemd/system/harbor-runner.service ] && [ ! -e /opt/harbor/bin/runner ]; } ||
  die "this machine hosts agents already, as a server: \`harbor runner\` is that one's. The two are not kept side by side"

file=harbor-runner-$version-$file-$arch
url=${from:-$RUNNER_FROM/$version}/$file.tar.gz
node_file=node-v$NODE_VERSION-$node_os-$node_arch
node_url=$NODE_FROM/v$NODE_VERSION/$node_file.tar.gz
place=$HOME/.local/share/harbor
link=$HOME/.local/bin/harbor
# Where harbor is only for trying it, this says so, and a later version put in its place is as little.
only=$place/only-harbor
[ "$try" = 0 ] || [ -e "$only" ] || [ ! -e "$place/bin/runner" ] ||
  die "this computer has Harbor already, so nothing was changed. Run \`harbor update\`, and then \`harbor try\`"
if [ "$try" = 1 ] || { [ "$setup" = 0 ] && [ -e "$only" ]; }; then hosts=0; else hosts=1; fi

# The Node there is does if it is new enough for the harnesses (Claude's asks for 22) and has npx, which starts them.
own_node=$(command -v node 2>/dev/null || :)
major=$(node --version 2>/dev/null | sed -n 's/^v\([0-9]*\)\..*/\1/p' || :)
if [ -n "$own_node" ] && [ "${major:-0}" -ge 22 ] && command -v npx >/dev/null 2>&1; then need_node=0; else need_node=1; fi
sandbox_starts() { [ "$hosts" = 0 ] || [ "$os" = Darwin ] || bwrap --ro-bind / / --dev /dev --proc /proc true 2>/dev/null; }

step "The plan"
say "harbor       $url"
say "  sha256     $sha"
say "  into       $place/bin, with a link to it at $link"
if [ "$hosts" = 0 ]; then
  say "nothing else: no agent runs on this computer"
else
  if [ "$need_node" = 0 ]; then
    say "node         yours: $own_node"
  else
    say "node         $node_url"
    say "  sha256     $node_sha"
    say "  into       $place/node"
  fi
  if sandbox_starts; then
    say "sandbox      ready"
  else
    say "sandbox      bubblewrap, to be set up with sudo"
  fi
fi
say "runs as      you, $(id -un)"
if [ "$dry_run" = 1 ]; then
  say
  say "A dry run: nothing was changed."
  exit 0
fi

step "1. This computer"
for need in curl tar gzip; do command -v "$need" >/dev/null 2>&1 || die "this needs $need: install it and run this again"; done
if command -v sha256sum >/dev/null 2>&1; then
  sha_of() { sha256sum "$1" | cut -d' ' -f1; }
else
  sha_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if ! sandbox_starts; then
  command -v sudo >/dev/null 2>&1 || die "agents run in a sandbox, bubblewrap, which does not start here, and there is no sudo to set it up with. Have an administrator install it, then run this again"
  if ! command -v bwrap >/dev/null 2>&1; then
    say "Agents run in a sandbox, bubblewrap, which is not here. Installing it asks for your password:"
    if command -v apt-get >/dev/null 2>&1; then
      sudo apt-get update -qq && sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq bubblewrap >/dev/null
    elif command -v dnf >/dev/null 2>&1; then
      sudo dnf install -y -q bubblewrap >/dev/null
    elif command -v pacman >/dev/null 2>&1; then
      sudo pacman -S --noconfirm --needed bubblewrap >/dev/null
    elif command -v zypper >/dev/null 2>&1; then
      sudo zypper --non-interactive --quiet install bubblewrap >/dev/null
    else
      die "install bubblewrap with this system's own tools, and run this again"
    fi || die "bubblewrap could not be installed"
  fi
  # Ubuntu 24.04 and later refuse user namespaces to a program without an AppArmor profile, and bubblewrap has none.
  # The profile is the one install.sh gives it.
  if ! sandbox_starts && [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null)" = 1 ] && [ ! -e /etc/apparmor.d/bwrap ]; then
    say "This system keeps the sandbox from starting until it has an AppArmor profile. Giving it one asks for your password:"
    say 'abi <abi/4.0>,
include <tunables/global>
profile bwrap /usr/bin/bwrap flags=(unconfined) {
  userns,
}' >"$work/bwrap.profile"
    sudo apparmor_parser -r "$work/bwrap.profile" || die "AppArmor did not take the profile for bubblewrap"
    sudo install -m 644 "$work/bwrap.profile" /etc/apparmor.d/bwrap
  fi
  sandbox_starts || die "the sandbox does not start here: $(bwrap --ro-bind / / --dev /dev --proc /proc true 2>&1 | head -n 1)"
fi
say "ready"

# fetch <url or file> <sha256> <file>: get a file, and keep it only if it is the one pinned.
fetch() {
  case $1 in
    /*) cp "$1" "$3" || die "there is no $1" ;;
    *) curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$3" "$1" || die "could not download $1" ;;
  esac
  got=$(sha_of "$3")
  [ "$got" = "$2" ] || die "$1 is not the file this installer pins: its SHA-256 is $got, not $2. Nothing of it was installed"
}
# What is installed is remembered by its SHA-256, so a second run downloads nothing.
installed() { [ "$(cat "$1" 2>/dev/null)" = "$2" ]; }
mkdir -p "$place"
[ "$try" = 0 ] || : >"$only"

step "2. Node"
if [ "$hosts" = 0 ]; then
  say "not needed"
elif [ "$need_node" = 0 ]; then
  say "yours does: $(node --version)"
  # One put here when there was none would go on being used, and never be updated.
  if [ -e "$place/node" ]; then
    : >"$place/restart"
    rm -rf "$place/node" "$place/node.sha256"
  fi
elif installed "$place/node.sha256" "$node_sha" && "$place/node/bin/node" --version >/dev/null 2>&1; then
  say "already installed"
else
  fetch "$node_url" "$node_sha" "$work/node.tar.gz"
  mkdir "$work/node"
  tar -xzf "$work/node.tar.gz" -C "$work/node" --strip-components 1
  if "$work/node/bin/node" --version >/dev/null 2>&1; then
    rm -rf "$place/node" "$place/node.sha256"
    mv "$work/node" "$place/node"
    say "$node_sha" >"$place/node.sha256"
    say "installed in $place/node"
    # A runner that goes on was started with another Node, or one from before.
    [ ! -e "$place/bin/runner" ] || [ -e "$only" ] || : >"$place/restart"
  elif [ -n "$own_node" ] && command -v npx >/dev/null 2>&1; then
    # nodejs.org's is not for every Linux (an old glibc). What ran here until now goes on, and is updated all the same.
    say "nodejs.org's does not start on this computer, so yours is used: $(node --version). Claude's program needs 22 or"
    say "later: install one with this computer's own tools"
    # The installer of 0.4.2 left nodejs.org's here all the same, and it would be looked for first.
    "$place/node/bin/node" --version >/dev/null 2>&1 || rm -rf "$place/node" "$place/node.sha256"
  else
    die "nodejs.org's Node does not start on this computer. Install Node 22 or later with its own tools, and run this again"
  fi
fi

step "3. harbor $version"
if installed "$place/harbor.sha256" "$sha" && "$place/bin/harbor" --version >/dev/null 2>&1 && "$place/bin/runner" --version >/dev/null 2>&1; then
  say "already installed"
else
  fetch "$url" "$sha" "$work/harbor.tar.gz"
  tar -xzf "$work/harbor.tar.gz" -C "$work"
  [ -f "$work/$file/harbor" ] || die "the release $version is from before the command harbor, which this needs"
  for program in runner harbor; do
    "$work/$file/$program" --version >/dev/null || die "$program does not start on this computer"
  done
  # Kept until setup has started the new one, however often this has to be run for that.
  [ ! -e "$place/bin/runner" ] || [ -e "$only" ] || : >"$place/restart"
  mkdir -p "$place/bin"
  rm -f "$place/harbor.sha256" "$place/version"
  for program in runner harbor; do
    # Put beside the old one and renamed over it, so one that is running keeps the file it started from.
    cp "$work/$file/$program" "$place/bin/$program.new"
    chmod 755 "$place/bin/$program.new"
    mv -f "$place/bin/$program.new" "$place/bin/$program"
  done
  # What `harbor update` goes by.
  say "$version" >"$place/version"
  say "$sha" >"$place/harbor.sha256"
  say "installed in $place/bin"
fi

step "4. Your shell"
# $use is what to type for harbor, and $new whether a new terminal finds it by its name.
harbor=$place/bin/harbor use=$place/bin/harbor new=0
mkdir -p "${link%/*}"
if { [ -e "$link" ] || [ -L "$link" ]; } && [ "$(readlink "$link" 2>/dev/null)" != "$harbor" ]; then
  say "$link is another program, and is left alone: Harbor's is $harbor"
else
  ln -sf "$harbor" "$link"
  use=$link
  before=$(command -v harbor 2>/dev/null || :)
  case ":$PATH:" in
    *":${link%/*}:"*)
      if [ "$before" = "$link" ] || [ -z "$before" ]; then
        say "it finds harbor" && use=harbor
      else
        say "$before comes before Harbor's in your shell: use $link"
      fi
      ;;
    *)
      line="export PATH=\"\$HOME/.local/bin:\$PATH\""
      case ${SHELL##*/} in
        zsh) settings=${ZDOTDIR:-$HOME}/.zshrc ;;
        # A Mac's terminal starts bash as a login shell, which reads the first of these that is there and no other.
        bash)
          settings=$HOME/.bashrc
          if [ "$os" = Darwin ]; then
            settings=$HOME/.bash_profile
            for theirs in .profile .bash_login .bash_profile; do [ ! -e "$HOME/$theirs" ] || settings=$HOME/$theirs; done
          fi
          ;;
        *) settings='' ;;
      esac
      if [ "$path" = 0 ] || [ -z "$settings" ]; then
        say "to use harbor by its name, put ${link%/*} on your PATH"
      elif grep -qF "$line" "$settings" 2>/dev/null; then
        say "a new terminal finds harbor: $settings has the line for it" && new=1
      elif { printf '\n# Added by Harbor, so that the command harbor is found.\n%s\n' "$line" >>"$settings"; } 2>/dev/null; then
        say "a new terminal finds harbor, by a line added to $settings" && new=1
      else
        say "$settings cannot be written: to use harbor by its name, put ${link%/*} on your PATH"
      fi
      ;;
  esac
fi

if [ "$setup" = 0 ]; then
  say
  say "Installed. To go on: $harbor setup"
  exit 0
fi

if [ "$try" = 1 ]; then
  step "5. harbor try"
  # Said first, as it can end with an error that says to run it again.
  [ "$use" = harbor ] || say "To go on later in this terminal, type: $use try"
  "$harbor" try "$@"
else
  step "5. harbor setup"
  [ ! -e "$place/restart" ] || set -- --restart "$@"
  "$harbor" setup "$@"
  rm -f "$place/restart"
fi
if [ "$new" = 1 ]; then
  say
  say "In this terminal harbor is not found by its name yet. Open a new one, or type $use for it"
elif [ "$use" != harbor ]; then
  say
  say "For harbor, type $use"
fi
