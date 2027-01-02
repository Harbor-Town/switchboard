#!/bin/sh
# Runs a Harbor switchboard on this Linux machine: the server a company's people, runners and agents all talk to.
# Run it as root, on a machine that has Docker with its compose plugin:
#
#   sh switchboard.sh --database-url-file /root/database-url --domain switchboard.example.com \
#     --org acme --admin ann@example.com
#
# With no options, at a terminal, on a machine with no switchboard yet, it asks for what it needs one question at a
# time, shows the plan, and changes nothing until you say yes. It then prints the options that say the same.
#
# It does the same things in the same order every time, and a second run changes only what is not yet as it should be:
#
#   1. checks the machine: Linux, Docker, `docker compose`, curl;
#   2. makes /opt/harbor-switchboard, which only root can read, and in it the secrets a switchboard needs: its admin
#      token, made here from the machine's own randomness, and your database's address. Neither is ever printed;
#   3. writes compose.yaml there: the switchboard, pinned below to one version, and Caddy in front, when you give a
#      --domain;
#   4. starts them, to start again with the machine, and waits until the switchboard answers;
#   5. puts the command harbor in /usr/local/bin, which hands the switchboard's own commands to its
#      container, as in `harbor admin add ann@example.com --org acme`;
#   6. with --org, makes your organization, and with --admin lets its first admin in by email.
#
# The switchboard keeps everything in Postgres (18 or newer), and the database is yours: one your company runs and
# backs up, such as Amazon RDS, reached over TLS. Make it first and say where it is with --database-url-file. Only
# to try a switchboard out, --database-here runs a Postgres on this machine instead, which nothing backs up.
#
# The switchboard listens on this machine alone (127.0.0.1:4600) until you say otherwise: with --domain Caddy serves
# it over HTTPS, and without one you put your own proxy in front. `--dry-run` prints the plan and changes nothing.
# What was said on an earlier run is kept: a second run needs only what is to change. To take one back, give it as
# none: --domain none (and with it the certificate and --bind), --cert none, --bind none, --url none, --ca-bundle none.
#
#   --domain NAME    serve it as https://NAME with Caddy, on ports 443 and 80. With no --cert, Caddy gets the
#                    certificate from Let's Encrypt, so NAME must point here and both ports be open to the internet
#   --cert FILE      with --domain: your own certificate for NAME, as PEM with its chain, and
#   --key FILE       its private key. For a name only your network knows, where Let's Encrypt cannot look
#   --bind ADDRESS   with --domain: the one address of this machine Caddy listens on, such as its address on your
#                    VPN, so that nothing else can reach it (default: every address)
#   --listen ADDRESS:PORT   where the switchboard itself listens, in plain HTTP (default 127.0.0.1:4600). Change it
#                    only to put your own proxy or load balancer in front, and never to face the internet
#   --metrics ADDRESS:PORT   serve what the switchboard counts, for your monitoring to read, as
#                    http://ADDRESS:PORT/metrics in the text Prometheus reads: requests, streams, the database.
#                    It needs no token and names no person or message. Give it an address only your monitoring
#                    reaches, such as 127.0.0.1:4601, and never one open to the internet (--metrics none: not served)
#   --log json       the switchboard logs one JSON object a line, for a log collector such as Datadog's or Fluent
#                    Bit to read from Docker (docker logs). Each has timestamp, level and message, and what a request
#                    caused has its request_id (--log text: lines for a person to read, which is the default)
#   --telemetry on   once a day the switchboard sends its makers a usage report: its version, its system and a
#                    few rough counts (6-20 people), under a random id. Never a name, an email, a message or an
#                    address. `harbor telemetry show` prints it
#                    (--telemetry off: nothing is sent, which is the default)
#   --audit-stdout on   every entry of the audit log (who was let in, invited, removed, given a role) is also
#                    printed, one JSON object a line with "target":"audit", for a log collector that reads the
#                    switchboard's output from Docker (--audit-stdout off: not printed, which is the default).
#                    Printed and posted to the same place, every entry is there twice: choose one way
#   --audit-webhook URL   every entry of the audit log is posted to URL, as a JSON array, in order and until it is
#                    taken: for your SIEM or log service, such as Datadog's or Splunk's intake. Put no key in
#                    URL, which is kept with the settings (--audit-webhook none: posted nowhere). The header
#                    kept for one URL is let go when another is given
#   --audit-webhook-header-file FILE   the header URL asks for, such as its key: FILE holds it on one line, as
#                    DD-API-KEY: abc123 or Authorization: Bearer abc123. It is read once and kept with the
#                    secrets, so delete FILE after
#   --audit-keep 400d   audit entries older than this many days are deleted, once everywhere above has them
#                    (--audit-keep forever: none is deleted, which is the default)
#   --connection-origins ORIGINS   the web addresses your organization's admins may connect extensions and modules at,
#                    as https://tools.example.com, separated by commas. The switchboard calls no other
#                    (--connection-origins none: it calls nowhere, which is the default)
#   --url URL        with a proxy of your own in front: the https:// address people and runners reach it at, for the
#                    links and the lines this prints (default: https://NAME of --domain)
#   --issuer URL     the OpenID Connect issuer your people sign in at, as its tokens name it, and
#   --audience ID    the client id that issuer gave the Harbor apps. Both or neither: with neither, people join by
#                    an invite link (--issuer none goes back to that)
#   --amr NAME       a way of signing in the issuer's token must name, such as otp or mfa (--amr none: any)
#   --email-verified assumed
#                    take an email as verified when the issuer's token does not say. For a directory of your own
#                    that leaves it out, as Okta does (--email-verified none: the token must say so)
#   --join SLUG      let everyone the issuer signs in join this organization, as a member and with no invite, so that
#                    who may is chosen at the issuer alone. Only for an issuer of your own: at one where anyone can
#                    have an account, anyone could join. Made if it is not there (--join none: by invite again)
#   --ca-bundle FILE the certificate authorities the switchboard trusts when it reads the issuer's keys, in place of
#                    the public ones. For an issuer whose certificate is from your own CA: once this machine trusts
#                    that CA, its bundle is /etc/ssl/certs/ca-certificates.crt (Debian, Ubuntu) or
#                    /etc/pki/tls/certs/ca-bundle.crt (Fedora, Amazon Linux)
#   --database-url-file FILE   where your Postgres is: FILE holds its address on one line, as
#                    postgres://user:password@host:5432/database. It is read once and kept with the secrets, so
#                    delete FILE after. It is reached over TLS, with its certificate checked, unless the address
#                    itself says otherwise (?sslmode=disable)
#   --database-ca FILE   the certificate authority that signed your Postgres's certificate, as PEM, when it is not
#                    a public one. For Amazon RDS it is not needed: Amazon's own is downloaded and used
#                    (--database-ca none: the public ones only)
#   --database-here  to try it out: run Postgres on this machine, in a container beside the switchboard, kept in a
#                    Docker volume. Nothing backs it up, and it is lost with the machine
#   --org SLUG       make an organization: lower-case letters, digits and hyphens, as in acme. It needs no admin yet
#   --admin EMAIL    with --org: an admin of it, now or on a later run. --org can be left out once this machine has
#                    made one organization and no other. With an issuer they sign in with that email,
#                    and are made an admin if they are in it already; without one this prints an invite link once,
#                    which lets in whoever opens it first, so send it to them alone. The link needs the address
#                    of --domain or --url; with --database-here and neither, it is for this machine alone
#   --image NAME     another image of the switchboard, such as a candidate's or a copy in your own registry. It is
#                    not kept: each run starts the version its installer pins unless it is told otherwise, which
#                    is how a newer installer upgrades a switchboard
#   --guide          ask the questions, on a machine with no switchboard yet: beside it only --dry-run and --image go
#   --dry-run        print the plan and stop
set -eu

