use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::Engine;

use crate::cli::ProtocolArg;
use crate::encoder::{create_shm_object, unlink_shm_object, KgpTransport};
use crate::session::CellPixelSize;

static ALT_SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_PROTOCOL: AtomicU8 = AtomicU8::new(0); // 0 = none, 1 = kgp, 2 = sixel

const RESTORE_KGP: &[u8] =
    b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[?25h\x1b[?1049l";
const RESTORE_SIXEL: &[u8] =
    b"\x1b[?8452l\x1b[?80l\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[?25h\x1b[?1049l";

const PROTO_NONE: u8 = 0;
const PROTO_KGP: u8 = 1;
const PROTO_SIXEL: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    Kgp(KgpTransport),
    Sixel { max_colors: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCaps {
    pub protocol: ImageProtocol,
    pub kgp_ok: bool,
    pub kgp_shm: bool,
    pub sixel_ok: bool,
    pub sixel_colors: u16,
    pub mouse_is_pixels: bool,
    pub cell_size: CellPixelSize,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProbeResult {
    kgp_ok: bool,
    kgp_shm: bool,
    sixel_ok: bool,
    sixel_colors: u16,
    mouse_is_pixels: bool,
    csi_cell_size: Option<CellPixelSize>,
}

/// RAII guard for raw mode, alternate screen, mouse tracking, and image protocol cleanup.
pub struct TerminalGuard {
    orig_termios: libc::termios,
    stdin_fd: i32,
    stdout_fd: i32,
    protocol: ImageProtocol,
    active: bool,
}

impl TerminalGuard {
    /// Detect unsupported multiplexers, probe KGP, Sixel, and SGR-Pixels capabilities,
    /// query cell pixel size, and enter alternate-screen raw mode.
    pub fn init(preferred: ProtocolArg) -> Result<(Self, TerminalCaps)> {
        check_multiplexer()?;

        let stdin_fd = io::stdin().as_raw_fd();
        let stdout_fd = io::stdout().as_raw_fd();
        let is_tty = unsafe { libc::isatty(stdin_fd) == 1 && libc::isatty(stdout_fd) == 1 };
        if !is_tty {
            bail!("tbrowser requires an interactive terminal (TTY) on stdin and stdout.");
        }

        let orig_termios = get_termios(stdin_fd)?;
        install_panic_hook(orig_termios, stdin_fd);

        let mut raw = orig_termios;
        unsafe { libc::cfmakeraw(&mut raw) };
        set_termios(stdin_fd, &raw)?;

        // Probe KGP, KGP shm (t=s), XTSMGRAPHICS color registers, SGR-Pixels (mode 1016),
        // CSI 16 t cell pixel size, and DA1 (Sixel attribute 4 + sentinel) before alt screen.
        let probe = match probe_capabilities(stdin_fd, stdout_fd) {
            Ok(v) => v,
            Err(e) => {
                let _ = set_termios(stdin_fd, &orig_termios);
                return Err(e);
            }
        };

        let protocol = match select_protocol(
            preferred,
            probe.kgp_ok,
            probe.kgp_shm,
            probe.sixel_ok,
            probe.sixel_colors,
        ) {
            Ok(p) => p,
            Err(e) => {
                let _ = set_termios(stdin_fd, &orig_termios);
                return Err(e);
            }
        };

        let (cols, rows, win_cell) = query_winsize(stdout_fd)?;
        let cell_size = win_cell.or(probe.csi_cell_size).unwrap_or_default();

        // Enter alternate screen, clear, hide cursor, enable protocol modes & SGR mouse tracking.
        let mut stdout = io::stdout();
        match protocol {
            ImageProtocol::Kgp(_) => {
                stdout.write_all(b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?25l")?;
                ACTIVE_PROTOCOL.store(PROTO_KGP, Ordering::SeqCst);
            }
            ImageProtocol::Sixel { .. } => {
                // ?80h enables DECSDM (disables sixel scrolling); ?8452h keeps cursor right of graphic.
                stdout.write_all(b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?25l\x1b[?80h\x1b[?8452h")?;
                ACTIVE_PROTOCOL.store(PROTO_SIXEL, Ordering::SeqCst);
            }
        }
        if probe.mouse_is_pixels {
            stdout.write_all(b"\x1b[?1003;1006;1016h")?;
        } else {
            stdout.write_all(b"\x1b[?1003;1006h")?;
        }
        stdout.flush()?;
        ALT_SCREEN_ACTIVE.store(true, Ordering::SeqCst);

        let guard = Self {
            orig_termios,
            stdin_fd,
            stdout_fd,
            protocol,
            active: true,
        };
        let caps = TerminalCaps {
            protocol,
            kgp_ok: probe.kgp_ok,
            kgp_shm: probe.kgp_shm,
            sixel_ok: probe.sixel_ok,
            sixel_colors: probe.sixel_colors,
            mouse_is_pixels: probe.mouse_is_pixels,
            cell_size,
            cols,
            rows,
        };
        Ok((guard, caps))
    }

    /// Re-query terminal rows, cols, and cell pixel size (for `SIGWINCH`).
    pub fn current_size(&self, fallback_cell: CellPixelSize) -> Result<(u16, u16, CellPixelSize)> {
        let (cols, rows, win_cell) = query_winsize(self.stdout_fd)?;
        Ok((cols, rows, win_cell.unwrap_or(fallback_cell)))
    }

    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        ALT_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
        ACTIVE_PROTOCOL.store(PROTO_NONE, Ordering::SeqCst);
        let seq = match self.protocol {
            ImageProtocol::Kgp(_) => RESTORE_KGP,
            ImageProtocol::Sixel { .. } => RESTORE_SIXEL,
        };
        let mut stdout = io::stdout();
        let _ = stdout.write_all(seq);
        let _ = stdout.flush();
        let _ = set_termios(self.stdin_fd, &self.orig_termios);
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Select the active Image Protocol based on CLI preference and detected terminal capabilities.
pub fn select_protocol(
    preferred: ProtocolArg,
    kgp_ok: bool,
    kgp_shm: bool,
    sixel_ok: bool,
    sixel_colors: u16,
) -> Result<ImageProtocol> {
    let kgp_transport = if kgp_shm {
        KgpTransport::SharedMemory
    } else {
        KgpTransport::Direct
    };
    let sixel_max = sixel_colors.clamp(2, 256);

    match preferred {
        ProtocolArg::Auto => {
            if kgp_ok {
                Ok(ImageProtocol::Kgp(kgp_transport))
            } else if sixel_ok {
                Ok(ImageProtocol::Sixel {
                    max_colors: sixel_max,
                })
            } else {
                bail!(
                    "Terminal does not appear to support the Kitty Graphics Protocol (KGP) or Sixel.\n\
                     KGP is supported by Ghostty, Kitty, WezTerm, and Konsole; \
                     Sixel is supported by foot, XTerm, WezTerm, Konsole, and mlterm."
                );
            }
        }
        ProtocolArg::Kgp => {
            if kgp_ok {
                Ok(ImageProtocol::Kgp(kgp_transport))
            } else {
                bail!(
                    "Requested --protocol kgp, but terminal does not appear to support the Kitty Graphics Protocol (KGP).\n\
                     Supported terminals include Ghostty, Kitty, WezTerm, and Konsole."
                );
            }
        }
        ProtocolArg::Sixel => {
            if sixel_ok {
                Ok(ImageProtocol::Sixel {
                    max_colors: sixel_max,
                })
            } else {
                bail!(
                    "Requested --protocol sixel, but terminal does not appear to support Sixel graphics.\n\
                     Supported terminals include foot, XTerm, WezTerm, Konsole, and mlterm."
                );
            }
        }
    }
}

fn check_multiplexer() -> Result<()> {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let in_screen = std::env::var_os("STY").is_some_and(|v| !v.is_empty());
    if in_tmux || in_screen {
        bail!(
            "Detected a terminal multiplexer ({}). \
             Multiplexer DCS passthrough is deferred post-v1; please run tbrowser directly \
             in a KGP- or Sixel-capable terminal such as Ghostty, Kitty, foot, WezTerm, or XTerm.",
            if in_tmux { "tmux" } else { "screen" }
        );
    }
    Ok(())
}

fn install_panic_hook(orig_termios: libc::termios, stdin_fd: i32) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if ALT_SCREEN_ACTIVE.swap(false, Ordering::SeqCst) {
            let seq = match ACTIVE_PROTOCOL.swap(PROTO_NONE, Ordering::SeqCst) {
                PROTO_SIXEL => RESTORE_SIXEL,
                _ => RESTORE_KGP,
            };
            let _ = unsafe { libc::write(libc::STDOUT_FILENO, seq.as_ptr().cast(), seq.len()) };
        }
        let _ = set_termios(stdin_fd, &orig_termios);
        prev(info);
    }));
}

fn get_termios(fd: i32) -> Result<libc::termios> {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::tcgetattr(fd, &mut t) };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("tcgetattr failed");
    }
    Ok(t)
}

fn set_termios(fd: i32, t: &libc::termios) -> Result<()> {
    let rc = unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, t) };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("tcsetattr failed");
    }
    Ok(())
}

