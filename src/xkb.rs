use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::io::{FromRawFd, OwnedFd};
use std::ptr;

use anyhow::{bail, Result};

use crate::input::{KeyCode, KeyEvent};

// Minimal FFI bindings to libxkbcommon (system library) to emit a valid XKB v1 keymap.
#[repr(C)]
struct XkbContext {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbKeymap {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbRuleNames {
    rules: *const libc::c_char,
    model: *const libc::c_char,
    layout: *const libc::c_char,
    variant: *const libc::c_char,
    options: *const libc::c_char,
}

const XKB_CONTEXT_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_COMPILE_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_FORMAT_TEXT_V1: u32 = 1;

#[link(name = "xkbcommon")]
extern "C" {
    fn xkb_context_new(flags: u32) -> *mut XkbContext;
    fn xkb_context_unref(ctx: *mut XkbContext);
    fn xkb_keymap_new_from_names(
        ctx: *mut XkbContext,
        names: *const XkbRuleNames,
        flags: u32,
    ) -> *mut XkbKeymap;
    fn xkb_keymap_get_as_string(keymap: *mut XkbKeymap, format: u32) -> *mut libc::c_char;
    fn xkb_keymap_unref(keymap: *mut XkbKeymap);
}

/// XKB modifier bit masks matching standard `evdev` US keymap.
pub const XKB_MOD_SHIFT: u32 = 1;
pub const XKB_MOD_CTRL: u32 = 4;
pub const XKB_MOD_ALT: u32 = 8;

/// Generate a standard US `evdev` XKB keymap string (`XKB_KEYMAP_FORMAT_TEXT_V1`).
pub fn generate_us_keymap() -> Result<String> {
    unsafe {
        let ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
        if ctx.is_null() {
            bail!("xkb_context_new returned null");
        }
        let rules = CString::new("evdev").unwrap();
        let model = CString::new("pc105").unwrap();
        let layout = CString::new("us").unwrap();
        let names = XkbRuleNames {
            rules: rules.as_ptr(),
            model: model.as_ptr(),
            layout: layout.as_ptr(),
            variant: ptr::null(),
            options: ptr::null(),
        };
        let keymap = xkb_keymap_new_from_names(ctx, &names, XKB_KEYMAP_COMPILE_NO_FLAGS);
        if keymap.is_null() {
            xkb_context_unref(ctx);
            bail!("xkb_keymap_new_from_names failed for us/evdev");
        }
        let raw_str = xkb_keymap_get_as_string(keymap, XKB_KEYMAP_FORMAT_TEXT_V1);
        if raw_str.is_null() {
            xkb_keymap_unref(keymap);
            xkb_context_unref(ctx);
            bail!("xkb_keymap_get_as_string returned null");
        }
        let result = CStr::from_ptr(raw_str).to_string_lossy().into_owned();
        libc::free(raw_str.cast());
        xkb_keymap_unref(keymap);
        xkb_context_unref(ctx);
        Ok(result)
    }
}

/// Create an anonymous `memfd` containing the NUL-terminated XKB keymap string.
/// Returns `(fd, size_including_nul)`.
pub fn create_keymap_memfd(keymap: &str) -> io::Result<(OwnedFd, u32)> {
    let name = CString::new("tbrowser-keymap").unwrap();
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes = keymap.as_bytes();
    let mut all = Vec::with_capacity(bytes.len() + 1);
    all.extend_from_slice(bytes);
    all.push(0);

    let mut written = 0usize;
    while written < all.len() {
        let n = unsafe { libc::write(fd, all[written..].as_ptr().cast(), all.len() - written) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            unsafe { libc::close(fd) };
            return Err(err);
        }
        written += n as usize;
    }

    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok((owned, all.len() as u32))
}

/// Map a terminal `KeyEvent` to `(linux_evdev_keycode, xkb_mods_depressed)` for US layout.
pub fn key_event_to_evdev(ev: &KeyEvent) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    if ev.modifiers.shift {
        mods |= XKB_MOD_SHIFT;
    }
    if ev.modifiers.ctrl {
        mods |= XKB_MOD_CTRL;
    }
    if ev.modifiers.alt {
        mods |= XKB_MOD_ALT;
    }

