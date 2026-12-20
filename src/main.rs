use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use tracing::{error, info};

use tbrowser::cli::{normalize_url, Cli};
use tbrowser::encoder::{FrameEncoder, KgpEncoder, SixelEncoder};
use tbrowser::input::{parse_events, KeyCode, KeyEvent, MouseButton, MouseEventKind, TermEvent};
use tbrowser::launcher::{resolve_browser, shutdown_browser, spawn_browser, LaunchOptions};
use tbrowser::session::{FrameDeduper, FramePacer, HoverThrottle, ProfileLock, ViewportMetrics};
use tbrowser::terminal::{ImageProtocol, TerminalGuard};
use tbrowser::wayland::WaylandCompositor;

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging(cli.log.as_deref())?;

    // 1. Resolve unmodified browser & acquire per-browser Profile lock.
    let (browser_kind, browser_path) = resolve_browser(cli.browser.as_deref())?;
    let profile_lock = ProfileLock::acquire(cli.incognito, browser_kind.slug())?;
    let initial_url = cli.url.as_deref().map(normalize_url);

    // 2. Probe terminal capabilities (KGP, t=s shm, Sixel, SGR-Pixels, CellPixelSize) & enter alt screen.
    let (mut term_guard, caps) = TerminalGuard::init(cli.protocol)?;
    let mut vp = ViewportMetrics::compute(caps.cols, caps.rows, caps.cell_size, 0);
    let mut encoder: Box<dyn FrameEncoder> = match caps.protocol {
        ImageProtocol::Kgp(transport) => Box::new(KgpEncoder::new(transport)),
        ImageProtocol::Sixel { max_colors } => Box::new(SixelEncoder::new(max_colors)),
    };

    // 3. Start embedded headless Wayland compositor.
    let mut compositor = WaylandCompositor::new(vp.width_px, vp.height_px)?;

    // 4. Block SIGWINCH & SIGCHLD and create signalfd BEFORE spawning browser (race-free).
    let sig_fd = create_signalfd()?;

    // 5. Launch unmodified browser connected exclusively to our private Wayland socket.
    let mut child = spawn_browser(LaunchOptions {
        kind: browser_kind,
        binary: &browser_path,
        profile_dir: profile_lock.path(),
        wayland_display: compositor.socket_name(),
        width_px: vp.width_px,
        height_px: vp.height_px,
        initial_url: initial_url.as_deref(),
        log_path: cli.log.as_deref(),
        no_sandbox: false,
    })?;

    info!(
        "tbrowser started: browser={} ({}) socket={} viewport={}x{}px protocol={:?} kgp_shm={} sixel_colors={} mouse_pixels={}",
        browser_kind.slug(),
        browser_path.display(),
        compositor.socket_name(),
        vp.width_px,
        vp.height_px,
        caps.protocol,
        caps.kgp_shm,
        caps.sixel_colors,
        caps.mouse_is_pixels
    );

    // 6. Single-threaded poll(2) event loop.
    let stdin_fd = io::stdin().as_raw_fd();
    let listen_fd = compositor.listening_fd();
    let wayland_fd = compositor.display_fd();
    let sig_raw_fd = sig_fd.as_raw_fd();

    let mut pending_input = Vec::with_capacity(4096);
    let mut read_buf = [0u8; 4096];
    let mut esc_deadline: Option<Instant> = None;
    let mut resize_deadline: Option<Instant> = None;
    let mut frame_deadline: Option<Instant> = None;

    let mut hover_throttle = HoverThrottle::new(Duration::from_millis(80));
    let mut frame_pacer = FramePacer::new(Duration::from_millis(50)); // ~20 fps cap
    let mut frame_deduper = FrameDeduper::default();
    let mut should_quit = false;

    while !should_quit {
        let now = Instant::now();
        let timeout_ms = next_timeout_ms(now, esc_deadline, resize_deadline, frame_deadline);

        let mut pfds = [
            libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listen_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wayland_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sig_raw_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            error!("poll failed: {err}");
            break;
        }

        // Terminal input
        if (pfds[0].revents & libc::POLLIN) != 0 {
            let n = unsafe { libc::read(stdin_fd, read_buf.as_mut_ptr().cast(), read_buf.len()) };
            if n == 0 {
                break;
            }
            if n > 0 {
                pending_input.extend_from_slice(&read_buf[..n as usize]);
                let evs = parse_events(&mut pending_input, caps.mouse_is_pixels, vp.cell, false);
                for ev in evs {
                    if handle_term_event(ev, &mut compositor, &mut hover_throttle) {
                        should_quit = true;
                        break;
                    }
                }
                esc_deadline = if pending_input.first() == Some(&0x1b) && pending_input.len() == 1 {
                    Some(Instant::now() + Duration::from_millis(50))
                } else {
                    None
                };
            }
        }

        // Flush lone Escape if its disambiguation window elapsed.
        if let Some(dl) = esc_deadline {
            if Instant::now() >= dl {
                esc_deadline = None;
                for ev in parse_events(&mut pending_input, caps.mouse_is_pixels, vp.cell, true) {
                    if handle_term_event(ev, &mut compositor, &mut hover_throttle) {
                        should_quit = true;
                        break;
                    }
                }
            }
        }

        // Wayland client connections & protocol messages
        if (pfds[1].revents & libc::POLLIN) != 0 || (pfds[2].revents & libc::POLLIN) != 0 {
            if let Err(err) = compositor.accept_and_dispatch() {
                error!("wayland dispatch error: {err}");
            }
        }

        // Signals (SIGWINCH resize debounce, SIGCHLD browser exit)
        if (pfds[3].revents & libc::POLLIN) != 0 {
            let mut got_winch = false;
            let mut got_chld = false;
            drain_signalfd(sig_raw_fd, &mut got_winch, &mut got_chld);
            if got_winch {
                resize_deadline = Some(Instant::now() + Duration::from_millis(100));
            }
            if got_chld && matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
        }

        // Apply debounced terminal resize.
        if let Some(dl) = resize_deadline {
            if Instant::now() >= dl {
                resize_deadline = None;
                if let Ok((cols, rows, new_cell)) = term_guard.current_size(vp.cell) {
                    vp = ViewportMetrics::compute(cols, rows, new_cell, 0);
                    frame_deduper.invalidate();
                    frame_pacer.reset();
                    frame_deadline = None;
                    let _ = write_stdout(&encoder.clear_sequence());
                    compositor.resize(vp.width_px, vp.height_px);
                }
            }
        }

        // Paced composite + encode + frame callbacks.
        let now = Instant::now();
        let should_render = match frame_deadline {
            Some(dl) => now >= dl,
            None => true,
        };
        if should_render {
            match frame_pacer.next_delay(now) {
                None => {
                    frame_deadline = None;
                    let (w, h) = compositor.dimensions();
                    if let Some(rgba) = compositor.composite_if_dirty() {
                        if !frame_deduper.is_duplicate_bytes(rgba) {
                            let seq = encoder.encode_rgba(rgba, w, h, vp.viewport_row_1based());
                            let _ = write_stdout(&seq);
                        }
                    }
                    compositor.fire_frame_callbacks();
                }
                Some(delay) => {
                    frame_deadline = Some(now + delay);
                }
            }
        }
    }

    shutdown_browser(&mut child);
    drop(compositor);
    term_guard.restore();
    Ok(())
}