# What is run. Only install/pins.sh changes the first line: a release's own installer names that release. The second
# is filled in as a release is built: the candidate it was, whose image is the release's own under another tag, and
# is what there is to run until the release is out.
SWITCHBOARD_VERSION=0.4.0
SWITCHBOARD_CANDIDATE=
SWITCHBOARD_IMAGE=ghcr.io/harbor-town/switchboard
# For --database-here. Not the newest: what is tried out here is moved to a database of the company's own by a
# backup read into it, which Postgres promises only into the same version or a newer one, and RDS's newest is 18.
POSTGRES_IMAGE=postgres:18
CADDY_IMAGE=caddy:2

# Where it goes.
DIR=/opt/harbor-switchboard
PROJECT=harbor-switchboard

say() { printf '%s\n' "$*"; }
step() { printf '\n== %s\n' "$*"; }
die() {
  printf 'switchboard.sh: %s\n' "$*" >&2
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

# What this needs of the machine, asked before anything is changed.
ready() {
  [ "$(id -u)" = 0 ] || die "run this as root: it keeps secrets only root can read, and starts containers"
  command -v docker >/dev/null 2>&1 || die "this needs Docker. Install it first (https://docs.docker.com/engine/install/), then run this again"
  docker compose version >/dev/null 2>&1 || die "this needs Docker's compose plugin (\`docker compose\`). Docker's own packages have it; on Debian and Ubuntu's, install docker-compose-v2"
  docker info >/dev/null 2>&1 || die "Docker is installed but not running: start it (systemctl start docker), then run this again"
  command -v curl >/dev/null 2>&1 || die "this needs curl"
}

# The questions. They are asked at the terminal itself, since standard input may be the script (curl … | sh).
guided_file='' guided=0 unfinished=0 same=''
# What must not outlive this: files that hold a secret, and a terminal that shows nothing typed.
clean() {
  [ -z "$guided_file" ] || rm -f "$guided_file"
  [ "$guided" = 0 ] || stty echo </dev/tty 2>/dev/null || :
  # The answers are not kept as they were given, so a guided run that stopped part way says how to go on with them.
  if [ "$guided" = 1 ] && [ "$unfinished" = 1 ]; then
    grep -q '^DATABASE_URL=' "$DIR/secrets.env" 2>/dev/null && same=$(printf '%s' "$same" | sed 's| --database-url-file /root/database-url||')
    say ""
    say "It did not finish. Once what stopped it is put right, run it again with your answers as options:"
    say "  sh switchboard.sh$same"
  fi
  [ ! -d "$DIR" ] || rm -f "$DIR/admin.header" "$DIR/setup.header" "$DIR/answer" 2>/dev/null || :
}
trap clean EXIT
trap 'exit 130' INT TERM HUP
tell() { printf '%s\n' "$*" >/dev/tty; }
answer=''
question() { # question <words> [<what Enter means>]: the answer goes to $answer
  printf '%s%s ' "$1" "${2:+ [$2]}" >/dev/tty
  IFS= read -r answer </dev/tty || die "the terminal closed: nothing was changed"
  answer=${answer:-${2:-}}
}
yes_no() { # yes_no <words> <y or n, which Enter means>
  while :; do
    question "$1 (y/n)" "$2"
    case $answer in [Yy] | [Yy][Ee][Ss]) return 0 ;; [Nn] | [Nn][Oo]) return 1 ;; *) tell "  y or n, please." ;; esac
  done
}
pick() { # pick <how many> : one of the choices just listed, 1 when Enter is pressed
  while :; do
    question "Which one?" 1
    case $answer in [1-9]) [ "$answer" -gt "$1" ] || return 0 ;; esac
    tell "  A number from 1 to $1, please."
  done
}
ask_for() { # ask_for <what> <words>: asked again until it is one
  while :; do
    question "$2"
    case $1 in
      name) case $answer in *[!a-z0-9.-]* | .* | -* | *. | *..*) ;; ?*.?*) return 0 ;; esac && tell "  A whole name in lower case, such as switchboard.example.com." ;;
      slug) case $answer in *[!a-z0-9-]* | -* | *- | '' | ?) ;; *) [ ${#answer} -gt 40 ] || return 0 ;; esac && tell "  2 to 40 lower-case letters, digits and hyphens, such as acme." ;;
      email) case $answer in *[!A-Za-z0-9._%+@-]* | *@*@*) ;; ?*@?*.?*) return 0 ;; esac && tell "  An email address, such as ann@example.com." ;;
      issuer) case $answer in *[!A-Za-z0-9._~:/-]*) ;; https://?*) return 0 ;; esac && tell "  Its https:// address, as it names itself in its tokens." ;;
      client) case $answer in *[!A-Za-z0-9._~@:/-]* | '') ;; *) return 0 ;; esac && tell "  The client id it gave the Harbor apps." ;;
      file) case $answer in *[!A-Za-z0-9._/-]*) ;; /*) [ ! -f "$answer" ] || return 0 ;; esac && tell "  The whole path, from /, of a file that is on this machine." ;;
    esac
  done
}

guide=0
if [ $# = 0 ] && [ ! -e "$DIR/settings.env" ] && [ -t 1 ]; then guide=1; fi
case " $* " in *" --guide "*)
  guide=1 plan_only='' given_image='' was=''
  for word in "$@"; do
    if [ "$was" = --image ]; then given_image=$word was='' && continue; fi
    case $word in
      --guide) ;;
      --dry-run) plan_only=1 ;;
      --image) was=$word ;;
      *) die "--guide asks for everything else: beside it only --dry-run and --image go, not $word" ;;
    esac
  done
  [ ! -e "$DIR/settings.env" ] || die "there is a switchboard here already, and --guide is for a first install: give what is to change as options (--help lists them)"
  set -- ${plan_only:+--dry-run} ${given_image:+--image "$given_image"}
  ;;
esac
if [ "$guide" = 1 ] && [ "$(uname -s)" = Linux ]; then
  (: </dev/tty) 2>/dev/null || die "the questions need a terminal. Without one, give the options: --help lists them"
  guided=1
  tell ""
  tell "This sets up a Harbor switchboard: the server your people and agents talk through."
  tell "Nothing is changed until you have seen the plan. Enter takes the answer in [brackets]; Ctrl-C stops."
  tell ""
  tell "Where will it run?"
  tell "  1  this machine"
  tell "  2  AWS, and this is not the machine yet"
  pick 2
  if [ "$answer" = 2 ]; then
    tell ""
    tell "This does not make anything in AWS for you yet. Make these there, then run this again on the machine:"
    tell "  - an EC2 instance with Ubuntu 24.04 (t4g.small is enough to start) and Docker with its compose plugin"
    tell "  - an RDS for PostgreSQL 18 database that the instance can reach on port 5432"
    tell "  - ports 443 and 80 open to the instance, and a name in your DNS that points at it"
    tell "The guide: https://harbor.town/docs/switchboard"
    exit 0
  fi
  # Found out now, not after ten questions.
  case " $* " in *" --dry-run "*) ;; *) ready ;; esac

  tell ""
  tell "What is it for?"
  tell "  1  to try it: on this machine alone, with a database here that nothing backs up"
  tell "  2  for a team: at an address of its own, over HTTPS"
  pick 2
  if [ "$answer" = 1 ]; then
    set -- "$@" --database-here
  else
    tell ""
    ask_for name "The name people will reach it at, such as switchboard.example.com:"
    set -- "$@" --domain "$answer"
    if ! yes_no "Can the internet reach this machine at $answer, on ports 80 and 443?" y; then
      tell "Then Let's Encrypt cannot give it a certificate, and it needs yours for that name."
      ask_for file "The certificate, as PEM with its chain (its whole path):"
      set -- "$@" --cert "$answer"
      ask_for file "Its private key (its whole path):"
      set -- "$@" --key "$answer"
    fi
    tell ""
    tell "Where is the database? It holds everything, so for a team it should be one that is backed up."
    tell "  1  a Postgres of ours, 18 or newer, such as Amazon RDS"
    tell "  2  on this machine, which nothing backs up"
    pick 2
    if [ "$answer" = 2 ]; then
      set -- "$@" --database-here
    else
      guided_file=$(umask 077 && mktemp)
      # Not shown as it is typed, nor between one try and the next: there is a password in it.
      stty -echo </dev/tty
      while :; do
        question "Its address, postgres://user:password@host:5432/database (not shown):"
        tell ""
        case $answer in *"'"* | *' '*) tell "  It has a quote or a space in it. Write those as %27 and %20." ;; postgres://?*@?*/?* | postgresql://?*@?*/?*) break ;; *) tell "  An address that starts with postgres:// and ends with the database's name." ;; esac
      done
      stty echo </dev/tty
      printf '%s\n' "$answer" >"$guided_file"
      answer=''
      set -- "$@" --database-url-file "$guided_file"
    fi
    tell ""
    tell "How do people sign in?"
    tell "  1  by invite links"
    tell "  2  with our own sign-in: Okta, Entra, Keycloak or another OpenID Connect issuer"
    pick 2
    if [ "$answer" = 2 ]; then
      ask_for issuer "The issuer's address:"
      set -- "$@" --issuer "$answer"
      ask_for client "The client id it gave the Harbor apps:"
      set -- "$@" --audience "$answer"
    fi
  fi

  tell ""
  if yes_no "Create your organization now?" y; then
    ask_for slug "A short name for it, such as acme:"
    set -- "$@" --org "$answer"
    ask_for email "The email of its first admin:"
    set -- "$@" --admin "$answer"
  fi
  tell ""
  if yes_no "Send Harbor's makers a usage report a day? Version, system and rough counts; never names or messages." n; then
    set -- "$@" --telemetry on
  fi
  # The options that say the same, for the plan. The database's address was typed, so its file is one to make.
  was=''
  for word in "$@"; do
    [ "$word" != --dry-run ] || continue
    [ "$was" != --database-url-file ] || [ -z "$guided_file" ] || word=/root/database-url
    same="$same $word" was=$word
  done
