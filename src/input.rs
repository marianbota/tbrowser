use crate::session::CellPixelSize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
}

impl KeyEvent {
    pub const fn new(code: KeyCode, modifiers: Modifiers) -> Self {
        Self { code, modifiers }
    }

    pub const fn plain(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: Modifiers {
                shift: false,
                alt: false,
                ctrl: false,
            },
        }
    }

    pub const fn ctrl(ch: char) -> Self {
        Self {
            code: KeyCode::Char(ch),
            modifiers: Modifiers {
                shift: false,
                alt: false,
                ctrl: true,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    Press(MouseButton),
    Release(MouseButton),
    Move(MouseButton),
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    /// 0-based physical pixel X relative to the terminal window.
    pub x: u32,
    /// 0-based physical pixel Y relative to the terminal window.
    pub y: u32,
    pub modifiers: Modifiers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
}

/// Parse complete terminal events out of `buf`, draining consumed bytes and leaving
/// any incomplete escape sequence or partial UTF-8 sequence in `buf` for the next read.
///
/// When `flush_lone_esc` is true, a trailing lone `0x1b` byte is emitted as `KeyCode::Escape`.
pub fn parse_events(
    buf: &mut Vec<u8>,
    mouse_is_pixels: bool,
    cell_size: CellPixelSize,
    flush_lone_esc: bool,
) -> Vec<TermEvent> {
    let mut events = Vec::new();
    let mut idx = 0;

    while idx < buf.len() {
        let b = buf[idx];
        match b {
            0x1b => {
                if idx + 1 >= buf.len() {
                    if flush_lone_esc {
                        events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Escape)));
                        idx += 1;
                    } else {
                        break;
                    }
                } else {
                    match buf[idx + 1] {
                        b'[' => match parse_csi(&buf[idx..], mouse_is_pixels, cell_size) {
                            CsiParse::Complete(consumed, Some(ev)) => {
                                events.push(ev);
                                idx += consumed;
                            }
                            CsiParse::Complete(consumed, None) => {
                                idx += consumed;
                            }
                            CsiParse::Incomplete => break,
                        },
                        b'O' => {
                            if idx + 2 >= buf.len() {
                                break;
                            }
                            if let Some(ev) = parse_ss3(buf[idx + 2]) {
                                events.push(TermEvent::Key(ev));
                            }
                            idx += 3;
                        }
                        // Alt+<key>
                        next if (0x20..0x7f).contains(&next) => {
                            events.push(TermEvent::Key(KeyEvent::new(
                                KeyCode::Char((next as char).to_ascii_lowercase()),
                                Modifiers {
                                    shift: next.is_ascii_uppercase(),
                                    alt: true,
                                    ctrl: false,
                                },
                            )));
                            idx += 2;
                        }
                        _ => {
                            events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Escape)));
                            idx += 1;
                        }
                    }
                }
            }
            b'\r' | b'\n' => {
                events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Enter)));
                idx += 1;
            }
            b'\t' => {
                events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Tab)));
                idx += 1;
            }
            0x7f | 0x08 => {
                events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Backspace)));
                idx += 1;
            }
            0x01..=0x1a => {
                let ch = (b'a' + (b - 1)) as char;
                events.push(TermEvent::Key(KeyEvent::ctrl(ch)));
                idx += 1;
            }
            0x00 | 0x1c..=0x1f => {
                idx += 1;
            }
            _ => {
                // Decode UTF-8 scalar value.
                let tail = &buf[idx..];
                match std::str::from_utf8(tail) {
                    Ok(s) => {
                        let ch = s.chars().next().expect("non-empty tail");
                        events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Char(ch))));
                        idx += ch.len_utf8();
                    }
                    Err(e) => {
                        let valid = e.valid_up_to();
                        if valid > 0 {
                            let s = std::str::from_utf8(&tail[..valid]).expect("valid utf-8 prefix");
                            let ch = s.chars().next().expect("non-empty prefix");
                            events.push(TermEvent::Key(KeyEvent::plain(KeyCode::Char(ch))));
                            idx += ch.len_utf8();
                        } else if e.error_len().is_none() {
                            // Incomplete multi-byte UTF-8 sequence; wait for more bytes.
                            break;
                        } else {
                            // Skip invalid byte.
                            idx += e.error_len().unwrap_or(1);
                        }
                    }
                }
            }
        }
    }

    if idx > 0 {
        buf.drain(..idx);
    }

    events
}

