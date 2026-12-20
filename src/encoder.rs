use std::ffi::CString;
use std::io;

use base64::Engine;

pub(crate) const SYNC_START: &str = "\x1b[?2026h";
pub(crate) const SYNC_END: &str = "\x1b[?2026l";

pub use crate::sixel::SixelEncoder;

/// Transport mechanism used by `KgpEncoder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KgpTransport {
    /// Inline chunked base64 PNG (`t=d,f=100`). Works everywhere including `tuios` / SSH.
    Direct,
    /// POSIX shared memory (`t=s,f=32`) raw RGBA for zero-compression local transfers.
    SharedMemory,
}

/// Encodes a composited RGBA Frame for display in a terminal emulator via an Image Protocol.
pub trait FrameEncoder {
    /// Encode a tightly packed `width × height × 4` RGBA buffer positioned at
    /// `viewport_row_1based` (column 1).
    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        viewport_row_1based: u16,
    ) -> String;

    /// Escape sequence that clears any currently placed Frame images.
    fn clear_sequence(&mut self) -> String;
}

/// Double-buffered Kitty Graphics Protocol (KGP) encoder.
///
/// Alternates between image IDs `1` and `2`, deleting the previous image only after the
/// new frame upload finishes, and wraps each frame update in DEC Synchronized Output
/// (`CSI ?2026 h` ... `CSI ?2026 l`) so terminals like Ghostty never flash mid-upload.
#[derive(Debug)]
pub struct KgpEncoder {
    transport: KgpTransport,
    active_id: Option<u32>,
    shm_seq: u64,
}

impl KgpEncoder {
    pub const CHUNK_SIZE: usize = 4096;

    pub const fn new(transport: KgpTransport) -> Self {
        Self {
            transport,
            active_id: None,
            shm_seq: 0,
        }
    }

    pub const fn transport(&self) -> KgpTransport {
        self.transport
    }

    fn encode_direct_png(&self, out: &mut String, rgba: &[u8], width: u32, height: u32, image_id: u32) {
        let png_bytes = encode_fast_png(rgba, width, height);
        let b64_png = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        let bytes = b64_png.as_bytes();
        if bytes.len() <= Self::CHUNK_SIZE {
            out.push_str(&format!(
                "\x1b_Ga=T,f=100,i={image_id},p=1,q=2,C=1;{b64_png}\x1b\\"
            ));
            return;
        }

        let chunks: Vec<&str> = bytes
            .chunks(Self::CHUNK_SIZE)
            .map(|c| std::str::from_utf8(c).expect("base64 is valid ASCII"))
            .collect();

        let last_idx = chunks.len() - 1;
        for (idx, chunk) in chunks.into_iter().enumerate() {
            if idx == 0 {
                out.push_str(&format!(
                    "\x1b_Ga=T,f=100,i={image_id},p=1,q=2,C=1,m=1;{chunk}\x1b\\"
                ));
            } else if idx == last_idx {
                out.push_str(&format!("\x1b_Gm=0;{chunk}\x1b\\"));
            } else {
                out.push_str(&format!("\x1b_Gm=1;{chunk}\x1b\\"));
            }
        }
    }

    fn try_encode_shm_rgba(
        &mut self,
        out: &mut String,
        rgba: &[u8],
        width: u32,
        height: u32,
        image_id: u32,
    ) -> bool {
        if rgba.is_empty() {
            return false;
        }
        self.shm_seq = self.shm_seq.wrapping_add(1);
        let name = format!("/tbrowser-kgp-{}-{}", std::process::id(), self.shm_seq);
        if create_shm_object(&name, rgba).is_err() {
            return false;
        }
        // Per KGP spec, the terminal unlinks the shm object after reading it.
        let b64_name = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
        out.push_str(&format!(
            "\x1b_Ga=T,t=s,f=32,s={width},v={height},S={},i={image_id},p=1,q=2,C=1;{b64_name}\x1b\\",
            rgba.len()
        ));
        true
    }
}

impl FrameEncoder for KgpEncoder {
    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        viewport_row_1based: u16,
    ) -> String {
        let next_id = match self.active_id {
            Some(1) => 2,
            _ => 1,
        };

        let mut out = String::with_capacity(match self.transport {
            KgpTransport::SharedMemory => 256,
            KgpTransport::Direct => rgba.len() / 2 + 256,
        });

        out.push_str(SYNC_START);
        // Move cursor to the start of the viewport without scrolling (`C=1`).
        out.push_str(&format!("\x1b[{viewport_row_1based};1H"));

        let used_shm = self.transport == KgpTransport::SharedMemory
            && self.try_encode_shm_rgba(&mut out, rgba, width, height, next_id);
        if !used_shm {
            self.encode_direct_png(&mut out, rgba, width, height, next_id);
        }

        // Delete the previous frame only after the new frame has been transmitted.
        if let Some(prev_id) = self.active_id {
            out.push_str(&format!("\x1b_Ga=d,d=i,i={prev_id},q=2\x1b\\"));
        }

        out.push_str(SYNC_END);
        self.active_id = Some(next_id);
        out
    }

    fn clear_sequence(&mut self) -> String {
        self.active_id = None;
        format!("{SYNC_START}\x1b_Ga=d,d=i,i=1,q=2\x1b\\\x1b_Ga=d,d=i,i=2,q=2\x1b\\{SYNC_END}")
    }
}

