use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use tbrowser::encoder::{unlink_shm_object, FrameEncoder, KgpEncoder, KgpTransport, SixelEncoder};
use tbrowser::input::{KeyCode, KeyEvent, Modifiers, MouseButton, MouseEvent, MouseEventKind};
use tbrowser::launcher::{shutdown_browser, spawn_browser, BrowserKind, LaunchOptions};
use tbrowser::session::ProfileLock;
use tbrowser::wayland::WaylandCompositor;

#[test]
fn wayland_compositor_hosts_unmodified_chromium_and_encodes_kgp() {
    let chromium = Path::new("/usr/bin/chromium");
    if !chromium.exists() {
        eprintln!("skipping wayland_smoke: /usr/bin/chromium not found");
        return;
    }

    let profile = ProfileLock::acquire(true, "chromium-wl-smoke").expect("incognito profile");
    let log_path = profile.path().join("browser.log");
    let mut compositor = WaylandCompositor::new(800, 600).expect("wayland compositor");

    let url = r#"data:text/html,<html><body style="background:%23224488;color:white"><h1>Hello Wayland Tbrowser</h1></body></html>"#;
    let mut child = spawn_browser(LaunchOptions {
        kind: BrowserKind::Chromium,
        binary: chromium,
        profile_dir: profile.path(),
        wayland_display: compositor.socket_name(),
        width_px: 800,
        height_px: 600,
        initial_url: Some(url),
        log_path: Some(&log_path),
        no_sandbox: true,
    })
    .expect("spawn chromium");

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut captured: Option<Vec<u8>> = None;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            panic!("chromium exited early with {status}; log:\n{log}");
        }

        let mut pfds = [
            libc::pollfd {
                fd: compositor.listening_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: compositor.display_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        unsafe { libc::poll(pfds.as_mut_ptr(), 2, 30) };

        compositor.accept_and_dispatch().expect("dispatch");
        if let Some(rgba) = compositor.composite_if_dirty() {
            // Confirm we received a real rendered browser frame (not just solid #181818 background).
            let has_non_bg = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] != 0x18 || px[1] != 0x18 || px[2] != 0x18);
            if has_non_bg {
                captured = Some(rgba.to_vec());
                break;
            }
        }
        compositor.fire_frame_callbacks();
    }

    let Some(rgba) = captured else {
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        shutdown_browser(&mut child);
        panic!("timed out waiting for non-blank wl_shm frame from Chromium; log:\n{log}");
    };
    assert_eq!(rgba.len(), 800 * 600 * 4);

    // 1. Direct PNG KGP encoding
    let mut direct_enc = KgpEncoder::new(KgpTransport::Direct);
    let direct_seq = direct_enc.encode_rgba(&rgba, 800, 600, 1);
    assert!(direct_seq.starts_with("\x1b[?2026h\x1b[1;1H\x1b_Ga=T,f=100,i=1,p=1,q=2,C=1"));
    assert!(direct_seq.ends_with("\x1b\\\x1b[?2026l"));

    // 2. Shared-memory raw RGBA KGP encoding
    let mut shm_enc = KgpEncoder::new(KgpTransport::SharedMemory);
    let shm_seq = shm_enc.encode_rgba(&rgba, 800, 600, 1);
    let prefix = format!(
        "\x1b[?2026h\x1b[1;1H\x1b_Ga=T,t=s,f=32,s=800,v=600,S={},i=1,p=1,q=2,C=1;",
        rgba.len()
    );
    assert!(shm_seq.starts_with(&prefix));
    let b64_name = shm_seq[prefix.len()..].split("\x1b\\").next().unwrap();
    let shm_name =
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64_name).unwrap())
            .unwrap();
    unlink_shm_object(&shm_name);

    // 3. Sixel encoding
    let mut sixel_enc = SixelEncoder::new(256);
    let sixel_seq = sixel_enc.encode_rgba(&rgba, 800, 600, 1);
    assert!(sixel_seq.starts_with("\x1b[?2026h\x1b[1;1H\x1bP0;1q\"1;1;800;600"));
    assert!(sixel_seq.contains("#0;2;"));
    assert!(sixel_seq.ends_with("\x1b\\\x1b[?2026l"));

    // 4. Input forwarding & resize smoke check
    compositor.send_mouse(MouseEvent {
        kind: MouseEventKind::Press(MouseButton::Left),
        x: 200,
        y: 200,
        modifiers: Modifiers::default(),
    });
    compositor.send_mouse(MouseEvent {
        kind: MouseEventKind::Release(MouseButton::Left),
        x: 200,
        y: 200,
        modifiers: Modifiers::default(),
    });
    compositor.send_key(KeyEvent::plain(KeyCode::Char('a')));
    compositor.resize(640, 480);
    compositor.accept_and_dispatch().expect("post-resize dispatch");

    shutdown_browser(&mut child);
}
