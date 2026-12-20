# Sixel and Kitty Graphics Protocol as supported Image Protocols

Tbrowser supports Sixel and the Kitty Graphics Protocol (KGP). At startup
it queries the connected terminal, prefers KGP when both are available,
falls back to Sixel, and refuses (with a clear error) if neither is
detected. MVP implements **KGP only** (returning a clear error if KGP is
unavailable); v1 adds **Sixel** fallback behind the same `Frame Encoder`
trait. Multiplexer (`tmux`/`screen`) DCS passthrough wrapping is deferred
post-v1: Tbrowser detects multiplexers without direct protocol support and
warns or refuses cleanly rather than emitting broken escapes. Picked because
the two together cover modern terminals (Kitty, Ghostty, foot, WezTerm,
Konsole) and legacy populations (XTerm, older foot) with a single binary.

## Considered options

- **KGP only** — rejected. Drops every XTerm, every iTerm2, and older
  foot/screen setups. KGP is the modern aim, but reach is part of what
  "browser-grade install base" means.
- **Sixel only** — rejected. Sixel typically caps at 256 colors per cell
  and lacks animation, which collides with the goal of rendering a webpage
  in a decent manner.
- **Adding iTerm2 inline images** — deferred. macOS-only, KGP is the modern
  descendant, and there is no iTerm2-specific audience to chase yet.
