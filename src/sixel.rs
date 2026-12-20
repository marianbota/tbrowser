use crate::encoder::{FrameEncoder, SYNC_END, SYNC_START};

const HIST_LEN: usize = 32_768; // 15-bit RGB555

#[derive(Debug, Clone, Copy, Default)]
struct HistBin {
    count: u32,
    sum_r: u64,
    sum_g: u64,
    sum_b: u64,
}

#[derive(Debug, Clone, Copy)]
struct ColorBox {
    start: usize,
    end: usize,
    pixel_count: u32,
    r_min: u8,
    r_max: u8,
    g_min: u8,
    g_max: u8,
    b_min: u8,
    b_max: u8,
}

impl ColorBox {
    fn from_slice(occupied: &[u16], bins: &[HistBin], start: usize, end: usize) -> Self {
        let mut r_min = 31u8;
        let mut r_max = 0u8;
        let mut g_min = 31u8;
        let mut g_max = 0u8;
        let mut b_min = 31u8;
        let mut b_max = 0u8;
        let mut pixel_count = 0u32;

        for &idx in &occupied[start..end] {
            let (r, g, b) = unpack_rgb555(idx);
            r_min = r_min.min(r);
            r_max = r_max.max(r);
            g_min = g_min.min(g);
            g_max = g_max.max(g);
            b_min = b_min.min(b);
            b_max = b_max.max(b);
            pixel_count = pixel_count.saturating_add(bins[idx as usize].count);
        }

        Self {
            start,
            end,
            pixel_count,
            r_min,
            r_max,
            g_min,
            g_max,
            b_min,
            b_max,
        }
    }

    fn is_splittable(&self) -> bool {
        self.end - self.start > 1
    }

    fn split_score(&self) -> u64 {
        let rr = u64::from(self.r_max - self.r_min) * 3;
        let gr = u64::from(self.g_max - self.g_min) * 4;
        let br = u64::from(self.b_max - self.b_min) * 2;
        let max_range = rr.max(gr).max(br);
        max_range * u64::from(self.pixel_count).isqrt().max(1)
    }

    fn split_axis(&self) -> u8 {
        let r_raw = self.r_max - self.r_min;
        let g_raw = self.g_max - self.g_min;
        let b_raw = self.b_max - self.b_min;

        let rr = u16::from(r_raw) * 3;
        let gr = u16::from(g_raw) * 4;
        let br = u16::from(b_raw) * 2;

        if gr >= rr && gr >= br {
            if gr > rr && gr > br {
                1
            } else if g_raw >= r_raw && g_raw >= b_raw {
                1
            } else if r_raw >= b_raw {
                0
            } else {
                2
            }
        } else if rr >= br {
            if rr > br || r_raw >= b_raw {
                0
            } else {
                2
            }
        } else {
            2
        }
    }
}

#[derive(Debug, Default)]
struct RleWriter {
    ch: u8,
    count: usize,
}

impl RleWriter {
    #[inline]
    fn push(&mut self, ch: u8, n: usize, out: &mut Vec<u8>) {
        if n == 0 {
            return;
        }
        if self.count == 0 {
            self.ch = ch;
            self.count = n;
        } else if self.ch == ch {
            self.count += n;
        } else {
            self.flush(out);
            self.ch = ch;
            self.count = n;
        }
    }

    #[inline]
    fn flush(&mut self, out: &mut Vec<u8>) {
        match self.count {
            0 => {}
            1..=3 => {
                for _ in 0..self.count {
                    out.push(self.ch);
                }
            }
            n => {
                out.push(b'!');
                push_usize(out, n);
                out.push(self.ch);
            }
        }
        self.count = 0;
    }
}

/// Pure-Rust Sixel encoder with reusable RGB555 histogram + median-cut quantizer
/// and sparse per-band RLE emission.
#[derive(Debug)]
pub struct SixelEncoder {
    max_colors: u16,
    bins: Vec<HistBin>,
    occupied: Vec<u16>,
    lut: Vec<u8>,
    color_runs: Vec<Vec<(u32, u8)>>,
    used_colors: Vec<u8>,
}

impl SixelEncoder {
    pub fn new(max_colors: u16) -> Self {
        Self {
            max_colors: max_colors.clamp(2, 256),
            bins: vec![HistBin::default(); HIST_LEN],
            occupied: Vec::with_capacity(4096),
            lut: vec![0u8; HIST_LEN],
            color_runs: (0..256).map(|_| Vec::new()).collect(),
            used_colors: Vec::with_capacity(256),
        }
    }

