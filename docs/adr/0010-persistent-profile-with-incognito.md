# Persistent Profile with --incognito flag

Tbrowser's default Profile is a persistent directory at
`$XDG_DATA_HOME/tbrowser/profile` (XDG-aware). Cookies, localStorage,
IndexedDB, history, and bookmarks accumulate across runs; logging in once
keeps the user logged in next time `tbrowser` is run.

A `--incognito` flag creates an ephemeral Profile for the lifetime of the
invocation and deletes it on quit; intended for users who want a Session
without state leak, and for users testing websites with a clean slate.

Picked because persistent default matches user expectation of a "browser"
— login persists, returning pages retain cookies — and the flag covers
the privacy-conscious and one-off-test use cases without making ephemeral
the default and breaking the chrome-shape habit.

## Considered options

- **Always-ephemeral** — rejected. Every launch requires re-logging into
  every site; maximizes privacy but kills the most common browser feature
  (login persistence).
- **Multiple named profiles** (`--profile <name>`) — deferred. Useful but
  adds a profile-picker UI and directory-management complexity that v1
  doesn't earn.
