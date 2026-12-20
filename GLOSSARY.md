# Tbrowser

A terminal-native web browser wrapper for Linux. Tbrowser embeds a private,
headless Wayland server (**Embedded Compositor**) and launches an unmodified
Linux browser inside it, compositing its native window (tabs, address bar,
popups, and rendered pages) directly into Ghostty or a `tuios` pane through an
**Image Protocol**.

## Concepts

**Image Protocol**: a terminal escape-sequence family that paints pixel data
into the cell grid of a terminal emulator. Tbrowser supports the **Kitty
Graphics Protocol (KGP)** (using local POSIX shared memory `t=s,f=32` when
supported and fast PNG `t=d,f=100` fallback otherwise) and **Sixel** (RGB555
median-cut palette quantization with sparse per-band RLE). At startup it prefers
KGP and falls back to Sixel (overridable via `--protocol`). Multiplexer
(`tmux`/`screen`) DCS passthrough is deferred post-v1. See ADR-0003.
_Avoid_: terminal graphics, terminal image format

**Embedded Compositor**: the private, headless Wayland server inside Tbrowser
(`wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_output`, `wl_seat`,
`wl_data_device_manager`, `xdg_wm_base`) bound to an isolated Unix socket so
the **Browser Process** never opens an external desktop window. See ADR-0020.
_Avoid_: headless browser, display server

**Browser Process**: an unmodified desktop Linux browser (`chromium`,
`firefox`, or `epiphany`) launched against the **Embedded Compositor** with
`WAYLAND_DISPLAY` set and `DISPLAY` unset, drawing its own native UI and web
content into `wl_shm` buffers. See ADR-0020.
_Avoid_: rendering backend, headless Chromium

**Frame**: a composited RGBA raster of the **Browser Process**'s active
toplevel window, subsurfaces, and open popups for a moment in time, paced and
encoded through an **Image Protocol** into the terminal.
_Avoid_: screenshot

**Profile**: a directory of persistent browser state per browser kind —
default `$XDG_DATA_HOME/tbrowser/profile-<browser>`. See ADR-0010.
_Avoid_: user data dir

**Incognito Mode**: a Tbrowser invocation with `--incognito`, using a fresh
ephemeral **Profile** deleted on quit.

**Session**: one Tbrowser invocation, from launch to quit, owning one
**Embedded Compositor** and one **Browser Process**.

**Cell Pixel Size**: the width and height of one terminal cell in physical
pixels, used to size the Wayland output and browser window to exact terminal
pixel dimensions (`rows × cols × cell-pixel-size`). See ADR-0014.
_Avoid_: font size

**Config File**: planned user-customizable TOML settings file at
`$XDG_CONFIG_HOME/tbrowser/config.toml` (v1 scope). See ADR-0015.
_Avoid_: settings file

## Components

The runtime pieces inside a Tbrowser process, in their order on the data path:

1. **Browser Launcher** — resolves `--browser` (or auto-detects `chromium` →
   `firefox` → `epiphany`), isolates environment variables, and manages the
   **Browser Process** lifetime.
2. **Embedded Compositor** — serves Wayland globals over a private socket,
   handles `wl_shm` buffer commits, composites toplevels/subsurfaces/popups
   into an RGBA canvas, and paces `wl_surface.frame` callbacks.
3. **Input Translator** — converts terminal key and SGR-Pixels mouse events
   into Wayland `wl_pointer` and XKB `wl_keyboard` events (`Ctrl+Q` quits).
4. **Frame Encoder** — encodes composited RGBA **Frames** behind a shared trait
   into either double-buffered KGP sequences (`t=s,f=32` raw RGBA when local shm
   is supported, fast PNG `t=d,f=100` fallback otherwise) or Sixel sequences,
   wrapped in DEC Synchronized Output.