    pub fn max_colors(&self) -> u16 {
        self.max_colors
    }

    fn quantize(&mut self, pixels: &[u8]) -> Vec<(u8, u8, u8)> {
        // 1. Populate RGB555 histogram.
        for chunk in pixels.chunks_exact(4) {
            let r = chunk[0];
            let g = chunk[1];
            let b = chunk[2];
            let idx = rgb555(r, g, b);
            let bin = &mut self.bins[idx];
            if bin.count == 0 {
                self.occupied.push(idx as u16);
            }
            bin.count = bin.count.saturating_add(1);
            bin.sum_r += u64::from(r);
            bin.sum_g += u64::from(g);
            bin.sum_b += u64::from(b);
        }

        if self.occupied.is_empty() {
            return Vec::new();
        }

        // 2. Median cut across occupied RGB555 bins.
        let target_boxes = self.max_colors as usize;
        let mut boxes = Vec::with_capacity(target_boxes);
        boxes.push(ColorBox::from_slice(
            &self.occupied,
            &self.bins,
            0,
            self.occupied.len(),
        ));

        while boxes.len() < target_boxes {
            let mut best_idx: Option<usize> = None;
            let mut best_score = 0u64;

            for (i, b) in boxes.iter().enumerate() {
                if !b.is_splittable() {
                    continue;
                }
                let score = b.split_score();
                if best_idx.is_none() || score > best_score {
                    best_idx = Some(i);
                    best_score = score;
                }
            }

            let Some(box_idx) = best_idx else {
                break;
            };
            let b = boxes[box_idx];
            let axis = b.split_axis();
            let slice = &mut self.occupied[b.start..b.end];
            slice.sort_unstable_by_key(|&idx| channel_5bit(idx, axis));

            let half = u64::from(b.pixel_count) / 2;
            let mut acc = 0u64;
            let mut split_at = b.start + 1;
            for (offset, &idx) in self.occupied[b.start..b.end].iter().enumerate() {
                acc += u64::from(self.bins[idx as usize].count);
                if acc >= half {
                    split_at = (b.start + offset + 1).clamp(b.start + 1, b.end - 1);
                    break;
                }
            }

            let left = ColorBox::from_slice(&self.occupied, &self.bins, b.start, split_at);
            let right = ColorBox::from_slice(&self.occupied, &self.bins, split_at, b.end);
            boxes[box_idx] = left;
            boxes.push(right);
        }

        // 3. Compute rounded Sixel percentage colors, deduplicate, and fill LUT.
        let mut palette: Vec<(u8, u8, u8)> = Vec::with_capacity(boxes.len());
        for b in &boxes {
            let mut count = 0u64;
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            for &idx in &self.occupied[b.start..b.end] {
                let bin = &self.bins[idx as usize];
                count += u64::from(bin.count);
                sum_r += bin.sum_r;
                sum_g += bin.sum_g;
                sum_b += bin.sum_b;
            }
            let r8 = ((sum_r + count / 2) / count).min(255) as u8;
            let g8 = ((sum_g + count / 2) / count).min(255) as u8;
            let b8 = ((sum_b + count / 2) / count).min(255) as u8;
            let pct = (to_sixel_pct(r8), to_sixel_pct(g8), to_sixel_pct(b8));

            let palette_id = match palette.iter().position(|&c| c == pct) {
                Some(pos) => pos as u8,
                None => {
                    let pos = palette.len() as u8;
                    palette.push(pct);
                    pos
                }
            };

            for &idx in &self.occupied[b.start..b.end] {
                self.lut[idx as usize] = palette_id;
            }
        }

        // 4. Reset only touched histogram bins.
        for &idx in &self.occupied {
            self.bins[idx as usize] = HistBin::default();
        }
        self.occupied.clear();

        palette
    }
}

