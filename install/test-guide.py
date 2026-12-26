#!/usr/bin/env python3
"""Tests the questions switchboard.sh asks: a person's side of them, typed at a terminal of its own.

    sudo python3 install/test-guide.py [image]

Run it as root on a machine made for the test, with Docker and no switchboard, as test-switchboard.sh is: it ends by
installing one. Each answer is typed only once its question is on the screen, and nothing waits on a clock but the
limit after which a question that never comes is a failure.
"""

import os
import pty
import re
import select
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
INSTALLER = os.path.join(HERE, "switchboard.sh")
DIR = "/opt/harbor-switchboard"
IMAGE = ["--image", sys.argv[1]] if len(sys.argv) > 1 else []
passed = 0


def fail(why, screen=""):
    print(f"FAILED  {why}\n{screen}", file=sys.stderr)
    sys.exit(1)


def ok(what):
    global passed
    passed += 1
    print(f"ok {passed}  {what}", flush=True)


class Terminal:
    """The installer, with a terminal and its standard input closed, as `curl … | sh` leaves it."""

    def __init__(self, *given):
        self.screen, self.seen = "", 0
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.dup2(os.open("/dev/null", os.O_RDONLY), 0)
            os.execvp("sh", ["sh", INSTALLER, *given])

    def read(self, limit):
        if not select.select([self.fd], [], [], limit)[0]:
            return None
        try:
            got = os.read(self.fd, 65536)
        except OSError:  # Linux's word for a terminal whose program has ended.
            got = b""
        self.screen += got.decode(errors="replace").replace("\r\n", "\n")
        return got

    def expect(self, words, limit=60):
        """Wait until these words are on the screen, after what was waited for last."""
        end = time.monotonic() + limit
        while words not in self.screen[self.seen :]:
            got = self.read(max(0, end - time.monotonic()))
            if got is None or got == b"":
                fail(f"it never said: {words}", self.screen)
        self.seen = self.screen.index(words, self.seen) + len(words)

    def answer(self, question, typed):
        self.expect(question)
        os.write(self.fd, typed.encode() + b"\n")

    def ends(self, limit=300):
        end = time.monotonic() + limit
        while True:
            got = self.read(max(0, end - time.monotonic()))
            if got is None:
                fail("it did not end", self.screen)
            if got == b"":
                break
        return os.waitstatus_to_exitcode(os.waitpid(self.pid, 0)[1])

    def goes_away(self, limit=60):
        """Close the terminal under it, as a lost connection does: it is sent a hangup, and its reads fail."""
        signal.signal(signal.SIGALRM, lambda *_: fail("it outlived its terminal", self.screen))
        signal.alarm(limit)
        os.close(self.fd)
        os.waitpid(self.pid, 0)
        signal.alarm(0)


def untouched(what):
    if os.path.exists(DIR):
        fail(f"{what} changed the machine")


if os.path.exists(DIR):
    fail(f"this machine already has {DIR}: the test is for a fresh machine")

# For a team, with every question asked. Each kind of answer is given wrongly once.
SECRET = "postgres://sb:hunter2-secret@db.example.com:5432/switchboard"
t = Terminal("--dry-run", "--guide")
t.answer("Where will it run?", "")
t.answer("What is it for?", "7")
t.answer("A number from 1 to 2", "02")
t.answer("A number from 1 to 2", "2")
t.answer("The name people will reach it at", "Not A Name")
t.answer("A whole name in lower case", "sb.example.com")
t.answer("Can the internet reach this machine at sb.example.com", "perhaps")
t.answer("y or n, please.", "n")
t.answer("The certificate, as PEM", "/no/such/file")
t.answer("The whole path, from /", "/etc/hostname")
t.answer("Its private key", "/etc/hostname")
t.answer("Where is the database?", "1")
t.answer("(not shown)", "mysql://no")
t.answer("An address that starts with postgres://", SECRET)
t.answer("How do people sign in?", "2")
t.answer("The issuer's address", "http://plain.example.com")
t.answer("Its https:// address", "https://id.example.com")
t.answer("The client id it gave", "abc")
t.answer("Create your organization now?", "")
t.answer("A short name for it", "Acme Inc")
t.answer("2 to 40 lower-case letters", "acme")
t.answer("The email of its first admin", "ann")
t.answer("An email address, such as", "ann@example.com")
t.answer("Send Harbor's makers a usage report", "")
if t.ends() != 0:
    fail("the questions with --dry-run failed", t.screen)
for line in [
    "https://sb.example.com on every address",
    "yours, at the address you typed",
    "at https://id.example.com, as the client abc",
    "organization acme, with ann@example.com as an admin",
    "sh switchboard.sh --domain sb.example.com --cert /etc/hostname --key /etc/hostname --database-url-file /root/database-url"
    " --issuer https://id.example.com --audience abc --org acme --admin ann@example.com",
    "A dry run: nothing was changed.",
]:
    if line not in t.screen:
        fail(f"the plan does not say: {line}", t.screen)