fi

# Each setting, as given now. One that is not given keeps what an earlier run saved.
domain='' cert='' key='' bind='' listen='' metrics='' log='' audit_stdout='' audit_webhook='' audit_header_file='' audit_keep='' connection_origins='' telemetry='' url='' issuer='' audience='' amr='' email_verified='' join='' ca='' image=''
database_file='' database_ca='' database_here=0 org='' admin='' dry_run=0
while [ $# -gt 0 ]; do
  case $1 in
    --domain | --cert | --key | --bind | --listen | --metrics | --log | --audit-stdout | --audit-webhook | --audit-webhook-header-file | --audit-keep | --connection-origins | --telemetry | --url | --issuer | --audience | --amr | --email-verified | --join | --ca-bundle | --database-url-file | --database-ca | --org | --admin | --image)
      { [ $# -ge 2 ] && [ -n "$2" ]; } || die "$1 needs a value"
      case $1 in
        --domain) domain=$2 ;; --cert) cert=$2 ;; --key) key=$2 ;; --bind) bind=$2 ;; --listen) listen=$2 ;; --metrics) metrics=$2 ;; --log) log=$2 ;; --url) url=$2 ;;
        --audit-stdout) audit_stdout=$2 ;; --audit-webhook) audit_webhook=$2 ;; --audit-webhook-header-file) audit_header_file=$2 ;; --audit-keep) audit_keep=$2 ;; --connection-origins) connection_origins=$2 ;; --telemetry) telemetry=$2 ;;
        --issuer) issuer=$2 ;; --audience) audience=$2 ;; --amr) amr=$2 ;; --email-verified) email_verified=$2 ;; --join) join=$2 ;; --ca-bundle) ca=$2 ;;
        --database-url-file) database_file=$2 ;; --database-ca) database_ca=$2 ;; --org) org=$2 ;; --admin) admin=$2 ;; --image) image=$2 ;;
      esac
      shift 2
      ;;
    --database-here) database_here=1 && shift ;;
    --dry-run) dry_run=1 && shift ;;
    -h | --help)
      # The options are this file's first lines. Piped into a shell there is no file to read them from.
      grep -q '^set -eu$' "$0" 2>/dev/null || die "the options are at the top of this file: download it and read it, or run it as a file with --help"
      sed -n '2,/^set -eu$/p' "$0" | sed '$d; s/^# \{0,1\}//'
      exit 0
      ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
done

[ "$(uname -s)" = Linux ] || die "this runs a switchboard on Linux. On a Mac or Windows, run it on a Linux server, or build it from the source"

# saved <NAME>: what an earlier run kept for a setting, or nothing.
saved() { sed -n "s/^$1=//p" "$DIR/settings.env" 2>/dev/null || :; }
# Reading what was saved needs root, as the folder is root's alone. A dry run by anyone else plans a first run.
domain=${domain:-$(saved DOMAIN)} cert=${cert:-$(saved CERT)} key=${key:-$(saved KEY)} bind=${bind:-$(saved BIND)}
# Emails were taken as verified, and everyone let in, on the word of one issuer: that does not pass to another one.
if [ -n "$issuer" ] && [ "$issuer" != "$(saved ISSUER)" ]; then
  email_verified=${email_verified:-none} join=${join:-none}
fi
# The organization everyone joins is made by the run that names it.
join_given=''
if [ -n "$join" ] && [ "$join" != none ]; then
  [ -z "$org" ] || [ "$org" = "$join" ] || die "--join $join and --org $org: name one organization at a time, in two runs"
  org=$join join_given=1
fi
join=${join:-$(saved JOIN)}
listen=${listen:-$(saved LISTEN)} metrics=${metrics:-$(saved METRICS)} issuer=${issuer:-$(saved ISSUER)} audience=${audience:-$(saved AUDIENCE)}
amr=${amr:-$(saved AMR)} ca=${ca:-$(saved CA)} url=${url:-$(saved URL)}
email_verified=${email_verified:-$(saved EMAIL_VERIFIED)}
log=${log:-$(saved LOG)}
audit_stdout=${audit_stdout:-$(saved AUDIT_STDOUT)} audit_keep=${audit_keep:-$(saved AUDIT_KEEP)}
telemetry=${telemetry:-$(saved TELEMETRY)} connection_origins=${connection_origins:-$(saved CONNECTION_ORIGINS)}
# A header is the key one address asked for: it does not pass to another.
audit_webhook_was=$(saved AUDIT_WEBHOOK)
audit_webhook=${audit_webhook:-$audit_webhook_was}
[ -z "$database_ca" ] || [ "$database_here" = 0 ] || die "--database-ca is for a database of your own, not for --database-here"
# What this run was given is told from what an earlier one kept: a new address at RDS takes Amazon's unless this
# run names another.
database_ca_given=$database_ca
database_ca=${database_ca:-$(saved DATABASE_CA)}
listen=${listen:-127.0.0.1:4600}
image_given=$image
image=${image:-$SWITCHBOARD_IMAGE:$SWITCHBOARD_VERSION}
[ "$issuer" != none ] || issuer='' audience='' amr='' email_verified='' join=''
[ "$join" != none ] || join=''
[ "$amr" != none ] || amr=''
[ "$email_verified" != none ] || email_verified=''
[ "$domain" != none ] || domain='' cert='' key='' bind=''
if [ "$cert" = none ] || [ "$key" = none ]; then cert='' key=''; fi
[ "$bind" != none ] || bind=''
[ "$url" != none ] || url=''
[ "$metrics" != none ] || metrics=''
[ "$log" != text ] || log=''
case $log in '' | json) ;; *) die "--log takes json, or text" ;; esac
[ "$audit_stdout" != off ] || audit_stdout=''
case $audit_stdout in '' | on) ;; *) die "--audit-stdout takes on, or off" ;; esac
[ "$audit_webhook" != none ] || audit_webhook=''
[ "$telemetry" != off ] || telemetry=''
case $telemetry in '' | on) ;; *) die "--telemetry takes on, or off" ;; esac
[ "$audit_keep" != forever ] || audit_keep=''
[ "$connection_origins" != none ] || connection_origins=''
[ "$ca" != none ] || ca=''
# Told none, Amazon's is not fetched either.
database_ca_refused=0
[ "$database_ca" != none ] || database_ca='' database_ca_refused=1