impl FrameEncoder for SixelEncoder {
    fn encode_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        viewport_row_1based: u16,
    ) -> String {
        let Some(pixel_count) = (width as usize).checked_mul(height as usize) else {
            return String::new();
        };
        let Some(byte_len) = pixel_count.checked_mul(4) else {
            return String::new();
        };
        if width == 0 || height == 0 || rgba.len() < byte_len {
            return String::new();
        }
        let pixels = &rgba[..byte_len];
        let palette = self.quantize(pixels);

        let mut out = Vec::with_capacity(pixel_count / 4 + 256);
        out.extend_from_slice(SYNC_START.as_bytes());
        out.extend_from_slice(b"\x1b[");
        push_u32(&mut out, u32::from(viewport_row_1based));
        out.extend_from_slice(b";1H");
        // P1=0 (default aspect ratio), P2=1 (transparent background for unset pixels), q=sixel
        out.extend_from_slice(b"\x1bP0;1q\"1;1;");
        push_u32(&mut out, width);
        out.push(b';');
        push_u32(&mut out, height);

        for (i, &(r, g, b)) in palette.iter().enumerate() {
            out.push(b'#');
            push_usize(&mut out, i);
            out.extend_from_slice(b";2;");
            push_u32(&mut out, u32::from(r));
            out.push(b';');
            push_u32(&mut out, u32::from(g));
            out.push(b';');
            push_u32(&mut out, u32::from(b));
        }

        let w = width as usize;
        let stride = w * 4;
        let mut rle = RleWriter::default();

        let mut y = 0u32;
        while y < height {
            let band_rows = (height - y).min(6) as usize;
            let band_base = (y as usize) * stride;

            for x in 0..w {
                let mut col_colors = [0u8; 6];
                let mut col_masks = [0u8; 6];
                let mut col_len = 0usize;

                let col_off = band_base + x * 4;
                for row in 0..band_rows {
                    let off = col_off + row * stride;
                    let idx = rgb555(pixels[off], pixels[off + 1], pixels[off + 2]);
                    let color = self.lut[idx];
                    let bit = 1u8 << row;

                    let mut found = false;
                    for k in 0..col_len {
                        if col_colors[k] == color {
                            col_masks[k] |= bit;
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        col_colors[col_len] = color;
                        col_masks[col_len] = bit;
                        col_len += 1;
                    }
                }

                for k in 0..col_len {
                    let color = col_colors[k];
                    let runs = &mut self.color_runs[color as usize];
                    if runs.is_empty() {
                        self.used_colors.push(color);
                    }
                    runs.push((x as u32, col_masks[k]));
                }
            }

            for (ci, &color) in self.used_colors.iter().enumerate() {
                if ci > 0 {
                    out.push(b'$');
                }
                out.push(b'#');
                push_u32(&mut out, u32::from(color));

                let mut cur_x = 0u32;
                let runs = &mut self.color_runs[color as usize];
                for &(x, mask) in runs.iter() {
                    if x > cur_x {
                        rle.push(b'?', (x - cur_x) as usize, &mut out);
                    }
                    rle.push(mask + 63, 1, &mut out);
                    cur_x = x + 1;
                }
                rle.flush(&mut out);
                runs.clear();
            }
            self.used_colors.clear();

            if y + 6 < height {
                out.push(b'-');
            }
            y += 6;
        }

        out.extend_from_slice(b"\x1b\\");
        out.extend_from_slice(SYNC_END.as_bytes());

        String::from_utf8(out).expect("sixel output is valid ASCII")
    }

    fn clear_sequence(&mut self) -> String {
        format!("{SYNC_START}\x1b[2J\x1b[H{SYNC_END}")
    }
}

#[inline]
fn rgb555(r: u8, g: u8, b: u8) -> usize {
    ((usize::from(r >> 3)) << 10) | ((usize::from(g >> 3)) << 5) | usize::from(b >> 3)
}

#[inline]
fn unpack_rgb555(idx: u16) -> (u8, u8, u8) {
    let r = ((idx >> 10) & 0x1f) as u8;
    let g = ((idx >> 5) & 0x1f) as u8;
    let b = (idx & 0x1f) as u8;
    (r, g, b)
}

#[inline]
fn channel_5bit(idx: u16, axis: u8) -> u8 {
    match axis {
        0 => ((idx >> 10) & 0x1f) as u8,
        1 => ((idx >> 5) & 0x1f) as u8,
        _ => (idx & 0x1f) as u8,
    }
}

#[inline]
fn to_sixel_pct(v: u8) -> u8 {
    ((u16::from(v) * 100 + 127) / 255) as u8
}

#[inline]
fn push_u32(out: &mut Vec<u8>, n: u32) {
    push_usize(out, n as usize);
}

