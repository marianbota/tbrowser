# Keymap defaults with `[keys]` overrides in Config File

Tbrowser ships baked-in desktop-browser `Ctrl+` shortcuts (`Ctrl+L` focus
URL Field, `Ctrl+R` reload, `Ctrl+Q` quit, and Tab shortcuts in v1) with no
Vim single-letter commands or Link Hints by default (see ADR-0018). The
keymap is overridable through the `Config File` at `[keys]`; users override
individual bindings without rewriting the full map. `config.toml` `[keys]`
overrides are **v1 scope**; opt-in Vim navigation and Link Hints are
deferred post-MVP.

Picked because the default shortcuts avoid colliding with direct keyboard
input into web forms and match every desktop browser user's expectations,
while the override file gives habitual customizers room without opening the
Vim/Emacs-style full-config-fight that a no-defaults policy would require.

## Considered options

- **Hardcoded keymap, no user override** — rejected. Useful for TUI
  veterans who want to remap; small ergonomic loss on a tool that lives
  in muscle memory for many users.
- **Vim/Emacs-style fully-no-defaults keymap** — rejected. Forces every
  user to write a default file before they can use Tbrowser at all; the
  discoverability cost is enormous for the 95% who never read the docs.