# Everything given is written into a file that Docker or Caddy reads, so each is refused unless it is plainly what
# it should be and nothing in it could be read as anything else.
plain() { # plain <what> <value> <characters allowed, as a bracket expression's inside>
  # shellcheck disable=SC2254  # the pattern is the point
  case $2 in *[!$3]*) die "$1 cannot be $2" ;; esac
}
file() { # file <option> <path>: a file that is there, named from the root
  case $2 in /*) ;; *) die "$1 needs the file's whole path, from /: $2" ;; esac
  plain "$1" "$2" 'A-Za-z0-9._/-'
  [ "$dry_run" = 1 ] || [ -f "$2" ] || die "$1: there is no file $2"
}
[ -z "$domain" ] || {
  plain --domain "$domain" 'a-z0-9.-'
  case $domain in *.*) ;; *) die "--domain needs a whole name, such as switchboard.example.com" ;; esac
}
[ -z "$bind" ] || plain --bind "$bind" '0-9a-fA-F.:'
# The bracket comes first in the set, where a pattern reads it as itself.
plain --listen "$listen" '][0-9a-fA-F.:'
port=${listen##*:}
case $listen in ?*:"$port") ;; *) port='' ;; esac
case $port in '' | *[!0-9]*) die "--listen is an address and a port, such as 127.0.0.1:4600" ;; esac
[ -z "$metrics" ] || {
  plain --metrics "$metrics" '][0-9a-fA-F.:'
  metrics_port=${metrics##*:}
  case $metrics in ?*:"$metrics_port") ;; *) metrics_port='' ;; esac
  case $metrics_port in '' | *[!0-9]*) die "--metrics is an address and a port, such as 127.0.0.1:4601" ;; esac
  # The same port on another address is refused too: one of the two may be every address, which holds the other's.
  [ "$metrics_port" != "$port" ] || die "--metrics needs a port of its own, not the switchboard's ($port)"
}
plain --image "$image" 'A-Za-z0-9._/:@-'
[ -z "$url" ] || {
  case $url in https://?*) ;; *) die "--url is the https:// address people reach the switchboard at" ;; esac
  plain --url "$url" 'A-Za-z0-9.:/-'
  url=${url%/}
}
[ -z "$audit_webhook" ] || {
  case $audit_webhook in https://?* | http://?*) ;; *) die "--audit-webhook is the http:// or https:// address the audit log is posted to" ;; esac
  # What follows a ? is kept too, as Datadog's ?ddsource=switchboard: a key belongs in the header, not here.
  plain --audit-webhook "$audit_webhook" 'A-Za-z0-9._~:/=?&%-'
}
[ -z "$audit_header_file" ] || {
  [ -n "$audit_webhook" ] || die "--audit-webhook-header-file is the header for --audit-webhook: give that too"
  file --audit-webhook-header-file "$audit_header_file"
}
[ -z "$audit_keep" ] || {
  days=${audit_keep%d}
  case $audit_keep in *d) ;; *) days='' ;; esac
  case $days in '' | *[!0-9]* | 0* | ??????*) die "--audit-keep is a number of days, written like 400d, or forever" ;; esac
  [ "$days" -le 36500 ] || die "--audit-keep is at most 36500d: forever keeps them all"
}
case $connection_origins in
*[!A-Za-z0-9:/.,_-]*) die "--connection-origins takes web addresses separated by commas, as https://tools.example.com" ;;
esac
for origin in $(printf %s "$connection_origins" | tr , ' '); do
  rest=${origin#https://}
  case $rest in "$origin" | '' | */*) die "--connection-origins: $origin is not an address like https://tools.example.com, with no path" ;; esac
done
[ -z "$cert" ] || file --cert "$cert"
[ -z "$key" ] || file --key "$key"
# The switchboard in its container is not root: what it is to read must be readable by anyone, as certificates are.
readable() { # readable <option> <path>
  [ "$dry_run" = 1 ] || [ -n "$(find "$2" -perm -004 2>/dev/null)" ] || die "$1: the switchboard cannot read $2, which only its owner can. Certificates are no secret: chmod 644 $2"
}
[ -z "$ca" ] || { file --ca-bundle "$ca" && readable --ca-bundle "$ca"; }
[ -z "$database_file" ] || file --database-url-file "$database_file"
[ -z "$database_ca" ] || { file --database-ca "$database_ca" && readable --database-ca "$database_ca"; }
if [ -n "$issuer" ]; then
  case $issuer in https://?*) ;; *) die "--issuer is an https:// address, as the issuer's tokens name it" ;; esac
  plain --issuer "$issuer" 'A-Za-z0-9._~:/-'
  [ -n "$audience" ] || die "--issuer needs --audience: the client id the issuer gave the Harbor apps"
  plain --audience "$audience" 'A-Za-z0-9._~@:/-'
  [ -z "$amr" ] || plain --amr "$amr" 'A-Za-z0-9._:-'
  case $email_verified in '' | assumed) ;; *) die "--email-verified takes assumed, or none" ;; esac
else
  [ -z "$audience" ] || die "--audience needs --issuer: both, or neither"
  [ -z "$amr" ] || die "--amr needs --issuer"
  [ -z "$email_verified" ] || die "--email-verified needs --issuer"
  [ -z "$join" ] || die "--join needs --issuer: it is who that signs in that joins"
fi
if [ -n "$cert$key" ]; then
  { [ -n "$cert" ] && [ -n "$key" ]; } || die "--cert and --key go together"
  [ -n "$domain" ] || die "--cert is for the name --domain gives"
fi
[ -z "$bind" ] || [ -n "$domain" ] || die "--bind is where Caddy listens, so it needs --domain. Without one, --listen says where the switchboard is"
slug() { # slug <option> <value>
  plain "$1" "$2" 'a-z0-9-'
  { [ ${#2} -ge 2 ] && [ ${#2} -le 40 ]; } || die "$1 is 2 to 40 characters"
}
# An admin with no organization named is one of the organization made here before, when there is only one.
org_guessed=''
if [ -n "$admin" ] && [ -z "$org" ]; then
  [ ! -d "$DIR" ] || [ -r "$DIR" ] ||
    die "--admin with no --org is an admin of the organization made here, and what was made is in $DIR, which only root can read: run this as root, or give --org"
  made='' count=0
  for f in "$DIR"/org.*.id; do
    [ -e "$f" ] || continue
    name=${f##*/org.} count=$((count + 1))
    made="$made${made:+, }${name%.id}"
  done
  case $count in
    0) die "--admin needs --org: the organization they are an admin of" ;;
    1) org=$made org_guessed=1 ;;
    *) die "--admin needs --org: this machine has made $made, so say which they are an admin of" ;;
  esac
fi
[ -z "$org" ] || slug --org "$org"
[ -z "$join" ] || slug --join "$join"
if [ -n "$admin" ]; then
  plain --admin "$admin" 'A-Za-z0-9._%+@-'
  case $admin in ?*@?*.?*) ;; *) die "--admin is an email address" ;; esac
  case $admin in *@*@*) die "--admin is one email address" ;; esac
fi

