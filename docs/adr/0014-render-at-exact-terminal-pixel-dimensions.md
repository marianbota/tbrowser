# Render at exact terminal pixel dimensions

Tbrowser queries the connected terminal for its Cell Pixel Size at
startup, computes `rows × cols × cell-pixel-size` (since the unmodified browser
draws its own native UI under ADR-0020, `bar_rows = 0`), and configures the
embedded Wayland output and `xdg_toplevel` to exactly that pixel size.
Terminal resizes (`SIGWINCH`) are debounced (~100 ms), immediately updating
the `wl_output` mode and sending a new `xdg_toplevel` configure event.
Sixel-only terminals (no Kitty/WezTerm cell-size query) fall back to a
font-metric estimate (~8×16 px per cell) overridable in the Config File.

Picked because it produces one Frame pixel-exact against the terminal
output, ending the blurriness of "render at viewport, scale down at
the terminal." The fallback estimate is intentional — it's still
pixel-exact at runtime, just with an educated guess about what "8×16"
might be.

## Considered options

- **Always render at fixed virtual viewport (e.g. 1280×800), scale in
  terminal-side encoder** — rejected. Re-scaling a 1280-px-wide raster
  into 80 cells loses pixel fidelity; CJK and small UI chrome both
  suffer, and Sixel bandwidth makes it worse.
- **Render at user-configurable DPR-multiplied viewport** — useful for
  HiDPI users but adds a config knob for a problem most modern terminals
  solve by reporting cell pixel size directly. Defer until asked.
