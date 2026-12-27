# Switchboard

- Never edit a migration once it is committed; add a new one. `migrations/sha256sums` and a test hold you to it,
  and a switchboard refuses to start on a database whose migration has changed since it was applied.
- **Every release must bring what is already out there up to date.** The oldest supported are the switchboard, runner and
  `harbor` 0.4.2 and the app 0.4.1; nothing before them is. Before changing anything a release leaves behind or that
  another program relies on (a settings or token file, a folder, a service's file, an installer's layout, an option or a
  command, the API, the database), stop and work out what happens on a machine that has the old one:
  - read the old form and write the new one, and raise the format's version (`settings::VERSION`) if an older program
    could misread it. `crates/sdk/tests/released/` holds what each release wrote; a test reads all of it with today's
    code. When a format changes, add a folder there for the last release that wrote the old one, and never edit one;
  - a switchboard goes on answering the runners and apps of every supported release, as it is updated before them;
  - updating is `harbor update`, which runs the new release's installer. No update may need a step typed by hand.
  Tell the user in plain words, before writing it, about any change that needs this thought, and what you mean to do. If
  something cannot be carried over, that is theirs to decide, and the release's notes must say it.
