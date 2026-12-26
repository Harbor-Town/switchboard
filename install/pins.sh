#!/bin/sh
# The installers name every file they download with its SHA-256. This keeps those lines true.
#
# switchboard.sh, which runs the server, names the same release's image, by its version alone.
#
#   sh install/pins.sh --check                      compare them with the lists the publishers serve; changes nothing
#   sh install/pins.sh <runner version> [<node version>]   pin another release, in install.sh and install.ps1 alike
#   sh install/pins.sh --mac <SHA256SUMS> <app version>   pin the Mac's files, in computer.sh: the Harbor app's release
#                                                         does it for its own, from its own list
#   sh install/pins.sh --from <SHA256SUMS> <runner version>   the same, with the runner's list read from a file: a
#                                                             release pins its own installers before it is published
#
# The lists are the release's own SHA256SUMS on dl.harbor.town and Node's SHASUMS256.txt on nodejs.org. Read the
# diff this makes before committing it: it is the whole of what a new installer would put on a machine.
set -eu
start=$(pwd)
cd "$(dirname "$0")"
die() {
  printf 'pins.sh: %s\n' "$*" >&2
  exit 1
}
# now <name> [<file>]: a pin as a shell script has it now.
now() { sed -n "s/^$1=//p" "${2:-install.sh}"; }
now_ps1() { sed -n "s/^\\\$$1 = '\\(.*\\)'\$/\\1/p" install.ps1; }

# pin <file> <name> <value>: write one pin of a shell script.
pin() {
  [ -n "$(sed -n "/^$2=/p" "$1")" ] || die "$1 has no pin called $2"
  sed "s|^$2=.*|$2=$3|" "$1" >"$1.new" && cat "$1.new" >"$1" && rm "$1.new"
  printf '%s: %s=%s\n' "$1" "$2" "$3"
}

from=''
case ${1:-} in
  --check) runner=$(now RUNNER_VERSION) node=$(now NODE_VERSION) check=1 ;;
  --from)
    [ $# = 3 ] || die "--from needs the file and the runner's version"
    # The file is named from where this was started, not from this folder.
    case $2 in /*) from=$2 ;; *) from=$start/$2 ;; esac
    runner=$3 node=$(now NODE_VERSION) check=0
    ;;
  --mac)
    [ $# = 3 ] || die "--mac needs the file and the app's version"
    case $2 in /*) from=$2 ;; *) from=$start/$2 ;; esac
    ;;
  '' | -*) die "say --check, or the runner's version to pin" ;;
  *) runner=$1 node=${2:-$(now NODE_VERSION)} check=0 ;;
esac
if [ -n "$from" ]; then
  runners=$(cat "$from") || die "there is no list of checksums in $from"
else
  runners=$(curl -fsSL "$(now RUNNER_FROM)/$runner/SHA256SUMS") || die "there is no list of checksums for the runner $runner"
fi
# A release that pins itself leaves Node as it is, and so needs nothing of nodejs.org.
nodes=''
[ -n "$from" ] || nodes=$(curl -fsSL "$(now NODE_FROM)/v$node/SHASUMS256.txt") || die "there is no list of checksums for Node $node"
# sum <list> <file>: the SHA-256 the list gives for the file.
sum() {
  found=$(printf '%s\n' "$1" | awk -v f="$2" '$2 == f { print $1 }')
  [ ${#found} = 64 ] || die "the publisher's list has no SHA-256 for $2"
  printf '%s' "$found"
}

if [ "$1" = --mac ]; then
  m_x86=$(sum "$runners" "harbor-runner-$3-macos-x86_64.tar.gz") || exit 1
  m_arm=$(sum "$runners" "harbor-runner-$3-macos-aarch64.tar.gz") || exit 1
  pin computer.sh MAC_VERSION "$3"
  pin computer.sh MAC_SHA256_x86_64 "$m_x86"
  pin computer.sh MAC_SHA256_aarch64 "$m_arm"
  exit 0
fi

# Each pin: the file it is in, its name there, and what it should be. A sum is looked up on a line of its own: a
# failure inside a longer assignment would be lost.
r_x86=$(sum "$runners" "harbor-runner-$runner-linux-x86_64.tar.gz") || exit 1
r_arm=$(sum "$runners" "harbor-runner-$runner-linux-aarch64.tar.gz") || exit 1
r_win=$(sum "$runners" "harbor-runner-$runner-windows-x86_64.zip") || exit 1
if [ -n "$from" ]; then
  n_x64=$(now NODE_SHA256_x64) n_arm=$(now NODE_SHA256_arm64) n_win=$(now_ps1 NodeSha256)
else
  n_x64=$(sum "$nodes" "node-v$node-linux-x64.tar.xz") || exit 1
  n_arm=$(sum "$nodes" "node-v$node-linux-arm64.tar.xz") || exit 1
  n_win=$(sum "$nodes" "node-v$node-win-x64.zip") || exit 1
fi
# computer.sh takes Node as .tar.gz, since a Mac or a person's Linux may be without xz.
computers=''
for kind in linux_x64 linux_arm64 darwin_x64 darwin_arm64; do
  if [ -n "$from" ]; then
    n=$(now "NODE_SHA256_$kind" computer.sh)
  else
    n=$(sum "$nodes" "node-v$node-$(printf %s "$kind" | tr _ -).tar.gz") || exit 1
  fi
  computers="$computers
computer.sh NODE_SHA256_$kind $n"
done
pins="install.sh RUNNER_VERSION $runner
install.sh RUNNER_SHA256_x86_64 $r_x86
install.sh RUNNER_SHA256_aarch64 $r_arm
install.sh NODE_VERSION $node
install.sh NODE_SHA256_x64 $n_x64
install.sh NODE_SHA256_arm64 $n_arm
install.ps1 RunnerVersion $runner
install.ps1 RunnerSha256 $r_win
install.ps1 NodeVersion $node
install.ps1 NodeSha256 $n_win
switchboard.sh SWITCHBOARD_VERSION $runner
computer.sh RUNNER_VERSION $runner
computer.sh RUNNER_SHA256_x86_64 $r_x86
computer.sh RUNNER_SHA256_aarch64 $r_arm
computer.sh NODE_VERSION $node$computers"

wrong=0
while read -r file name want; do
  case $file in *.sh) has=$(now "$name" "$file") ;; *) has=$(now_ps1 "$name") ;; esac
  [ -n "$has" ] || die "$file has no pin called $name"
  [ -n "$want" ] || die "there is nothing to pin $name of $file to"
  [ "$has" = "$want" ] && continue
  if [ "$check" = 1 ]; then
    printf '%s: %s is %s, and its publisher says %s\n' "$file" "$name" "$has" "$want" >&2
    wrong=1
  elif [ "$file" != install.ps1 ]; then
    pin "$file" "$name" "$want"
  else
    sed "s|^\\\$$name = .*|\$$name = '$want'|" "$file" >"$file.new" && cat "$file.new" >"$file" && rm "$file.new"
    printf '%s: %s=%s\n' "$file" "$name" "$want"
  fi
done <<PINS
$pins
PINS
[ "$wrong" = 0 ] || exit 1
[ "$check" = 0 ] || printf 'the pins are what their publishers serve: the runner %s, Node %s\n' "$runner" "$node"
