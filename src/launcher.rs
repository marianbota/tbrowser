use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    Chromium,
    Firefox,
    Epiphany,
    Custom,
}

impl BrowserKind {
    pub fn slug(self) -> &'static str {
        match self {
            BrowserKind::Chromium => "chromium",
            BrowserKind::Firefox => "firefox",
            BrowserKind::Epiphany => "epiphany",
            BrowserKind::Custom => "custom",
        }
    }
}

/// Classify a known browser name and return ordered executable candidates to search on `PATH`.
fn browser_candidates(spec: &str) -> Option<(BrowserKind, Vec<&str>)> {
    let lower = spec.to_ascii_lowercase();
    match lower.as_str() {
        "chromium" => Some((
            BrowserKind::Chromium,
            vec!["chromium", "chromium-browser", "google-chrome"],
        )),
        "chromium-browser" | "google-chrome" | "chrome" => {
            Some((BrowserKind::Chromium, vec![spec]))
        }
        "firefox" => Some((BrowserKind::Firefox, vec!["firefox", "firefox-esr"])),
        "firefox-esr" => Some((BrowserKind::Firefox, vec![spec])),
        "epiphany" | "gnome-web" => Some((
            BrowserKind::Epiphany,
            vec!["epiphany", "epiphany-browser"],
        )),
        "epiphany-browser" => Some((BrowserKind::Epiphany, vec![spec])),
        _ => None,
    }
}

/// Resolve `--browser` (`chromium`, `chromium-browser`, `firefox`, `firefox-esr`, `epiphany`,
/// `epiphany-browser`, or a path) to `(kind, executable_path)`.
/// When omitted, auto-detects installed Chromium, Firefox, or Epiphany binaries on `PATH`.
pub fn resolve_browser(spec: Option<&str>) -> Result<(BrowserKind, PathBuf)> {
    if let Some(raw) = spec {
        if let Some((kind, candidates)) = browser_candidates(raw) {
            for candidate in &candidates {
                if let Some(path) = find_on_path(candidate) {
                    return Ok((kind, path));
                }
            }
            bail!(
                "browser '{raw}' not found on PATH (tried: {})",
                candidates.join(", ")
            );
        }

        let path = PathBuf::from(raw);
        if path.exists() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let kind = if name.contains("chrom") {
                BrowserKind::Chromium
            } else if name.contains("firefox") {
                BrowserKind::Firefox
            } else if name.contains("epiphany") {
                BrowserKind::Epiphany
            } else {
                BrowserKind::Custom
            };
            return Ok((kind, path));
        }
        bail!("--browser '{raw}' is neither a known browser name nor an existing file path");
    }

    for (name, kind) in [
        ("chromium", BrowserKind::Chromium),
        ("chromium-browser", BrowserKind::Chromium),
        ("google-chrome", BrowserKind::Chromium),
        ("firefox", BrowserKind::Firefox),
        ("firefox-esr", BrowserKind::Firefox),
        ("epiphany", BrowserKind::Epiphany),
        ("epiphany-browser", BrowserKind::Epiphany),
    ] {
        if let Some(path) = find_on_path(name) {
            return Ok((kind, path));
        }
    }

    bail!(
        "No supported Wayland browser found (tried chromium, chromium-browser, google-chrome, \
         firefox, firefox-esr, epiphany, epiphany-browser). Pass --browser <PATH>."
    );
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub struct LaunchOptions<'a> {
    pub kind: BrowserKind,
    pub binary: &'a Path,
    pub profile_dir: &'a Path,
    pub wayland_display: &'a str,
    pub width_px: u32,
    pub height_px: u32,
    pub initial_url: Option<&'a str>,
    pub log_path: Option<&'a Path>,
    pub no_sandbox: bool,
}

/// Spawn an unmodified Linux browser connected exclusively to Tbrowser's private Wayland socket.
pub fn spawn_browser(opts: LaunchOptions<'_>) -> Result<Child> {
    let xdg_cfg = opts.profile_dir.join("xdg_config");
    let xdg_cache = opts.profile_dir.join("xdg_cache");
    let _ = fs::create_dir_all(&xdg_cfg);
    let _ = fs::create_dir_all(&xdg_cache);

    let mut cmd = Command::new(opts.binary);
    cmd.env_remove("DISPLAY")
        .env("WAYLAND_DISPLAY", opts.wayland_display)
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("GDK_BACKEND", "wayland")
        .env("QT_QPA_PLATFORM", "wayland")
        .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .stdin(Stdio::null())
        .stdout(Stdio::null());

    if let Some(log) = opts.log_path {
        let file = OpenOptions::new().create(true).append(true).open(log)?;
        cmd.stderr(Stdio::from(file));
    } else {
        cmd.stderr(Stdio::null());
    }

    match opts.kind {
        BrowserKind::Chromium => {
            cmd.arg("--ozone-platform=wayland")
                .arg("--disable-gpu")
                .arg("--disable-gpu-compositing")
                .arg(format!("--user-data-dir={}", opts.profile_dir.display()))
                .arg("--no-first-run")
                .arg("--password-store=basic")
                .arg("--disable-dev-shm-usage")
                .arg("--disable-breakpad")
                .arg("--disable-crash-reporter")
                .arg(format!("--window-size={},{}", opts.width_px, opts.height_px));
            if opts.no_sandbox {
                cmd.arg("--no-sandbox").arg("--disable-setuid-sandbox");
            }
            if let Some(url) = opts.initial_url {
                cmd.arg(url);
            }
        }
        BrowserKind::Firefox => {
            cmd.arg("--no-remote")
                .arg("--profile")
                .arg(opts.profile_dir);
            if let Some(url) = opts.initial_url {
                cmd.arg(url);
            }
        }
        BrowserKind::Epiphany => {
            cmd.arg(format!("--profile={}", opts.profile_dir.display()));
            if let Some(url) = opts.initial_url {
                cmd.arg(url);
            }
        }
        BrowserKind::Custom => {
            if let Some(url) = opts.initial_url {
                cmd.arg(url);
            }
        }
    }

    cmd.spawn()
        .with_context(|| format!("failed to launch browser {}", opts.binary.display()))
}

/// Gracefully terminate the browser child process (`SIGTERM`, brief wait, then `SIGKILL`).
pub fn shutdown_browser(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pid = child.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_candidates_include_debian_and_pi_aliases() {
        assert_eq!(
            browser_candidates("chromium"),
            Some((
                BrowserKind::Chromium,
                vec!["chromium", "chromium-browser", "google-chrome"]
            ))
        );
        assert_eq!(
            browser_candidates("chromium-browser"),
            Some((BrowserKind::Chromium, vec!["chromium-browser"]))
        );
        assert_eq!(
            browser_candidates("firefox"),
            Some((BrowserKind::Firefox, vec!["firefox", "firefox-esr"]))
        );
        assert_eq!(
            browser_candidates("firefox-esr"),
            Some((BrowserKind::Firefox, vec!["firefox-esr"]))
        );
        assert_eq!(
            browser_candidates("epiphany"),
            Some((BrowserKind::Epiphany, vec!["epiphany", "epiphany-browser"]))
        );
        assert_eq!(
            browser_candidates("gnome-web"),
            Some((BrowserKind::Epiphany, vec!["epiphany", "epiphany-browser"]))
        );
        assert_eq!(
            browser_candidates("epiphany-browser"),
            Some((BrowserKind::Epiphany, vec!["epiphany-browser"]))
        );
        assert_eq!(browser_candidates("/usr/local/bin/my-browser"), None);
    }
}