enum CsiParse {
    Complete(usize, Option<TermEvent>),
    Incomplete,
}

fn parse_ss3(final_byte: u8) -> Option<KeyEvent> {
    let code = match final_byte {
        b'A' => KeyCode::ArrowUp,
        b'B' => KeyCode::ArrowDown,
        b'C' => KeyCode::ArrowRight,
        b'D' => KeyCode::ArrowLeft,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        _ => return None,
    };
    Some(KeyEvent::plain(code))
}

fn parse_csi(slice: &[u8], mouse_is_pixels: bool, cell_size: CellPixelSize) -> CsiParse {
    // slice starts with ESC '['
    let mut end = 2;
    while end < slice.len() {
        let b = slice[end];
        if (0x40..=0x7e).contains(&b) {
            let final_byte = b;
            let params = &slice[2..end];
            let ev = if params.starts_with(b"<") && (final_byte == b'M' || final_byte == b'm') {
                parse_sgr_mouse(&params[1..], final_byte, mouse_is_pixels, cell_size)
                    .map(TermEvent::Mouse)
            } else {
                parse_csi_key(params, final_byte).map(TermEvent::Key)
            };
            return CsiParse::Complete(end + 1, ev);
        }
        end += 1;
    }
    CsiParse::Incomplete
}

fn parse_sgr_mouse(
    params: &[u8],
    final_byte: u8,
    mouse_is_pixels: bool,
    cell_size: CellPixelSize,
) -> Option<MouseEvent> {
    let s = std::str::from_utf8(params).ok()?;
    let mut parts = s.split(';');
    let cb: u32 = parts.next()?.parse().ok()?;
    let cx: u32 = parts.next()?.parse().ok()?;
    let cy: u32 = parts.next()?.parse().ok()?;

    let modifiers = Modifiers {
        shift: (cb & 4) != 0,
        alt: (cb & 8) != 0,
        ctrl: (cb & 16) != 0,
    };

    let (x, y) = if mouse_is_pixels {
        (cx.saturating_sub(1), cy.saturating_sub(1))
    } else {
        let cw = u32::from(cell_size.width);
        let ch = u32::from(cell_size.height);
        (
            cx.saturating_sub(1) * cw + cw / 2,
            cy.saturating_sub(1) * ch + ch / 2,
        )
    };

    let is_motion = (cb & 32) != 0;
    let is_wheel = (cb & 64) != 0;
    let btn_bits = cb & 3;

    let kind = if is_wheel {
        if btn_bits == 0 {
            MouseEventKind::WheelUp
        } else if btn_bits == 1 {
            MouseEventKind::WheelDown
        } else {
            return None;
        }
    } else {
        let button = match btn_bits {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => MouseButton::None,
        };
        if is_motion {
            MouseEventKind::Move(button)
        } else if final_byte == b'm' {
            MouseEventKind::Release(button)
        } else {
            MouseEventKind::Press(button)
        }
    };

    Some(MouseEvent {
        kind,
        x,
        y,
        modifiers,
    })
}

fn parse_csi_key(params: &[u8], final_byte: u8) -> Option<KeyEvent> {
    let s = std::str::from_utf8(params).ok()?;
    let mut parts = s.split(';');
    let first = parts.next().unwrap_or("");
    let mod_param: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1);
    let mods = decode_csi_modifiers(mod_param);

    let code = match final_byte {
        b'A' => KeyCode::ArrowUp,
        b'B' => KeyCode::ArrowDown,
        b'C' => KeyCode::ArrowRight,
        b'D' => KeyCode::ArrowLeft,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'~' => match first {
            "1" | "7" => KeyCode::Home,
            "3" => KeyCode::Delete,
            "4" | "8" => KeyCode::End,
            "5" => KeyCode::PageUp,
            "6" => KeyCode::PageDown,
            _ => return None,
        },
        _ => return None,
    };

    Some(KeyEvent::new(code, mods))
}