# Where the database is: yours, named in a file now or on an earlier run, or one run here because that was asked
# for, now or before. Nothing is assumed: a switchboard's database holds everything it knows.
[ -z "$database_file" ] || [ "$database_here" = 0 ] || die "--database-url-file and --database-here: one or the other"
if [ -n "$database_file" ]; then
  own_database=1
elif [ "$database_here" = 1 ]; then
  own_database=0
elif grep -q '^DATABASE_URL=' "$DIR/secrets.env" 2>/dev/null; then
  own_database=1
elif [ "$(saved DATABASE_HERE)" = 1 ] || grep -q '^  db:$' "$DIR/compose.yaml" 2>/dev/null; then
  own_database=0
elif [ "$dry_run" = 1 ] && [ -d "$DIR" ] && [ ! -r "$DIR" ]; then
  die "there is a switchboard here already, and what it was given is in $DIR, which only root can read: run the dry run as root"
else
  die "say where the database is: --database-url-file FILE, for the Postgres your company runs (FILE holds postgres://user:password@host:5432/database), or --database-here to try it out with one on this machine that nothing backs up"
fi
[ "$own_database" = 1 ] || database_ca=''

# Where people and runners reach it. With neither a name nor an address given, this script does not know.
if [ -n "$url" ]; then address=$url; elif [ -n "$domain" ]; then address=https://$domain; else address=''; fi
# Where Caddy, and this script, reach the switchboard on this machine.
case $listen in 0.0.0.0:* | '[::]':*) local_address=127.0.0.1:$port ;; *) local_address=$listen ;; esac

# What an invite's link opens. One that is being tried out may have no address yet: its link is then for the Harbor
# app on this machine, or one that reaches it through a tunnel. The app takes plain HTTP from the loopback alone.
invite_address=$address invite_here=0
if [ -z "$address" ] && [ "$own_database" = 0 ]; then
  case $local_address in 127.*) invite_address=http://$local_address invite_here=1 ;; esac
fi
[ -z "$admin" ] || [ -n "$issuer" ] || [ -n "$invite_address" ] ||
  die "--admin is invited by a link, which needs the address they will reach the switchboard at: give --domain, or --url with a proxy of your own"

theirs=$(another_harbor)
planned=${theirs:+"$HARBOR, as $theirs is another program,"}
planned=${planned:-$COMMAND,}

step "The plan"
say "machine      $(uname -m), $(sed -n 's/^PRETTY_NAME="\{0,1\}\([^"]*\)"\{0,1\}$/\1/p' /etc/os-release 2>/dev/null)"
say "switchboard  $image"
[ -n "$image_given" ] || [ -z "$SWITCHBOARD_CANDIDATE" ] ||
  say "             or its candidate $SWITCHBOARD_CANDIDATE, the same image, while $SWITCHBOARD_VERSION is not released"
say "  listens    $listen, in plain HTTP"
[ -z "$metrics" ] || say "  metrics    http://$metrics/metrics, with no token: for your monitoring alone"
[ -z "$log" ] || say "  logs       one JSON object a line, for a log collector"
[ -z "$audit_stdout" ] || say "  audit log  printed too, one JSON object a line, for a log collector"
[ -z "$audit_webhook" ] || say "  audit log  posted to $audit_webhook${audit_header_file:+, with the header in $audit_header_file}"
[ -z "$audit_stdout" ] || [ -z "$audit_webhook" ] ||
  say "             both ways: where a collector sends the printed entries to the place they are posted to, that
             place has each twice. One way to one place is enough"
audit_sent=$audit_stdout$audit_webhook
[ -z "$audit_keep" ] || say "  audit log  entries older than $audit_keep are deleted${audit_sent:+, once sent}"
[ -z "$connection_origins" ] || say "  outside    extensions and modules may be connected at $connection_origins"
[ -z "$telemetry" ] || say "  usage      a report a day to its makers: version, system and rough counts, under a random id; no names"
if [ "$own_database" = 1 ]; then
  from="named in ${database_file:-$DIR/secrets.env}"
  [ -z "$guided_file" ] || from="at the address you typed"
  say "database     yours, $from, over TLS unless its address says otherwise"
  [ -z "$database_ca" ] || say "  trusting   the certificate authority in $database_ca"
else
  say "database     $POSTGRES_IMAGE on this machine, to try it out: kept in the Docker volume ${PROJECT}_db, which"
  say "             nothing backs up. --database-url-file moves to a Postgres of your own, which starts empty"
fi
if [ -n "$domain" ]; then
  say "proxy        $CADDY_IMAGE, as https://$domain on ${bind:-every address}, ports 443 and 80"
  lets_encrypt="from Let's Encrypt, which must reach this machine at $domain"
  say "  certificate  ${cert:-$lets_encrypt}"
else
  say "proxy        none: put your own in front of $listen${url:+, as $url}"
fi
if [ -n "$issuer" ]; then
  say "sign-in      at $issuer, as the client $audience${amr:+, by $amr}"
  [ -z "$email_verified" ] || say "  emails     taken as verified when the issuer's token does not say"
  [ -z "$join" ] || say "  joining    everyone it signs in may join $join, as a member"
  [ -z "$ca" ] || say "  trusting   the certificate authorities in $ca"
else
  say "sign-in      by invite link: no issuer"
fi
if [ -n "$org" ]; then say "organization $org, with ${admin:-no admin yet}${admin:+ as an admin}"; else say "organization none made: --org makes one"; fi
say "kept in      $DIR, which only root can read"
say "command      $planned to add admins and more from this machine"
if [ "$guided" = 1 ]; then
  say ""
  say "The same without the questions, for a script or another machine:"
  say "  sh switchboard.sh$same"
fi
if [ "$dry_run" = 1 ]; then
  say ""
  say "A dry run: nothing was changed."
  exit 0
fi

ready
if [ "$guided" = 1 ]; then
  tell ""
  yes_no "Install this?" y || { say "Nothing was changed." && exit 0; }
fi
# A candidate's installer is the release's, from before there is one. Only when the registry itself says that there is
# no such image: one that cannot be reached or is busy says nothing of whether the version is out.
missing() {
  ! docker image inspect "$1" >/dev/null 2>&1 || return 1
  if asked=$(docker manifest inspect "$1" 2>&1 >/dev/null); then return 1; fi
  case $asked in *"no such manifest"* | *"manifest unknown"* | *"not found"*) ;; *) return 1 ;; esac
}
if [ -z "$image_given" ] && [ -n "$SWITCHBOARD_CANDIDATE" ] && missing "$image"; then
  image=$SWITCHBOARD_IMAGE:$SWITCHBOARD_CANDIDATE
  say "not out yet  $SWITCHBOARD_VERSION is not released: this runs its candidate, $image"
fi
# Asked before anything is written: a port something else holds would stop the switchboard that is running now, as
# Docker makes its container again to add the port and cannot start it. Curl ends with 7 when nothing listens.
if [ -n "$metrics" ] && [ "$metrics" != "$(saved METRICS)" ]; then
  case $metrics in 0.0.0.0:* | '[::]':*) asked=127.0.0.1:$metrics_port ;; *) asked=$metrics ;; esac
  taken=0
  curl -s -m 3 -o /dev/null "http://$asked/" 2>/dev/null || taken=$?
  case $taken in
    7) ;;
    28) die "--metrics: nothing answers at $metrics, and nothing refuses either. Is it an address of this machine?" ;;
    *) die "--metrics: something is listening on $metrics already. Give a port nothing else has; nothing was changed" ;;
  esac
fi