fn handle_term_event(
    ev: TermEvent,
    compositor: &mut WaylandCompositor,
    hover_throttle: &mut HoverThrottle,
) -> bool {
    match ev {
        TermEvent::Key(key) => {
            if is_quit_chord(&key) {
                return true;
            }
            compositor.send_key(key);
        }
        TermEvent::Mouse(mouse) => {
            if matches!(mouse.kind, MouseEventKind::Move(MouseButton::None))
                && !hover_throttle.should_forward(Instant::now())
            {
                return false;
            }
            compositor.send_mouse(mouse);
        }
    }
    false
}

fn is_quit_chord(key: &KeyEvent) -> bool {
    key.modifiers.ctrl && matches!(key.code, KeyCode::Char('q'))
}

fn next_timeout_ms(
    now: Instant,
    esc_dl: Option<Instant>,
    resize_dl: Option<Instant>,
    frame_dl: Option<Instant>,
) -> i32 {
    let mut best: Option<Duration> = None;
    for dl in [esc_dl, resize_dl, frame_dl].into_iter().flatten() {
        let rem = dl.saturating_duration_since(now);
        best = Some(match best {
            Some(cur) => cur.min(rem),
            None => rem,
        });
    }
    match best {
        Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
        None => 250,
    }
}

fn create_signalfd() -> Result<OwnedFd> {
    let mut mask: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGWINCH);
        libc::sigaddset(&mut mask, libc::SIGCHLD);
        if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error()).context("sigprocmask failed");
        }
        let fd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("signalfd failed");
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

fn drain_signalfd(fd: i32, got_winch: &mut bool, got_chld: &mut bool) {
    let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::signalfd_siginfo>();
    loop {
        let n = unsafe { libc::read(fd, (&mut info as *mut libc::signalfd_siginfo).cast(), size) };
        if n != size as isize {
            break;
        }
        match info.ssi_signo as i32 {
            libc::SIGWINCH => *got_winch = true,
            libc::SIGCHLD => *got_chld = true,
            _ => {}
        }
    }
}

fn write_stdout(s: &str) -> io::Result<()> {
    let mut stdout = io::stdout();
    stdout.write_all(s.as_bytes())?;
    stdout.flush()
}

fn init_logging(log_path: Option<&Path>) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("TBROWSER_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    if let Some(path) = log_path {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(file)
            .try_init()
            .ok();
    } else if std::env::var_os("TBROWSER_LOG").is_some() {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(io::stderr)
            .try_init()
            .ok();
    }
    Ok(())
}
