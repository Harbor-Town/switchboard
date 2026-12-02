# Switchboard

- Never edit a migration once it is committed; add a new one. `migrations/sha256sums` and a test hold you to it,
  and a switchboard refuses to start on a database whose migration has changed since it was applied.
