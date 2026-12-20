# Embedded headless Wayland compositor backend

Tbrowser embeds a private, headless Wayland server (`wl_compositor`,
`wl_subcompositor`, `wl_shm`, `wl_output`, `wl_seat`, `wl_data_device_manager`,
and `xdg_wm_base`) bound to an isolated Unix socket (`WAYLAND_DISPLAY` set,
`DISPLAY` unset), and launches an unmodified Linux browser (`chromium`,
`firefox`, or `epiphany`) inside it. The browser draws its own native UI (tabs,
address bar, bookmarks, extensions, downloads) directly into memory; Tbrowser
composites the toplevel, subsurfaces, and popups and presents them inside
Ghostty or a `tuios` pane via KGP.

Picked so Tbrowser works cleanly inside `cage` + Ghostty + `tuios` (never
opening an external window and never hitting `cage`'s single-window limit),
keeps Google Account Sign-In / reCAPTCHA working with a real unmodified
browser, and cuts capture CPU by reading raw `wl_shm` pixels directly into KGP
shared memory (`t=s,f=32`) with fast PNG fallback (`t=d,f=100`).

## Considered options

- **CDP-driven headless Chromium (dropped ADR-0001/0016/0017/0018/0019)** —
  rejected. Google Account Sign-In and reCAPTCHA reject/challenge headless CDP
  sessions, and Chromium PNG screencast encoding pushed CPU above 20% on
  normal interactions.
- **CEF (Chromium Embedded Framework) OSR** — rejected. Google blocks embedded
  frameworks from OAuth sign-in by policy, and shipping CEF adds heavy C++
  build/binary costs.
- **WPE WebKit / WebKitGTK** — deferred. Lower baseline RAM, but mixed
  compatibility with Google Account OAuth flows compared to unmodified desktop
  browsers.
- **Offscreen `Xvfb` + X11** — rejected. Requires installing an extra external
  display server (`xorg-server-xvfb`), whereas an embedded Rust Wayland server
  needs no extra runtime packages.

## Consequences

- Tbrowser is Linux-focused (Wayland `wl_shm` + `libxkbcommon`).
- Software rendering (`wl_shm`) is portable and works with no GPU driver setup;
  heavy 1080p60 video may benefit from an optional `dmabuf` path later.
- `Ctrl+Q` quits Tbrowser; all other keys (including `Ctrl+L`, `Ctrl+T`,
  `Ctrl+C`, `Ctrl+V`, `Ctrl+R`) forward directly to the browser.