    let (code, needs_shift) = match ev.code {
        KeyCode::Escape => (1, false),
        KeyCode::Backspace => (14, false),
        KeyCode::Tab => (15, false),
        KeyCode::Enter => (28, false),
        KeyCode::Home => (102, false),
        KeyCode::ArrowUp => (103, false),
        KeyCode::PageUp => (104, false),
        KeyCode::ArrowLeft => (105, false),
        KeyCode::ArrowRight => (106, false),
        KeyCode::End => (107, false),
        KeyCode::ArrowDown => (108, false),
        KeyCode::PageDown => (109, false),
        KeyCode::Delete => (111, false),
        KeyCode::Char(ch) => char_to_evdev(ch)?,
    };

    if needs_shift {
        mods |= XKB_MOD_SHIFT;
    }
    Some((code, mods))
}

fn char_to_evdev(ch: char) -> Option<(u32, bool)> {
    let pair = match ch {
        'a' => (30, false),
        'b' => (48, false),
        'c' => (46, false),
        'd' => (32, false),
        'e' => (18, false),
        'f' => (33, false),
        'g' => (34, false),
        'h' => (35, false),
        'i' => (23, false),
        'j' => (36, false),
        'k' => (37, false),
        'l' => (38, false),
        'm' => (50, false),
        'n' => (49, false),
        'o' => (24, false),
        'p' => (25, false),
        'q' => (16, false),
        'r' => (19, false),
        's' => (31, false),
        't' => (20, false),
        'u' => (22, false),
        'v' => (47, false),
        'w' => (17, false),
        'x' => (45, false),
        'y' => (21, false),
        'z' => (44, false),
        'A' => (30, true),
        'B' => (48, true),
        'C' => (46, true),
        'D' => (32, true),
        'E' => (18, true),
        'F' => (33, true),
        'G' => (34, true),
        'H' => (35, true),
        'I' => (23, true),
        'J' => (36, true),
        'K' => (37, true),
        'L' => (38, true),
        'M' => (50, true),
        'N' => (49, true),
        'O' => (24, true),
        'P' => (25, true),
        'Q' => (16, true),
        'R' => (19, true),
        'S' => (31, true),
        'T' => (20, true),
        'U' => (22, true),
        'V' => (47, true),
        'W' => (17, true),
        'X' => (45, true),
        'Y' => (21, true),
        'Z' => (44, true),
        '1' => (2, false),
        '2' => (3, false),
        '3' => (4, false),
        '4' => (5, false),
        '5' => (6, false),
        '6' => (7, false),
        '7' => (8, false),
        '8' => (9, false),
        '9' => (10, false),
        '0' => (11, false),
        '!' => (2, true),
        '@' => (3, true),
        '#' => (4, true),
        '$' => (5, true),
        '%' => (6, true),
        '^' => (7, true),
        '&' => (8, true),
        '*' => (9, true),
        '(' => (10, true),
        ')' => (11, true),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        ' ' => (57, false),
        _ => return None,
    };
    Some(pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_xkb_us_keymap() {
        let map = generate_us_keymap().expect("xkb keymap");
        assert!(map.starts_with("xkb_keymap {"), "unexpected header: {}", &map[..40.min(map.len())]);
        let (_fd, size) = create_keymap_memfd(&map).expect("keymap memfd");
        assert_eq!(size as usize, map.len() + 1);
    }

    #[test]
    fn maps_letters_shifted_symbols_arrows_and_ctrl() {
        assert_eq!(key_event_to_evdev(&KeyEvent::plain(KeyCode::Char('a'))), Some((30, 0)));
        assert_eq!(
            key_event_to_evdev(&KeyEvent::plain(KeyCode::Char('A'))),
            Some((30, XKB_MOD_SHIFT))
        );
        assert_eq!(
            key_event_to_evdev(&KeyEvent::plain(KeyCode::Char('?'))),
            Some((53, XKB_MOD_SHIFT))
        );
        assert_eq!(
            key_event_to_evdev(&KeyEvent::plain(KeyCode::ArrowDown)),
            Some((108, 0))
        );
        assert_eq!(
            key_event_to_evdev(&KeyEvent::ctrl('l')),
            Some((38, XKB_MOD_CTRL))
        );
    }
}
