# Tbrowser

Tbrowser is a terminal-native web browser wrapper for Linux. It embeds a private, headless Wayland compositor and launches an unmodified desktop browser (`chromium`, `chromium-browser`, `firefox`, `firefox-esr`, `epiphany`, or `epiphany-browser`) inside it, rendering the browser window directly into your terminal emulator over the **Kitty Graphics Protocol (KGP)** or **Sixel**.

## Supported Terminals

Tbrowser probes your terminal at startup, prefers KGP when available, falls back to Sixel, and exits with a clear message if neither is detected (or when launched inside `tmux`/`screen`).

- **KGP:** Ghostty, Kitty, WezTerm, Konsole
- **Sixel:** foot, XTerm, WezTerm, Konsole, mlterm

## Install from `.deb` (GitHub Releases)

Pre-built `.deb` packages are published on GitHub Releases for:

| Platform | Architecture | Package |
| --- | --- | --- |
| Debian 12+ / Ubuntu 22.04+ | x86_64 | `tbrowser_<version>_amd64.deb` |
| Raspberry Pi OS 64-bit / Debian 12+ | aarch64 | `tbrowser_<version>_arm64.deb` |
| Debian 12 32-bit | x86 | `tbrowser_<version>_i386.deb` |
| Debian 12 / Raspberry Pi OS 32-bit | armv7 | `tbrowser_<version>_armhf.deb` |

On a fresh install:

```sh
sudo apt update
sudo apt install ./tbrowser_<version>_<arch>.deb
```

`apt install` automatically resolves runtime dependencies (`libc6`, `libxkbcommon0`, `xkb-data`) and recommends a supported browser (`chromium | firefox | firefox-esr | epiphany-browser`). If no browser is installed yet, install one explicitly:

```sh
sudo apt install chromium
```

(Or `firefox-esr` / `epiphany-browser`.)

## Build from Source

Install the `libxkbcommon` development headers and a Rust toolchain, then build:

```sh
sudo apt install libxkbcommon-dev xkb-data build-essential pkg-config
cargo build --release --locked
```

The compiled binary is at `target/release/tbrowser`.

## Usage

```sh
# Launch auto-detected browser with auto-detected image protocol (prefers KGP, falls back to Sixel)
tbrowser https://example.com

# Choose a specific browser or executable path
tbrowser --browser chromium https://example.com
tbrowser --browser firefox-esr https://example.com
tbrowser --browser epiphany-browser https://example.com

# Force an image protocol (auto | kgp | sixel)
tbrowser --protocol sixel https://example.com
tbrowser --protocol kgp https://example.com

# Run with an ephemeral profile deleted on exit
tbrowser --incognito https://example.com

# Write diagnostic logs and browser stderr to a file
tbrowser --log /tmp/tbrowser.log https://example.com
```

Press **`Ctrl+Q`** to quit cleanly and restore the terminal.

## License

MIT — see [LICENSE](LICENSE).