step "Secrets and settings"
# Said outright as well as by the umask: a folder above may hand down other rights (a default ACL, say).
umask 077
unfinished=1
mkdir -p "$DIR"
chmod 700 "$DIR"
cd "$DIR"
random() { head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'; }
if [ ! -s secrets.env ]; then
  {
    printf 'SB_ADMIN_TOKEN=%s\n' "$(random 32)"
  } >secrets.env.new
  chmod 600 secrets.env.new
  mv secrets.env.new secrets.env
  say "made         the admin token, in $DIR/secrets.env"
else
  say "kept         the secrets made before, in $DIR/secrets.env"
fi
if [ -n "$database_file" ]; then
  database_url=$(sed -n '1p' "$database_file" | tr -d '\r')
  case $database_url in postgres://?* | postgresql://?*) ;; *) die "--database-url-file: the first line of $database_file is not a postgres:// address" ;; esac
  # It is kept between single quotes, where Docker reads every character as itself.
  case $database_url in *"'"* | *' '*) die "--database-url-file: the address has a quote or a space in it. Write those as %27 and %20" ;; esac
  # Over TLS, with the certificate checked, unless the address says how itself.
  case $database_url in
    *[?\&]sslmode=*) ;;
    *\?*) database_url="$database_url&sslmode=require" ;;
    *) database_url="$database_url?sslmode=require" ;;
  esac
  { grep -v '^DATABASE_URL=' secrets.env || :; printf "DATABASE_URL='%s'\n" "$database_url"; } >secrets.env.new
  chmod 600 secrets.env.new
  mv secrets.env.new secrets.env
  if [ -n "$guided_file" ]; then
    rm -f "$guided_file" && guided_file=''
    say "kept         your database's address, in $DIR/secrets.env"
  else
    say "kept         your database's address, in $DIR/secrets.env: delete $database_file now"
  fi
  database_url=''
fi
# The header the audit log's address asks for is a key, so it is kept here. One for another address is let go.
if [ -n "$audit_header_file" ]; then
  audit_header=$(sed -n '1p' "$audit_header_file" | tr -d '\r')
  case $audit_header in ?*:*) ;; *) die "--audit-webhook-header-file: the first line of $audit_header_file is not a header, as in DD-API-KEY: abc123" ;; esac
  # It is kept between single quotes, where Docker reads every character as itself.
  case $audit_header in *"'"*) die "--audit-webhook-header-file: the header has a quote in it, which cannot be kept" ;; esac
  { grep -v '^SB_AUDIT_WEBHOOK_HEADERS=' secrets.env || :; printf "SB_AUDIT_WEBHOOK_HEADERS='%s'\n" "$audit_header"; } >secrets.env.new
  chmod 600 secrets.env.new
  mv secrets.env.new secrets.env
  say "kept         the header for the audit log's address, in $DIR/secrets.env: delete $audit_header_file now"
  audit_header=''
# Only when an address was kept and is no longer the one: with none kept, the header is from a run that stopped
# before it kept the address, and whoever gave it was told to delete its file.
elif [ -n "$audit_webhook_was" ] && [ "$audit_webhook" != "$audit_webhook_was" ] && grep -q '^SB_AUDIT_WEBHOOK_HEADERS=' secrets.env; then
  grep -v '^SB_AUDIT_WEBHOOK_HEADERS=' secrets.env >secrets.env.new || :
  chmod 600 secrets.env.new
  mv secrets.env.new secrets.env
  say "let go       the header kept for the audit log's last address"
fi
if [ "$own_database" = 1 ]; then
  # Amazon signs RDS's certificates with an authority of its own, which no machine trusts until it is told to.
  # Asked of the address that is kept, on every run: one that stopped after keeping it goes on from here, with the
  # file it was given already deleted.
  host=$(sed -n "s/^DATABASE_URL='[a-z]*:\/\/\([^/?]*\).*$/\1/p" secrets.env) && host=${host##*@} && host=${host%%:*}
  case $host in
    *.rds.amazonaws.com | *.rds.amazonaws.com.cn)
      if [ "$database_ca_refused" = 0 ] && { [ -z "$database_ca" ] || { [ -n "$database_file" ] && [ -z "$database_ca_given" ]; }; }; then
        curl -fsS -m 60 -o rds-ca.pem.new https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem ||
          die "could not download Amazon's certificate authorities for RDS. Download global-bundle.pem from https://truststore.pki.rds.amazonaws.com/global/ yourself and give it as --database-ca"
        grep -q 'BEGIN CERTIFICATE' rds-ca.pem.new || die "what Amazon's address for RDS's certificate authorities sent is not a certificate"
        # Certificates are no secret, and the switchboard in its container is not root.
        chmod 644 rds-ca.pem.new
        mv rds-ca.pem.new rds-ca.pem
        database_ca=$DIR/rds-ca.pem
        say "downloaded   Amazon's certificate authorities for RDS, to $database_ca"
      fi
      ;;
  esac
  host=''
else
  # The one here has a password of its own, and an address of yours from before is let go.
  {
    grep -v '^DATABASE_URL=' secrets.env || :
    grep -q '^POSTGRES_PASSWORD=' secrets.env || printf 'POSTGRES_PASSWORD=%s\n' "$(random 24)"
  } >secrets.env.new
  chmod 600 secrets.env.new
  mv secrets.env.new secrets.env
fi

# The network the containers share. The switchboard trusts what a proxy on it says of who is calling
# (SB_TRUSTED_PROXIES), which is Caddy and, through the port it publishes on this machine, whatever runs here.
docker network inspect "$PROJECT" >/dev/null 2>&1 || docker network create "$PROJECT" >/dev/null
subnet=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' "$PROJECT" | tr -s ' ' ',' | sed 's/,$//')
plain "the Docker network's block" "$subnet" '0-9a-fA-F.:/,'

cat >settings.env.new <<SETTINGS
DOMAIN=$domain
CERT=$cert
KEY=$key
BIND=$bind
LISTEN=$listen
METRICS=$metrics
LOG=$log
AUDIT_STDOUT=$audit_stdout
AUDIT_WEBHOOK=$audit_webhook
AUDIT_KEEP=$audit_keep
CONNECTION_ORIGINS=$connection_origins
TELEMETRY=$telemetry
URL=$url
ISSUER=$issuer
AUDIENCE=$audience
AMR=$amr
EMAIL_VERIFIED=$email_verified
JOIN=$join
CA=$ca
DATABASE_CA=$database_ca
DATABASE_HERE=$((1 - own_database))
SETTINGS

