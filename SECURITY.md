# Security

Please report a vulnerability privately, not in a public issue or pull request. Use GitHub's private reporting:
**Security → Report a vulnerability** on this repository.

Say what you found, how to reproduce it, and what it lets someone do. We will acknowledge it, keep you told of the
fix, and credit you when it ships, unless you would rather not be named.

What counts: anything that lets a caller read or change what is not theirs (another org's events, a conversation
they are not in, a token that is not theirs), sign in without a valid token, keep using a revoked or expired one, or
take down a server with little effort. `PROTOCOL.md` says who may read and do what; a server that does otherwise is
a bug worth reporting.

Not a vulnerability: `crates/switchboard/src/testing_issuer/key.der` is a key for tests and is public on purpose.
Nothing outside a test trusts it unless it is told to.