/// Fast, low-CPU PNG encoding (`Compression::Fast`, `FilterType::NoFilter`) for `t=d` fallback.
pub fn encode_fast_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() / 4 + 128);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::FilterType::NoFilter);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(rgba).expect("write PNG pixels");
    }
    out
}

/// Create a POSIX shared memory object named `name` (starting with `/`) and write `bytes`.
/// Cleans up via `shm_unlink` on any failure.
pub fn create_shm_object(name: &str, bytes: &[u8]) -> io::Result<()> {
    let cname = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "shm name contains NUL"))?;

    let fd = unsafe {
        libc::shm_open(
            cname.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let len = bytes.len() as libc::off_t;
    if unsafe { libc::ftruncate(fd, len) } != 0 {
        let err = io::Error::last_os_error();
        unsafe {
            libc::close(fd);
            libc::shm_unlink(cname.as_ptr());
        }
        return Err(err);
    }

    let mut written = 0usize;
    while written < bytes.len() {
        let n = unsafe {
            libc::write(
                fd,
                bytes[written..].as_ptr().cast(),
                bytes.len() - written,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            unsafe {
                libc::close(fd);
                libc::shm_unlink(cname.as_ptr());
            }
            return Err(err);
        }
        written += n as usize;
    }

    unsafe {
        libc::close(fd);
    }
    Ok(())
}

/// Remove a POSIX shared memory object (best effort).
pub fn unlink_shm_object(name: &str) {
    if let Ok(cname) = CString::new(name) {
        unsafe {
            libc::shm_unlink(cname.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_rgba_encodes_valid_png_wrapped_in_sync_output() {
        let rgba = [0x22, 0x44, 0x88, 0xff].repeat(4);
        let mut enc = KgpEncoder::new(KgpTransport::Direct);
        let seq = enc.encode_rgba(&rgba, 2, 2, 1);
        assert!(seq.starts_with("\x1b[?2026h\x1b[1;1H\x1b_Ga=T,f=100,i=1,p=1,q=2,C=1;"));
        assert!(seq.ends_with("\x1b\\\x1b[?2026l"));
        let b64 = seq
            .split(';')
            .nth(2)
            .unwrap()
            .split("\x1b\\")
            .next()
            .unwrap();
        let png = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn double_buffers_image_ids_and_deletes_previous_after_upload() {
        let rgba = [0x10, 0x20, 0x30, 0xff];
        let mut enc = KgpEncoder::new(KgpTransport::Direct);

        let f1 = enc.encode_rgba(&rgba, 1, 1, 1);
        assert!(f1.contains("i=1,p=1"));
        assert!(!f1.contains("a=d"));

        let f2 = enc.encode_rgba(&rgba, 1, 1, 1);
        let upload_pos = f2.find("i=2,p=1").expect("upload to i=2");
        let delete_pos = f2
            .find("\x1b_Ga=d,d=i,i=1,q=2\x1b\\")
            .expect("delete old i=1");
        assert!(delete_pos > upload_pos);

        let f3 = enc.encode_rgba(&rgba, 1, 1, 1);
        let upload_pos = f3.find("i=1,p=1").expect("upload to i=1");
        let delete_pos = f3
            .find("\x1b_Ga=d,d=i,i=2,q=2\x1b\\")
            .expect("delete old i=2");
        assert!(delete_pos > upload_pos);
    }

    #[test]
    fn clear_sequence_deletes_both_buffers_and_resets_active_id() {
        let rgba = [0x01, 0x02, 0x03, 0xff];
        let mut enc = KgpEncoder::new(KgpTransport::Direct);
        let _ = enc.encode_rgba(&rgba, 1, 1, 1);
        assert_eq!(
            enc.clear_sequence(),
            "\x1b[?2026h\x1b_Ga=d,d=i,i=1,q=2\x1b\\\x1b_Ga=d,d=i,i=2,q=2\x1b\\\x1b[?2026l"
        );
        let next = enc.encode_rgba(&rgba, 1, 1, 1);
        assert!(next.contains("i=1,p=1"));
        assert!(!next.contains("a=d"));
    }

    #[test]
    fn shared_memory_transport_writes_raw_rgba_bytes() {
        let rgba = vec![0x11, 0x22, 0x33, 0xff, 0xaa, 0xbb, 0xcc, 0xff];
        let mut enc = KgpEncoder::new(KgpTransport::SharedMemory);
        let seq = enc.encode_rgba(&rgba, 2, 1, 1);

        let expected_prefix = format!(
            "\x1b[?2026h\x1b[1;1H\x1b_Ga=T,t=s,f=32,s=2,v=1,S={},i=1,p=1,q=2,C=1;",
            rgba.len()
        );
        assert!(seq.starts_with(&expected_prefix), "unexpected seq: {seq}");

        let after_semi = &seq[expected_prefix.len()..];
        let b64_name = after_semi.split("\x1b\\").next().unwrap();
        let name_bytes = base64::engine::general_purpose::STANDARD
            .decode(b64_name)
            .expect("valid base64 shm name");
        let name = String::from_utf8(name_bytes).expect("utf8 shm name");

        let cname = CString::new(name.as_str()).unwrap();
        let fd = unsafe { libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0) };
        assert!(fd >= 0, "shm_open read failed for {name}");
        let mut read_buf = vec![0u8; rgba.len()];
        let n = unsafe { libc::read(fd, read_buf.as_mut_ptr().cast(), read_buf.len()) };
        unsafe {
            libc::close(fd);
        }
        unlink_shm_object(&name);

        assert_eq!(n as usize, rgba.len());
        assert_eq!(read_buf, rgba);
    }
}