/// Returns `(cols, rows, Option<CellPixelSize>)` from `TIOCGWINSZ`.
pub fn query_winsize(stdout_fd: i32) -> Result<(u16, u16, Option<CellPixelSize>)> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(stdout_fd, libc::TIOCGWINSZ, &mut ws) };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("ioctl(TIOCGWINSZ) failed");
    }
    let cols = ws.ws_col.max(1);
    let rows = ws.ws_row.max(2);
    let cell = if ws.ws_xpixel > 0 && ws.ws_ypixel > 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        let cw = (ws.ws_xpixel / ws.ws_col).max(1);
        let ch = (ws.ws_ypixel / ws.ws_row).max(1);
        Some(CellPixelSize {
            width: cw,
            height: ch,
        })
    } else {
        None
    };
    Ok((cols, rows, cell))
}

fn is_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
        || std::env::var_os("SSH_TTY").is_some_and(|v| !v.is_empty())
}

fn probe_capabilities(stdin_fd: i32, stdout_fd: i32) -> Result<ProbeResult> {
    // Query:
    // 1. KGP 1x1 RGB test image via direct transfer (expects `\x1b_Gi=31;OK\x1b\\`)
    // 2. Optional KGP 1x1 RGB test image via POSIX shared memory (expects `\x1b_Gi=32;OK\x1b\\`)
    // 3. XTSMGRAPHICS color register count for Sixel (expects `\x1b[?1;0;<n>S`)
    // 4. DECRQM for mode 1016 SGR-Pixels (expects `\x1b[?1016;1$y` or `\x1b[?1016;2$y`)
    // 5. CSI 16 t cell pixel size fallback (expects `\x1b[6;<h>;<w>t`)
    // 6. DA1 sentinel + Sixel attribute `4` (expects `\x1b[?...c`)
    let mut query = Vec::from(&b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"[..]);
    let probe_shm_name = if !is_ssh_session() {
        let name = format!("/tbrowser-probe-{}", std::process::id());
        if create_shm_object(&name, &[0, 0, 0]).is_ok() {
            let b64_name = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
            query.extend_from_slice(
                format!("\x1b_Gi=32,s=1,v=1,a=q,t=s,f=24,S=3;{b64_name}\x1b\\").as_bytes(),
            );
            Some(name)
        } else {
            None
        }
    } else {
        None
    };
    query.extend_from_slice(b"\x1b[?1;1;0S\x1b[?1016$p\x1b[16t\x1b[c");

    let written = unsafe { libc::write(stdout_fd, query.as_ptr().cast(), query.len()) };
    if written < 0 {
        if let Some(name) = probe_shm_name {
            unlink_shm_object(&name);
        }
        return Err(io::Error::last_os_error()).context("failed to write terminal capability probe");
    }

    let deadline = Instant::now() + Duration::from_millis(600);
    let mut response = Vec::with_capacity(512);
    let mut chunk = [0u8; 256];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut pfd = libc::pollfd {
            fd: stdin_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready <= 0 {
            if ready == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let n = unsafe { libc::read(stdin_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
        response.extend_from_slice(&chunk[..n as usize]);
        if has_da1_response(&response) {
            break;
        }
    }

    let resp_str = String::from_utf8_lossy(&response);
    let probe = parse_probe_flags(&resp_str);
    if !probe.kgp_shm {
        if let Some(name) = probe_shm_name {
            unlink_shm_object(&name);
        }
    }
    Ok(probe)
}

fn parse_probe_flags(resp_str: &str) -> ProbeResult {
    let kgp_ok = resp_str.contains("\x1b_Gi=31;OK");
    let kgp_shm = resp_str.contains("\x1b_Gi=32;OK");
    let sixel_ok = parse_da1_sixel(resp_str);
    let sixel_colors = parse_sixel_color_registers(resp_str).unwrap_or(256);
    let mouse_is_pixels =
        resp_str.contains("\x1b[?1016;1$y") || resp_str.contains("\x1b[?1016;2$y");
    let csi_cell_size = parse_csi_16t(resp_str);
    ProbeResult {
        kgp_ok,
        kgp_shm,
        sixel_ok,
        sixel_colors,
        mouse_is_pixels,
        csi_cell_size,
    }
}

fn parse_da1_sixel(resp_str: &str) -> bool {
    let bytes = resp_str.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' && bytes[i + 2] == b'?' {
            let start = i + 3;
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                j += 1;
            }
            if j > start && j < bytes.len() && bytes[j] == b'c' {
                if let Ok(params) = std::str::from_utf8(&bytes[start..j]) {
                    // Skip the first parameter (device class ID), check for exact attribute "4" (Sixel).
                    if params.split(';').skip(1).any(|p| p == "4") {
                        return true;
                    }
                }
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    false
}

fn parse_sixel_color_registers(resp_str: &str) -> Option<u16> {
    let marker = "\x1b[?1;0;";
    let mut search = resp_str;
    while let Some(pos) = search.find(marker) {
        let rest = &search[pos + marker.len()..];
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 && rest.as_bytes().get(digits_len) == Some(&b'S') {
            let count: u32 = rest[..digits_len].parse().ok()?;
            return Some(count.clamp(2, 256) as u16);
        }
        search = &rest[digits_len.min(rest.len())..];
    }
    None
}

fn has_da1_response(buf: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == 0x1b && buf[i + 1] == b'[' && buf[i + 2] == b'?' {
            let mut j = i + 3;
            while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                j += 1;
            }
            if j < buf.len() && buf[j] == b'c' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn parse_csi_16t(s: &str) -> Option<CellPixelSize> {
    let start = s.find("\x1b[6;")?;
    let rest = &s[start + 4..];
    let end = rest.find('t')?;
    let body = &rest[..end];
    let mut parts = body.split(';');
    let h: u16 = parts.next()?.parse().ok()?;
    let w: u16 = parts.next()?.parse().ok()?;
    if w > 0 && h > 0 {
        Some(CellPixelSize {
            width: w,
            height: h,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_da1_and_parses_csi_16t() {
        let sample =
            "\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[?1;0;256S\x1b[?1016;2$y\x1b[6;18;9t\x1b[?62;4c";
        assert!(has_da1_response(sample.as_bytes()));
        assert_eq!(
            parse_probe_flags(sample),
            ProbeResult {
                kgp_ok: true,
                kgp_shm: true,
                sixel_ok: true,
                sixel_colors: 256,
                mouse_is_pixels: true,
                csi_cell_size: Some(CellPixelSize {
                    width: 9,
                    height: 18
                }),
            }
        );
    }

    #[test]
    fn parses_da1_sixel_attribute_strictly() {
        assert!(parse_da1_sixel("\x1b[?62;4c"));
        assert!(parse_da1_sixel("\x1b[?63;1;2;4;22c"));
        assert!(!parse_da1_sixel("\x1b[?62;40;42;22c"));
        assert!(!parse_da1_sixel("\x1b[?4;22c"));
        assert!(!parse_da1_sixel("\x1b[?1016;2$y\x1b[?62;22c"));
        assert!(!parse_da1_sixel("\x1b[?1;0;256S\x1b[?62;22c"));
    }

    #[test]
    fn parses_sixel_color_registers_and_clamps_foot_65536() {
        assert_eq!(parse_sixel_color_registers("\x1b[?1;0;256S"), Some(256));
        assert_eq!(parse_sixel_color_registers("\x1b[?1;0;65536S"), Some(256));
        assert_eq!(parse_sixel_color_registers("\x1b[?1;0;16S"), Some(16));
        assert_eq!(parse_sixel_color_registers("\x1b[?1;3;0S"), None);
        assert_eq!(parse_sixel_color_registers("\x1b[?62;4c"), None);
    }

    #[test]
    fn select_protocol_handles_auto_and_explicit_modes() {
        assert_eq!(
            select_protocol(ProtocolArg::Auto, true, true, true, 256).unwrap(),
            ImageProtocol::Kgp(KgpTransport::SharedMemory)
        );
        assert_eq!(
            select_protocol(ProtocolArg::Auto, true, false, true, 256).unwrap(),
            ImageProtocol::Kgp(KgpTransport::Direct)
        );
        assert_eq!(
            select_protocol(ProtocolArg::Auto, false, false, true, 128).unwrap(),
            ImageProtocol::Sixel { max_colors: 128 }
        );
        assert!(select_protocol(ProtocolArg::Auto, false, false, false, 256).is_err());

        assert_eq!(
            select_protocol(ProtocolArg::Kgp, true, false, true, 256).unwrap(),
            ImageProtocol::Kgp(KgpTransport::Direct)
        );
        assert!(select_protocol(ProtocolArg::Kgp, false, false, true, 256).is_err());

        assert_eq!(
            select_protocol(ProtocolArg::Sixel, true, true, true, 64).unwrap(),
            ImageProtocol::Sixel { max_colors: 64 }
        );
        assert!(select_protocol(ProtocolArg::Sixel, true, true, false, 256).is_err());
    }

    #[test]
    fn incomplete_da1_returns_false() {
        assert!(!has_da1_response(b"\x1b[?62;4"));
        assert!(!has_da1_response(b"\x1b[?1016;2$y"));
    }
}