# compose.yaml is written whole each time, from the settings alone: no secret is in it. Docker reads the secrets
# from .env beside it.
{
  cat <<COMPOSE
# A Harbor switchboard, written by Harbor's installer (switchboard.sh): run that again to change it, as it writes
# this file anew. The secrets are in .env beside it.
name: $PROJECT
services:
  switchboard:
    image: $image
    restart: unless-stopped
    environment:
      DATABASE_URL: \${DATABASE_URL:?}
      SB_ADMIN_TOKEN: \${SB_ADMIN_TOKEN:?}
      SB_TRUSTED_PROXIES: "$subnet"
COMPOSE
  if [ -n "$issuer" ]; then
    say "      SB_OIDC_ISSUER: \"$issuer\""
    say "      SB_OIDC_AUDIENCE: \"$audience\""
    [ -z "$amr" ] || say "      SB_OIDC_AMR: \"$amr\""
    [ -z "$email_verified" ] || say "      SB_OIDC_EMAIL_VERIFIED: \"$email_verified\""
    [ -z "$join" ] || say "      SB_OIDC_JOIN: \"$join\""
  fi
  [ -z "$metrics" ] || say "      SB_METRICS: \"0.0.0.0:4601\""
  [ -z "$log" ] || say "      SB_LOG: \"$log\""
  [ -z "$audit_stdout" ] || say "      SB_AUDIT_STDOUT: \"on\""
  [ -z "$audit_webhook" ] || say "      SB_AUDIT_WEBHOOK: \"$audit_webhook\""
  [ -z "$audit_webhook" ] || ! grep -q '^SB_AUDIT_WEBHOOK_HEADERS=' secrets.env || say "      SB_AUDIT_WEBHOOK_HEADERS: \${SB_AUDIT_WEBHOOK_HEADERS:?}"
  [ -z "$audit_keep" ] || say "      SB_AUDIT_KEEP: \"$audit_keep\""
  [ -z "$connection_origins" ] || say "      SB_CONNECTION_ORIGINS: \"$connection_origins\""
  [ -z "$telemetry" ] || say "      SB_TELEMETRY: \"on\""
  [ -z "$ca" ] || say "      SSL_CERT_FILE: /etc/ssl/certs/ca-certificates.crt"
  [ -z "$database_ca" ] || say "      SB_DATABASE_CA: /etc/harbor/database-ca.pem"
  [ -z "$ca$database_ca" ] || say "    volumes:"
  [ -z "$ca" ] || say "      - $ca:/etc/ssl/certs/ca-certificates.crt:ro"
  [ -z "$database_ca" ] || say "      - $database_ca:/etc/harbor/database-ca.pem:ro"
  if [ -n "$metrics" ]; then
    say "    ports: [\"$listen:4600\", \"$metrics:4601\"]"
  else
    say "    ports: [\"$listen:4600\"]"
  fi
  if [ "$own_database" = 0 ]; then
    cat <<COMPOSE
    depends_on: { db: { condition: service_healthy } }
  db:
    image: $POSTGRES_IMAGE
    restart: unless-stopped
    environment:
      POSTGRES_PASSWORD: \${POSTGRES_PASSWORD:?}
      POSTGRES_DB: switchboard
    volumes: ["db:/var/lib/postgresql"]
    healthcheck: { test: ["CMD", "pg_isready", "-U", "postgres"], interval: 5s, retries: 30 }
COMPOSE
  fi
  if [ -n "$domain" ]; then
    # On the machine's own network, so that it can listen on one address of the machine alone (--bind), and starts
    # again by itself if that address was not there yet.
    cat <<COMPOSE
  caddy:
    image: $CADDY_IMAGE
    restart: unless-stopped
    network_mode: host
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - caddy:/data
COMPOSE
    if [ -n "$cert" ]; then
      say "      - $cert:/tls/cert.pem:ro"
      say "      - $key:/tls/key.pem:ro"
    fi
  fi
  say "networks: { default: { name: $PROJECT, external: true } }"
  volumes=''
  [ "$own_database" = 1 ] || volumes='db: {}'
  [ -z "$domain" ] || volumes="${volumes:+$volumes, }caddy: {}"
  [ -z "$volumes" ] || say "volumes: { $volumes }"
} >compose.yaml.new

if [ -n "$domain" ]; then
  {
    say "# Written by Harbor's installer (switchboard.sh), which writes it anew each run."
    # Caddy shares the machine's network, where its admin port would let anyone on the machine give it a new file.
    say "{"
    say "	admin off"
    say "}"
    say "$domain {"
    [ -z "$bind" ] || say "	bind $bind"
    [ -z "$cert" ] || say "	tls /tls/cert.pem /tls/key.pem"
    say "	encode zstd gzip"
    say "	reverse_proxy $local_address"
    say "}"
  } >Caddyfile.new
fi

# .env is what Docker reads: the secrets, and the database's address when Postgres is the one run here.
{
  cat secrets.env
  [ "$own_database" = 1 ] || sed -n 's|^POSTGRES_PASSWORD=\(.*\)$|DATABASE_URL=postgres://postgres:\1@db:5432/switchboard|p' secrets.env
} >.env.new

changed=''
for f in settings.env compose.yaml Caddyfile .env; do
  [ -e "$f.new" ] || continue
  if cmp -s "$f.new" "$f" 2>/dev/null; then rm "$f.new"; else
    chmod 600 "$f.new"
    mv "$f.new" "$f"
    changed="$changed $f"
  fi
done
[ -n "$domain" ] || [ ! -e Caddyfile ] || { rm Caddyfile && changed="$changed Caddyfile(removed)"; }
say "changed     ${changed:- nothing}"

step "Starting"
# Docker's own account of each image's layers is noise here; what it started or left alone is not.
docker compose up -d --quiet-pull --remove-orphans
# Caddy reads its file only when it starts, and a certificate of your own likewise: one renewed in place is read by
# running this again.
if [ -n "$domain" ]; then
  case $changed in
    *Caddyfile*) docker compose restart caddy >/dev/null ;;
    *) [ -z "$cert" ] || docker compose restart caddy >/dev/null ;;
  esac
fi
tries=0
until curl -fsS -m 5 "http://$local_address/healthz" >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 60 ]; then
    docker compose logs --tail 30 switchboard >&2 || :
    die "the switchboard did not answer on $local_address within two minutes: its last lines are above"
  fi
  sleep 2
done
say "answering    http://$local_address/healthz"
# The command harbor is in the switchboard's image from 0.4.2 on. Where there is none that starts on this machine (an
# older image, or a C library older than it needs), a short script by that name does for the switchboard's own.
if docker cp "$PROJECT-switchboard-1:/usr/local/bin/harbor" harbor.new >/dev/null 2>&1 && put_harbor harbor.new; then
  link_harbor
elif [ -n "$(version_of "$HARBOR")" ]; then
  link_harbor
else
  command="docker exec $PROJECT-switchboard-1 switchboard"
  # With no words of its own the program is the server, and one runs in there already.
  cat >harbor.new <<SHORT
#!/bin/sh
# Written by Harbor's installer (switchboard.sh), which writes it anew each run. It runs one of the switchboard's
# own commands in its container: harbor --help lists them.
[ \$# -gt 0 ] || set -- --help
exec docker exec $PROJECT-switchboard-1 switchboard "\$@"
SHORT
  chmod 755 harbor.new
  if [ -n "$theirs" ]; then
    say "left alone   $theirs, which is another program: use $command"
  elif cmp -s harbor.new "$COMMAND" ||
    { { [ -d "${COMMAND%/*}" ] || (umask 022 && mkdir -p "${COMMAND%/*}"); } && mv -f harbor.new "$COMMAND"; } 2>/dev/null; then
    case ":$PATH:" in *":${COMMAND%/*}:"*) command=harbor ;; *) command=$COMMAND ;; esac
  else
    say "went without $COMMAND, which cannot be written here: use $command"
  fi
fi
rm -f harbor.new
if [ -n "$metrics" ]; then
  case $metrics in 0.0.0.0:* | '[::]':*) metrics_address=127.0.0.1:$metrics_port ;; *) metrics_address=$metrics ;; esac
  curl -fsS -m 5 "http://$metrics_address/metrics" 2>/dev/null | grep -q '^sb_build_info' ||
    die "this switchboard ($image) does not serve metrics on $metrics: it is from before them. Use a newer installer, or give --metrics none"
  say "metrics      http://$metrics/metrics"
fi
# An older switchboard reads none of the audit settings and says nothing of it: it is asked for what only one that
# knows them can do.
if [ -n "$audit_stdout$audit_webhook$audit_keep" ]; then
  docker compose exec -T switchboard switchboard audit export --day 1970-01-01 >/dev/null 2>&1 ||
    die "this switchboard ($image) does not send its audit log anywhere: it is from before that. Use a newer installer, or give --audit-stdout off --audit-webhook none --audit-keep forever"
  [ -z "$audit_stdout" ] || say "audit log    printed with the logs, as lines whose target is audit"
  [ -z "$audit_webhook" ] || say "audit log    posted to $audit_webhook"
fi
# The same of usage reports: only a switchboard that sends them says so when asked.
if [ -n "$telemetry" ]; then
  curl -fsS -m 5 "http://$local_address/v1/version" 2>/dev/null | grep -q '"telemetry":true' ||
    die "this switchboard ($image) sends no usage reports: it is from before them. Use a newer installer, or give --telemetry off"
  say "usage        a report a day; read it with: $command telemetry show"
fi
say "sign-in      $(curl -fsS -m 5 "http://$local_address/v1/sign-in")"

