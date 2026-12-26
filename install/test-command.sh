#!/bin/sh
# Tests that the two installers share the command harbor and never take it from each other, nor from anyone else:
#
#   sh install/test-command.sh
#
# Run it as root on a machine made for the test. It runs the lines both installers have for the command, with
# programs that only say their version in the place of the real one, so it needs no Docker and downloads nothing. The
# whole installers, beside each other and with the real program, are test-both.sh's.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
link=/usr/local/bin/harbor kept=/opt/harbor-command/harbor
fail() {
  printf 'FAILED  %s\n' "$1" >&2
  [ -z "${2:-}" ] || cat "$2" >&2
  exit 1
}
passed=0
ok() {
  passed=$((passed + 1))
  printf 'ok %s  %s\n' "$passed" "$1"
}
{ [ ! -e $link ] && [ ! -e ${kept%/*} ]; } || fail "this machine has a harbor already: the test is for a fresh machine"

lines() { sed -n '/^# == The command harbor\./,/^# == The end of the lines that are the same\.$/p' "$here/$1"; }
lines install.sh >"$out/runner"
lines switchboard.sh >"$out/switchboard"
[ "$(wc -l <"$out/runner")" -gt 40 ] || fail "install.sh has not the lines for the command"
[ "$(cat "$out/runner")" = "$(cat "$out/switchboard")" ] || fail "the lines for the command are not the same in the two installers"
ok "both installers have the same lines for the command"

# program <version> [<build>]: a harbor of that version.
program() {
  printf '#!/bin/sh\n# build %s\necho "harbor %s (protocol 1)"\n' "${2:-1}" "$1" >"$out/harbor-$1"
  printf '%s' "$out/harbor-$1"
}
# install <runner|switchboard> <version> [<build>]: what that installer does about the command. Ends by saying what to type.
install() {
  # shellcheck disable=SC2016 # The variables are the lines' own.
  sh -euc 'say() { printf "%s\n" "$*"; }; . "$1"; put_harbor "$2" || say refused; link_harbor; say "type $command"' _ \
    "$out/$1" "$(program "$2" "${3:-1}")" >"$out/said" 2>&1 || fail "the $1's lines stopped" "$out/said"
}
is() { [ "$($link)" = "harbor $1 (protocol 1)" ] || fail "harbor is $($link), not $1" "$out/said"; }
gone() { rm -rf $link ${kept%/*}; }

for order in 'runner switchboard' 'switchboard runner'; do
  first=${order% *} second=${order#* }
  install "$first" 0.5.0
  is 0.5.0
  grep -qx 'type harbor' "$out/said" || fail "it does not say to type harbor" "$out/said"
  install "$second" 0.5.0
  is 0.5.0
  install "$second" 0.10.0
  is 0.10.0
  install "$first" 0.9.0
  is 0.10.0
  grep -q '^command      harbor 0.10.0 is here already and newer than 0.9.0' "$out/said" || fail "it does not say it kept the newer one" "$out/said"
  install "$first" 0.10.0 2
  grep -q 'build 2' $kept || fail "another build of the same version, as a candidate's is, was not taken"
  gone
done
ok "in either order there is one harbor, the newest of the two, and an older installer does not put it back"

# What 0.4.1 left on a switchboard's machine.
printf "#!/bin/sh\n# Written by Harbor's installer (switchboard.sh), which writes it anew each run.\n" >$link
install runner 0.5.0
is 0.5.0
gone
ok "the short script of 0.4.1 is replaced"

printf '#!/bin/sh\necho theirs\n' >$link
chmod 755 $link
for which in runner switchboard; do
  install $which 0.5.0
  [ "$($link)" = theirs ] || fail "the $which's installer wrote over another program" "$out/said"
  grep -qx "type $kept" "$out/said" || fail "it does not say where Harbor's is" "$out/said"
  [ "$($kept)" = 'harbor 0.5.0 (protocol 1)' ] || fail "Harbor's own is not where it says"
done
mv $link /usr/bin/harbor
install runner 0.5.0
{ [ ! -e $link ] && [ ! -L $link ]; } || fail "it put its command before another of that name elsewhere"
rm /usr/bin/harbor
# A link of the machine's own to Harbor's is Harbor's.
ln -s $link /usr/bin/harbor
install runner 0.5.0
is 0.5.0
if grep -q 'left alone' "$out/said"; then fail "it took Harbor's own command for another program" "$out/said"; fi
gone
rm /usr/bin/harbor
# One of theirs that is a link to nothing now is still theirs.
ln -s /opt/theirs/harbor $link
install runner 0.5.0
[ "$(readlink $link)" = /opt/theirs/harbor ] || fail "it wrote over another program's link"
gone
ok "another program called harbor is never written over, nor put behind Harbor's"

install switchboard 0.5.0
printf 'not a program\n' >"$out/harbor-broken"
sh -euc 'say() { :; }; . "$1"; if put_harbor "$2"; then exit 1; fi' _ "$out/runner" "$out/harbor-broken" || fail "a harbor that does not start was taken"
is 0.5.0
gone
ok "one that does not start is not taken, and what was there stays"

# Taking either product off the machine, as the guides say to: neither's folder is the command's.
install runner 0.5.0
install switchboard 0.5.0
rm -rf /opt/harbor /opt/harbor-switchboard
is 0.5.0
gone
ok "with one of the two taken off the machine the command is still there"

printf '%s checks of the command passed\n' "$passed"