if "hunter2" in t.screen:
    fail("the database's password was shown on the screen")
if "usage " in t.screen.split("== The plan")[1]:
    fail("usage reports are on though nobody said yes", t.screen)
left = subprocess.run(["grep", "-rl", "hunter2", "/tmp"], capture_output=True, text=True).stdout
if left:
    fail(f"the database's address was left in {left}")
untouched("a dry run")
ok("every question is asked, a wrong answer is asked again, and the plan and the options say what was answered")

t = Terminal(*(["--guide", *IMAGE] if IMAGE else []))
t.answer("Where will it run?", "2")
if t.ends() != 0 or "an EC2 instance" not in t.screen or "RDS for PostgreSQL" not in t.screen:
    fail("it does not say what to make in AWS", t.screen)
untouched("choosing AWS")
ok("for AWS it says what to make there, and stops")

t = Terminal(*(["--guide", *IMAGE] if IMAGE else []))
t.expect("Where will it run?")
# The Enter after it is for a Ctrl-C that lands just before the shell starts to read, which it acts on after the read.
os.write(t.fd, b"\x03\n")
if t.ends() == 0:
    fail("Ctrl-C was taken as an answer", t.screen)
untouched("Ctrl-C")


def trial(last):
    t = Terminal(*(["--guide", *IMAGE] if IMAGE else []))
    t.answer("Where will it run?", "")
    t.answer("What is it for?", "")
    t.answer("Create your organization now?", "y")
    t.answer("A short name for it", "acme")
    t.answer("The email of its first admin", "ann@example.com")
    t.answer("Send Harbor's makers a usage report", "n")
    t.answer("Install this?", last)
    return t, t.ends(600)


t, status = trial("n")
if status != 0 or "Nothing was changed." not in t.screen:
    fail("saying no to the plan did not end it", t.screen)
untouched("saying no to the plan")
ok("Ctrl-C, or no to the plan, changes nothing")

# A terminal that goes away leaves no password behind.
t = Terminal("--guide", "--dry-run")
t.answer("Where will it run?", "")
t.answer("What is it for?", "2")
t.answer("The name people will reach it at", "sb.example.com")
t.answer("Can the internet reach", "")
t.answer("Where is the database?", "")
t.answer("(not shown)", SECRET)
t.expect("How do people sign in?")
t.goes_away()
if subprocess.run(["grep", "-rlq", "hunter2", "/tmp"]).returncode == 0:
    fail("a terminal that went away left the database's address behind")
t = Terminal("--guide", "--domain", "sb.example.com")
if t.ends() == 0 or "beside it only" not in t.screen:
    fail("an option the questions would ask for again was taken beside them", t.screen)

# One that stops part way says how to go on: here something else has the port.
with socket.create_server(("127.0.0.1", 4600)):
    t, status = trial("")
if status == 0 or "--database-here --org acme --admin ann@example.com" not in t.screen.split("It did not finish.")[-1]:
    fail("one that stopped part way does not say how to go on", t.screen)
again = subprocess.run(["docker", "compose", "-p", "harbor-switchboard", "down", "-v"], cwd=DIR, capture_output=True, text=True)
if again.returncode != 0:
    fail("what stopped part way could not be cleared", again.stderr)
subprocess.run(["rm", "-rf", DIR], check=True)
ok("one that stops part way says how to go on, and a terminal that goes away leaves no secret")

t, status = trial("")
if status != 0:
    fail("the install failed", t.screen)
link = re.search(r"^  (http://127\.0\.0\.1:4600)/v1/sign-in#invite=(\S+)$", t.screen, re.M)
if not link:
    fail("no invite link was printed", t.screen)
signed = subprocess.run(
    ["curl", "-fsS", "-X", "POST", link[1] + "/v1/sign-in", "-H", "content-type: application/json", "-d", "@-"],
    input='{"invite":"%s","handle":"ann"}' % link[2],
    capture_output=True,
    text=True,
)
if '"role":"admin"' not in signed.stdout or '"org_slug":"acme"' not in signed.stdout:
    fail("the invite did not make an admin of acme", signed.stdout + signed.stderr)
ok("five answers and a yes end with a switchboard answering and an invite that makes its admin")

# With one here, the same line is how it is upgraded: it asks nothing.
t = Terminal(*IMAGE)
if t.ends() != 0 or "Where will it run?" in t.screen or "changed      nothing" not in t.screen:
    fail("a second run asked again, or changed something", t.screen)
t = Terminal("--guide")
if t.ends() == 0 or "there is a switchboard here already" not in t.screen:
    fail("the questions were asked where a switchboard is", t.screen)
ok("run again it asks nothing and changes nothing")

print(f"{passed} guided installer checks passed")
