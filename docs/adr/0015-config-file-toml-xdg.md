# Config File at `$XDG_CONFIG_HOME/tbrowser/config.toml`, TOML

Tbrowser reads `$XDG_CONFIG_HOME/tbrowser/config.toml` (default
`~/.config/tbrowser/config.toml`) at startup. Top-level keys:

- `[keys]` — keymap overrides (see ADR-0013).
- `backend_binary` — Headless Shell binary path override (see ADR-0016).
- `profile_dir` — Profile directory override (default
  `$XDG_DATA_HOME/tbrowser/profile`, see ADR-0010).
- `download_dir` — Download Sink override (default `$XDG_DOWNLOAD_DIR`,
  see ADR-0011).
- `cell_pixel_size_fallback` — `(width, height)` in pixels for Sixel-only
  terminals that don't reply to cell-size queries (see ADR-0014).

Missing keys fall back to built-in defaults; malformed values produce a
startup error with file path and key. `config.toml` loading is **v1 scope**
(MVP uses CLI flags and built-in defaults). Picked because TOML is the
de-facto config format for Rust tools and XDG-aware paths match every
recent terminal tool's convention.

## Considered options

- **CLI flags only** — rejected. Forces users to remember flags for any
  deviation from defaults and loses the keymap override story.
- **Env vars only** — rejected. Hard to express a multi-line keymap
  override; collides with the `XDG_CONFIG_HOME` precedent.
- **JSON** — rejected. TOML wins on config-file readability for the same
  reason: comments, multi-line keys, no trailing-comma drama.
