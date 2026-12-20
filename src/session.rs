use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Physical pixel dimensions of a single terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPixelSize {
    pub width: u16,
    pub height: u16,
}

impl Default for CellPixelSize {
    fn default() -> Self {
        Self {
            width: 8,
            height: 16,
        }
    }
}

/// Exact terminal and viewport pixel metrics with `bar_rows` subtracted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportMetrics {
    pub cols: u16,
    pub rows: u16,
    pub bar_rows: u16,
    pub cell: CellPixelSize,
    pub width_px: u32,
    pub height_px: u32,
}

impl ViewportMetrics {
    pub fn compute(cols: u16, rows: u16, cell: CellPixelSize, bar_rows: u16) -> Self {
        let safe_cols = cols.max(1);
        let safe_rows = rows.max(bar_rows + 1);
        let vp_rows = safe_rows - bar_rows;
        let width_px = u32::from(safe_cols) * u32::from(cell.width.max(1));
        let height_px = u32::from(vp_rows) * u32::from(cell.height.max(1));
        Self {
            cols: safe_cols,
            rows: safe_rows,
            bar_rows,
            cell,
            width_px,
            height_px,
        }
    }

    pub fn viewport_row_1based(self) -> u16 {
        self.bar_rows + 1
    }
}

/// Enforces a minimum interval between forwarded bare hover (`wl_pointer.motion`) events.
#[derive(Debug)]
pub struct HoverThrottle {
    min_interval: Duration,
    last_sent: Option<Instant>,
}

impl HoverThrottle {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_sent: None,
        }
    }

    pub fn should_forward(&mut self, now: Instant) -> bool {
        match self.last_sent {
            Some(prev) if now.duration_since(prev) < self.min_interval => false,
            _ => {
                self.last_sent = Some(now);
                true
            }
        }
    }
}

/// Paces composited frame emissions and `wl_surface.frame` callbacks.
#[derive(Debug)]
pub struct FramePacer {
    min_interval: Duration,
    last_tick: Option<Instant>,
}

impl FramePacer {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_tick: None,
        }
    }

    /// Returns `None` if a frame may be emitted now (recording `now`),
    /// or `Some(delay)` if the caller should wait before emitting.
    pub fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        if let Some(prev) = self.last_tick {
            let elapsed = now.duration_since(prev);
            if elapsed < self.min_interval {
                return Some(self.min_interval - elapsed);
            }
        }
        self.last_tick = Some(now);
        None
    }

    pub fn reset(&mut self) {
        self.last_tick = None;
    }
}

/// Skips encoding and transmitting consecutive byte-identical Frame payloads.
#[derive(Debug, Default)]
pub struct FrameDeduper {
    last_sig: Option<(usize, u64)>,
}

impl FrameDeduper {
    pub fn is_duplicate_bytes(&mut self, data: &[u8]) -> bool {
        let mut hasher = DefaultHasher::new();
        data.hash(&mut hasher);
        let sig = (data.len(), hasher.finish());

        if self.last_sig == Some(sig) {
            true
        } else {
            self.last_sig = Some(sig);
            false
        }
    }

    pub fn invalidate(&mut self) {
        self.last_sig = None;
    }
}

/// Owns the active browser Profile directory and enforces single-instance locking
/// for persistent profiles (or deletes the temporary directory on drop in Incognito Mode).
pub struct ProfileLock {
    dir: PathBuf,
    ephemeral: bool,
    _lock_file: Option<File>,
}

impl ProfileLock {
    pub fn acquire(incognito: bool, browser_slug: &str) -> Result<Self> {
        if incognito {
            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!("tbrowser-incognito-{browser_slug}-{pid}-{nanos}"));
            fs::create_dir_all(&dir)
                .with_context(|| format!("failed to create incognito profile dir {:?}", dir))?;
            return Ok(Self {
                dir,
                ephemeral: true,
                _lock_file: None,
            });
        }

        let dir = xdg_data_home()?
            .join("tbrowser")
            .join(format!("profile-{browser_slug}"));
        Self::acquire_at(dir)
    }

    pub fn acquire_at(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create profile dir {:?}", dir))?;
        let lock_path = dir.join("tbrowser.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("failed to open lock file {:?}", lock_path))?;

        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                bail!(
                    "Profile at {} is already in use by another tbrowser instance. \
                     Run with --incognito to start an ephemeral session.",
                    dir.display()
                );
            }
            return Err(err).with_context(|| format!("failed to lock {:?}", lock_path));
        }

        Ok(Self {
            dir,
            ephemeral: false,
            _lock_file: Some(file),
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        if self.ephemeral {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn xdg_data_home() -> Result<PathBuf> {
    if let Some(val) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(val));
    }
    let home = std::env::var_os("HOME").context("HOME is not set and XDG_DATA_HOME is empty")?;
    Ok(PathBuf::from(home).join(".local").join("share"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_metrics_supports_zero_bar_rows() {
        let vp = ViewportMetrics::compute(
            120,
            40,
            CellPixelSize {
                width: 9,
                height: 18,
            },
            0,
        );
        assert_eq!(vp.width_px, 120 * 9);
        assert_eq!(vp.height_px, 40 * 18);
        assert_eq!(vp.viewport_row_1based(), 1);
    }

    #[test]
    fn frame_pacer_and_deduper() {
        let mut pacer = FramePacer::new(Duration::from_millis(50));
        let t0 = Instant::now();
        assert_eq!(pacer.next_delay(t0), None);
        assert_eq!(
            pacer.next_delay(t0 + Duration::from_millis(15)),
            Some(Duration::from_millis(35))
        );
        assert_eq!(pacer.next_delay(t0 + Duration::from_millis(50)), None);
        pacer.reset();
        assert_eq!(pacer.next_delay(t0 + Duration::from_millis(55)), None);

        let mut dedup = FrameDeduper::default();
        assert!(!dedup.is_duplicate_bytes(b"frameA"));
        assert!(dedup.is_duplicate_bytes(b"frameA"));
        assert!(!dedup.is_duplicate_bytes(b"frameB"));
        dedup.invalidate();
        assert!(!dedup.is_duplicate_bytes(b"frameB"));
    }

    #[test]
    fn profile_lock_rejects_second_instance_and_cleans_incognito() {
        let dir = std::env::temp_dir().join(format!("tbrowser-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let first = ProfileLock::acquire_at(dir.clone()).expect("first lock");
        let err = ProfileLock::acquire_at(dir.clone()).err().expect("lock conflict");
        assert!(err.to_string().contains("--incognito"));
        drop(first);
        let _ = fs::remove_dir_all(&dir);

        let path = {
            let lock = ProfileLock::acquire(true, "chromium").expect("incognito lock");
            let p = lock.path().to_path_buf();
            assert!(p.exists());
            p
        };
        assert!(!path.exists());
    }
}