# The organization and its admin. The switchboard is asked what it has before anything is made, so a run that
# stopped part way goes on from there. Nothing here puts a token on a command line: curl reads each from a file.
api=http://$local_address
field() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$2" | head -1; }
call() { # call <header file> <path> <body>: the answer goes to ./answer; a refusal is shown and stops this
  status=$(curl -sS -m 20 -o answer -w '%{http_code}' -X POST "$api$2" -H @"$1" -H 'content-type: application/json' -d "$3") || die "could not reach the switchboard at $api"
  case $status in
    2??) ;;
    409) die "the switchboard has that already ($2): $(head -c 300 answer). This switchboard is older than this installer and cannot say which it has: use another --org, or make the invite with the admin token" ;;
    *) die "the switchboard refused $2 ($status): $(head -c 300 answer)" ;;
  esac
}
ask() { # ask <path>: the admin's question; the answer goes to ./answer, and how it went to $status
  status=$(curl -sS -m 20 -o answer -w '%{http_code}' "$api$1" -H @admin.header) || die "could not reach the switchboard at $api"
}
if [ -n "$org" ]; then
  step "The organization"
  sed -n 's/^SB_ADMIN_TOKEN=/authorization: Bearer /p' secrets.env >admin.header
  # What each step made is also kept in a file by the organization's name. A switchboard from before it could be
  # asked is taken at those files' word; one that can be asked is believed over them, as they may be from another
  # database.
  ask "/v1/admin/organizations?slug=$org"
  if [ "$status" = 200 ]; then
    asked=1
    id=$(field id answer)
    [ "$id" = "$(cat "org.$org.id" 2>/dev/null || :)" ] || rm -f "org.$org.id" "setup.$org.id" "org.$org.invited"
  else
    asked=0
    id=$(cat "org.$org.id" 2>/dev/null || :)
  fi
  if [ -z "$id" ]; then
    # Only an organization that was named is made: one taken from what an earlier run kept must be there still.
    [ -z "$org_guessed" ] ||
      die "this machine once made the organization $org, and this switchboard's database has none of that name: give --org $org to make it here, or --org with the one meant"
    call admin.header /v1/admin/orgs "{\"slug\":\"$org\",\"name\":\"$org\"}"
    id=$(field id answer)
    [ -n "$id" ] || die "the switchboard made the organization but did not say its id"
    say "made         the organization $org"
  else
    say "found        the organization $org"
  fi
  printf '%s\n' "$id" >"org.$org.id"
  # Where an issuer proves whose an email is, the email alone is let in, and nothing is made or sent. A switchboard
  # from before it kept such a list (404) is given an invite instead, as one with no issuer is.
  allowed='' keeps_list=0
  if [ -n "$issuer" ]; then
    ask "/v1/admin/orgs/$id/allowed"
    [ "$status" != 200 ] || keeps_list=1
    if [ -n "$join_given" ]; then
      [ "$keeps_list" = 1 ] || die "this switchboard ($image) is from before --join, so nobody can join $org by it: use a newer installer, or give --join none"
      grep -q '"everyone":true' answer || die "the switchboard does not say that everyone may join $org: its logs may say why (docker compose -p $PROJECT logs switchboard)"
    fi
  fi
  if [ -n "$admin" ] && [ "$keeps_list" = 1 ]; then
    status=$(curl -sS -m 20 -o answer -w '%{http_code}' -X POST "$api/v1/admin/orgs/$id/allowed" -H @admin.header \
      -H 'content-type: application/json' -d "{\"emails\":[\"$admin\"],\"role\":\"admin\"}") || die "could not reach the switchboard at $api"
    case $status in
      200) allowed=$(field result answer) ;;
      *) die "the switchboard refused to let $admin in ($status): $(head -c 300 answer)" ;;
    esac
  fi
  # An invite for this machine alone is not the one for the address it is given later: that run makes another.
  invited=$admin
  [ "$invite_here" = 0 ] || invited="$admin on this machine"
  if [ -z "$admin" ]; then
    [ "$keeps_list" = 1 ] && add="$command admin add you@example.com --org $org" || add="this again, with --org $org --admin you@example.com"
    say "admin        none named. To add one, at any time: $add"
  elif [ -n "$allowed" ]; then
    case $allowed in
      allowed) say "admin        $admin can sign in, as an admin of $org" ;;
      removed) die "$admin was removed from $org. To let them back in: $command admin add $admin --org $org --bring-back" ;;
      made_admin) say "admin        $admin, who was in $org already, is an admin of it now" ;;
      *) say "admin        $admin is an admin of $org already" ;;
    esac
    [ "$allowed" != allowed ] ||
      say "             They sign in with that email in the Harbor app: \"Use your own switchboard\", then ${address:-its address}"
  elif [ -s "org.$org.invited" ] && [ "$(cat "org.$org.invited")" = "$invited" ]; then
    say "kept         $org, with $admin invited already"
  else
    # An invite is made by a person of the organization, so its first person is one this script makes and then
    # locks: "setup", whose every token is revoked as soon as the invite is made.
    if [ "$asked" = 1 ]; then
      ask "/v1/admin/orgs/$id/people?handle=setup"
      [ "$status" = 200 ] || die "the switchboard refused to say who setup is ($status): $(head -c 300 answer)"
      setup=$(field id answer)
    else
      setup=$(cat "setup.$org.id" 2>/dev/null || :)
    fi
    if [ -z "$setup" ]; then
      call admin.header "/v1/admin/orgs/$id/people" '{"handle":"setup","name":"Setup","days":1}'
      setup=$(field id answer)
      [ -n "$setup" ] || die "the switchboard made the setup person but did not say its id"
      printf 'authorization: Bearer %s\n' "$(field token answer)" >setup.header
    else
      call admin.header "/v1/admin/orgs/$id/tokens" "{\"person\":\"$setup\",\"label\":\"setup\",\"days\":1}"
      printf 'authorization: Bearer %s\n' "$(field secret answer)$(field token answer)" >setup.header
    fi
    printf '%s\n' "$setup" >"setup.$org.id"
    call setup.header /v1/invites "{\"email\":\"$admin\",\"role\":\"admin\",\"days\":7}"
    code=$(field code answer)
    [ -n "$code" ] || die "the switchboard made the invite but gave no code"
    call admin.header "/v1/admin/orgs/$id/tokens/revoke-all" "{\"person\":\"$setup\"}"
    printf '%s\n' "$invited" >"org.$org.invited"
    say "invited      $admin, as an admin of $org, for 7 days"
    if [ -n "$issuer" ]; then
      say "             They sign in with that email in the Harbor app: \"Use your own switchboard\", then ${address:-its address}"
    else
      say "             Send them this link, and nobody else: whoever opens it first in the Harbor app is the admin."
      say "             It works once and is not shown again."
      say ""
      say "  $invite_address/v1/sign-in#invite=$code"
      [ "$invite_here" = 0 ] || {
        say ""
        say "             The link is for this machine alone. To open it on another, first run there and leave open:"
        say "             ssh -L $local_address:$local_address <this machine>"
      }
    fi
    code=''
  fi
  rm -f admin.header setup.header answer
fi

unfinished=0
step "Done"
say "The switchboard is running, and starts again with the machine."
if [ -n "$address" ]; then
  say "  address    $address"
else
  say "  address    http://$listen, in plain HTTP, for this machine alone. People and runners need an https:// address:"
  say "             put your proxy in front, or run this again with --domain"
fi
say "  files      $DIR (compose.yaml, and the secrets in secrets.env)"
say "  logs       docker compose -p $PROJECT logs -f switchboard"
[ -z "$metrics" ] || say "  metrics    http://$metrics/metrics"
say "  commands   $command --help"
say "  a runner   on each machine agents run on:  curl -fsSL https://harbor.town/install/runner | sh -s -- --url ${address:-https://its.address}"