#[inline]
fn push_usize(out: &mut Vec<u8>, mut n: usize) {
    if n == 0 {
        out.push(b'0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out.extend_from_slice(&buf[i..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pct_to_u8(p: u8) -> u8 {
        ((u16::from(p) * 255 + 50) / 100) as u8
    }

    fn parse_num(bytes: &[u8], pos: &mut usize) -> usize {
        let mut val = 0usize;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            val = val * 10 + usize::from(bytes[*pos] - b'0');
            *pos += 1;
        }
        val
    }

    /// Minimal Sixel decoder for round-trip verification in tests.
    fn decode_sixel_to_rgb(seq: &str) -> (u32, u32, usize, Vec<[u8; 3]>) {
        let dcs_start = seq.find("\x1bP0;1q").expect("DCS introducer");
        let st_pos = seq[dcs_start..].find("\x1b\\").expect("ST terminator") + dcs_start;
        let body = &seq[dcs_start + "\x1bP0;1q".len()..st_pos].as_bytes();

        let mut pos = 0usize;
        assert_eq!(body[pos], b'"', "expected raster attributes");
        pos += 1;
        let _pan = parse_num(body, &mut pos);
        assert_eq!(body[pos], b';');
        pos += 1;
        let _pad = parse_num(body, &mut pos);
        assert_eq!(body[pos], b';');
        pos += 1;
        let width = parse_num(body, &mut pos) as u32;
        assert_eq!(body[pos], b';');
        pos += 1;
        let height = parse_num(body, &mut pos) as u32;

        let mut palette: std::collections::HashMap<usize, [u8; 3]> =
            std::collections::HashMap::new();
        let mut img = vec![[0u8, 0u8, 0u8]; (width * height) as usize];
        let mut active_color = 0usize;
        let mut x = 0u32;
        let mut band_y = 0u32;
        let mut repeat = 1usize;

        while pos < body.len() {
            match body[pos] {
                b'#' => {
                    pos += 1;
                    let idx = parse_num(body, &mut pos);
                    if pos < body.len() && body[pos] == b';' {
                        pos += 1;
                        let mode = parse_num(body, &mut pos);
                        assert_eq!(mode, 2, "expected RGB color mode");
                        assert_eq!(body[pos], b';');
                        pos += 1;
                        let r = parse_num(body, &mut pos) as u8;
                        assert_eq!(body[pos], b';');
                        pos += 1;
                        let g = parse_num(body, &mut pos) as u8;
                        assert_eq!(body[pos], b';');
                        pos += 1;
                        let b = parse_num(body, &mut pos) as u8;
                        palette.insert(idx, [pct_to_u8(r), pct_to_u8(g), pct_to_u8(b)]);
                    } else {
                        active_color = idx;
                    }
                }
                b'!' => {
                    pos += 1;
                    repeat = parse_num(body, &mut pos);
                }
                b'$' => {
                    x = 0;
                    pos += 1;
                }
                b'-' => {
                    x = 0;
                    band_y += 6;
                    pos += 1;
                }
                c @ 63..=126 => {
                    let bits = c - 63;
                    let rgb = palette.get(&active_color).copied().unwrap_or([0, 0, 0]);
                    for _ in 0..repeat {
                        if x < width {
                            for bit in 0..6u32 {
                                if (bits & (1 << bit)) != 0 {
                                    let py = band_y + bit;
                                    if py < height {
                                        img[(py * width + x) as usize] = rgb;
                                    }
                                }
                            }
                        }
                        x += 1;
                    }
                    repeat = 1;
                    pos += 1;
                }
                other => panic!("unexpected sixel byte {other:?} at {pos}"),
            }
        }

        (width, height, palette.len(), img)
    }

    #[test]
    fn framing_and_clear_sequence() {
        let rgba = [0x33, 0x66, 0xcc, 0xff].repeat(4);
        let mut enc = SixelEncoder::new(256);
        let seq = enc.encode_rgba(&rgba, 2, 2, 3);
        assert!(seq.starts_with("\x1b[?2026h\x1b[3;1H\x1bP0;1q\"1;1;2;2#0;2;"));
        assert!(seq.ends_with("\x1b\\\x1b[?2026l"));
        assert_eq!(enc.clear_sequence(), "\x1b[?2026h\x1b[2J\x1b[H\x1b[?2026l");
    }

    #[test]
    fn solid_color_uses_single_palette_entry_and_rle() {
        let width = 40u32;
        let height = 6u32;
        let rgba = [0x22, 0x44, 0x88, 0xff].repeat((width * height) as usize);
        let mut enc = SixelEncoder::new(256);
        let seq = enc.encode_rgba(&rgba, width, height, 1);

        assert!(seq.contains("!40~"), "expected RLE '!40~' in {seq}");
        assert!(
            !seq.ends_with("-\x1b\\\x1b[?2026l"),
            "must not emit trailing '-' after final band"
        );

        let (dw, dh, pcount, img) = decode_sixel_to_rgb(&seq);
        assert_eq!((dw, dh, pcount), (width, height, 1));
        let expected = [
            pct_to_u8(to_sixel_pct(0x22)),
            pct_to_u8(to_sixel_pct(0x44)),
            pct_to_u8(to_sixel_pct(0x88)),
        ];
        assert!(img.iter().all(|&px| px == expected));
    }

    #[test]
    fn multi_color_non_multiple_of_six_round_trips_exactly() {
        let colors: [[u8; 3]; 4] = [
            [0xff, 0x00, 0x00],
            [0x00, 0xff, 0x00],
            [0x00, 0x00, 0xff],
            [0xff, 0xff, 0x00],
        ];
        let mut enc = SixelEncoder::new(16);

        for (w, h) in [(17u32, 13u32), (5u32, 1u32), (8u32, 7u32)] {
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let c = colors[((x as usize) + (y as usize) * 3) % colors.len()];
                    rgba.extend_from_slice(&[c[0], c[1], c[2], 0xff]);
                }
            }

            let seq = enc.encode_rgba(&rgba, w, h, 1);
            assert!(
                !seq.ends_with("-\x1b\\\x1b[?2026l"),
                "must not emit trailing '-' for {w}x{h}"
            );

            let (dw, dh, pcount, img) = decode_sixel_to_rgb(&seq);
            assert_eq!((dw, dh), (w, h));
            assert_eq!(pcount, 4);
            for y in 0..h {
                for x in 0..w {
                    let c = colors[((x as usize) + (y as usize) * 3) % colors.len()];
                    let expected = [
                        pct_to_u8(to_sixel_pct(c[0])),
                        pct_to_u8(to_sixel_pct(c[1])),
                        pct_to_u8(to_sixel_pct(c[2])),
                    ];
                    assert_eq!(img[(y * w + x) as usize], expected, "mismatch at ({x},{y}) for {w}x{h}");
                }
            }
        }
    }

    #[test]
    fn high_color_gradient_respects_max_colors_and_preserves_fidelity() {
        let w = 64u32;
        let h = 32u32; // 2048 distinct pixels
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.push((x * 4) as u8);
                rgba.push((y * 8) as u8);
                rgba.push((((x + y) * 2) & 0xff) as u8);
                rgba.push(0xff);
            }
        }

        for (max_c, max_mae) in [(16u16, 40.0f64), (256u16, 12.0f64)] {
            let mut enc = SixelEncoder::new(max_c);
            let seq = enc.encode_rgba(&rgba, w, h, 1);
            let (dw, dh, pcount, img) = decode_sixel_to_rgb(&seq);
            assert_eq!((dw, dh), (w, h));
            assert!(
                pcount <= max_c as usize,
                "palette count {pcount} exceeded max {max_c}"
            );

            let mut total_err = 0u64;
            for i in 0..(w * h) as usize {
                let src = &rgba[i * 4..i * 4 + 3];
                let dst = img[i];
                total_err += (i32::from(src[0]) - i32::from(dst[0])).unsigned_abs() as u64;
                total_err += (i32::from(src[1]) - i32::from(dst[1])).unsigned_abs() as u64;
                total_err += (i32::from(src[2]) - i32::from(dst[2])).unsigned_abs() as u64;
            }
            let mae = total_err as f64 / (f64::from(w * h) * 3.0);
            assert!(
                mae < max_mae,
                "MAE {mae:.2} too high for max_colors={max_c}"
            );
        }
    }

    #[test]
    fn empty_or_short_input_does_not_panic() {
        let mut enc = SixelEncoder::new(256);
        assert_eq!(enc.encode_rgba(&[], 0, 0, 1), "");
        assert_eq!(enc.encode_rgba(&[], 10, 10, 1), "");
        assert_eq!(enc.encode_rgba(&[0, 0, 0], 1, 1, 1), "");
    }
}