fn decode_csi_modifiers(param: u32) -> Modifiers {
    let bits = param.saturating_sub(1);
    Modifiers {
        shift: (bits & 1) != 0,
        alt: (bits & 2) != 0,
        ctrl: (bits & 4) != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell() -> CellPixelSize {
        CellPixelSize {
            width: 10,
            height: 20,
        }
    }

    #[test]
    fn parses_utf8_and_ctrl_chords() {
        let mut buf = b"a\xc3\xa9\x11\x03\x0c\x12".to_vec();
        let evs = parse_events(&mut buf, true, cell(), false);
        assert!(buf.is_empty());
        assert_eq!(
            evs,
            vec![
                TermEvent::Key(KeyEvent::plain(KeyCode::Char('a'))),
                TermEvent::Key(KeyEvent::plain(KeyCode::Char('é'))),
                TermEvent::Key(KeyEvent::ctrl('q')),
                TermEvent::Key(KeyEvent::ctrl('c')),
                TermEvent::Key(KeyEvent::ctrl('l')),
                TermEvent::Key(KeyEvent::ctrl('r')),
            ]
        );
    }

    #[test]
    fn parses_special_keys() {
        let mut buf = b"\r\t\x7f\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F\x1b[3~\x1b[5~\x1b[6~".to_vec();
        let evs = parse_events(&mut buf, true, cell(), false);
        assert!(buf.is_empty());
        let codes: Vec<KeyCode> = evs
            .into_iter()
            .map(|e| match e {
                TermEvent::Key(k) => k.code,
                TermEvent::Mouse(_) => panic!("expected key"),
            })
            .collect();
        assert_eq!(
            codes,
            vec![
                KeyCode::Enter,
                KeyCode::Tab,
                KeyCode::Backspace,
                KeyCode::ArrowUp,
                KeyCode::ArrowDown,
                KeyCode::ArrowRight,
                KeyCode::ArrowLeft,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Delete,
                KeyCode::PageUp,
                KeyCode::PageDown,
            ]
        );
    }

    #[test]
    fn parses_sgr_pixels_press_release_move_wheel() {
        let mut buf = b"\x1b[<0;121;45M\x1b[<0;121;45m\x1b[<35;200;80M\x1b[<64;50;60M\x1b[<65;50;60M".to_vec();
        let evs = parse_events(&mut buf, true, cell(), false);
        assert!(buf.is_empty());
        assert_eq!(
            evs,
            vec![
                TermEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Press(MouseButton::Left),
                    x: 120,
                    y: 44,
                    modifiers: Modifiers::default(),
                }),
                TermEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Release(MouseButton::Left),
                    x: 120,
                    y: 44,
                    modifiers: Modifiers::default(),
                }),
                TermEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Move(MouseButton::None),
                    x: 199,
                    y: 79,
                    modifiers: Modifiers::default(),
                }),
                TermEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::WheelUp,
                    x: 49,
                    y: 59,
                    modifiers: Modifiers::default(),
                }),
                TermEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::WheelDown,
                    x: 49,
                    y: 59,
                    modifiers: Modifiers::default(),
                }),
            ]
        );
    }

    #[test]
    fn converts_sgr_cell_coordinates_to_cell_center_pixels() {
        let mut buf = b"\x1b[<0;1;2M".to_vec();
        let evs = parse_events(&mut buf, false, cell(), false);
        assert_eq!(
            evs,
            vec![TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Press(MouseButton::Left),
                x: 5,
                y: 30,
                modifiers: Modifiers::default(),
            })]
        );
    }

    #[test]
    fn handles_split_csi_and_lone_esc_flush() {
        let mut buf = b"\x1b[<0;10".to_vec();
        assert!(parse_events(&mut buf, true, cell(), false).is_empty());
        assert_eq!(buf, b"\x1b[<0;10");

        buf.extend_from_slice(b";20M");
        let evs = parse_events(&mut buf, true, cell(), false);
        assert_eq!(evs.len(), 1);
        assert!(buf.is_empty());

        let mut esc_buf = b"\x1b".to_vec();
        assert!(parse_events(&mut esc_buf, true, cell(), false).is_empty());
        assert_eq!(
            parse_events(&mut esc_buf, true, cell(), true),
            vec![TermEvent::Key(KeyEvent::plain(KeyCode::Escape))]
        );
    }
}
