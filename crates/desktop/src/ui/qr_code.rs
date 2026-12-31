//! Pure-Rust, zero-dependency ISO/IEC 18004 QR Code encoder (Versions 1–10, EC Level L,
//! Byte mode, up to 271 UTF-8 bytes) and native GPUI matrix renderer.

use gpui_kit::{IntoElement, ParentElement as _, Styled as _, div, px};

/// Square boolean QR matrix (`true` = dark module, `false` = light module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: usize,
    pub size: usize,
    modules: Vec<bool>,
}

impl QrMatrix {
    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

#[derive(Clone, Copy)]
struct VersionSpec {
    version: usize,
    total_data_codewords: usize,
    ec_per_block: usize,
    group1_blocks: usize,
    group1_data: usize,
    group2_blocks: usize,
    group2_data: usize,
    alignment: &'static [usize],
}

// ISO/IEC 18004 Table 9 (EC Level L) & Annex E alignment centers for Versions 1..=10.
const SPECS_L: [VersionSpec; 10] = [
    VersionSpec { version: 1, total_data_codewords: 19, ec_per_block: 7, group1_blocks: 1, group1_data: 19, group2_blocks: 0, group2_data: 0, alignment: &[] },
    VersionSpec { version: 2, total_data_codewords: 34, ec_per_block: 10, group1_blocks: 1, group1_data: 34, group2_blocks: 0, group2_data: 0, alignment: &[6, 18] },
    VersionSpec { version: 3, total_data_codewords: 55, ec_per_block: 15, group1_blocks: 1, group1_data: 55, group2_blocks: 0, group2_data: 0, alignment: &[6, 22] },
    VersionSpec { version: 4, total_data_codewords: 80, ec_per_block: 20, group1_blocks: 1, group1_data: 80, group2_blocks: 0, group2_data: 0, alignment: &[6, 26] },
    VersionSpec { version: 5, total_data_codewords: 108, ec_per_block: 26, group1_blocks: 1, group1_data: 108, group2_blocks: 0, group2_data: 0, alignment: &[6, 30] },
    VersionSpec { version: 6, total_data_codewords: 136, ec_per_block: 18, group1_blocks: 2, group1_data: 68, group2_blocks: 0, group2_data: 0, alignment: &[6, 34] },
    VersionSpec { version: 7, total_data_codewords: 156, ec_per_block: 20, group1_blocks: 2, group1_data: 78, group2_blocks: 0, group2_data: 0, alignment: &[6, 22, 38] },
    VersionSpec { version: 8, total_data_codewords: 194, ec_per_block: 24, group1_blocks: 2, group1_data: 97, group2_blocks: 0, group2_data: 0, alignment: &[6, 24, 42] },
    VersionSpec { version: 9, total_data_codewords: 232, ec_per_block: 30, group1_blocks: 2, group1_data: 116, group2_blocks: 0, group2_data: 0, alignment: &[6, 26, 46] },
    VersionSpec { version: 10, total_data_codewords: 274, ec_per_block: 18, group1_blocks: 2, group1_data: 68, group2_blocks: 2, group2_data: 69, alignment: &[6, 28, 50] },
];

/// Encodes `payload` into a scannable ISO/IEC 18004 QR Code (EC Level L, Byte mode).
/// Returns `None` if `payload` exceeds 271 bytes.
#[must_use]
pub fn encode_qr_code(payload: &str) -> Option<QrMatrix> {
    let data = payload.as_bytes();
    let spec = SPECS_L.iter().copied().find(|s| {
        let count_bits = if s.version <= 9 { 8 } else { 16 };
        let header_bits = 4 + count_bits;
        header_bits + data.len() * 8 <= s.total_data_codewords * 8
    })?;

    let codewords = build_final_codewords(data, spec);
    let size = 17 + 4 * spec.version;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    place_function_patterns(spec, size, &mut base, &mut is_func);
    place_data_bits(&codewords, size, &is_func, &mut base);

    let mut best_mask = 0usize;
    let mut best_penalty = usize::MAX;
    let mut best_modules = Vec::new();
    for mask in 0..8 {
        let mut candidate = base.clone();
        apply_mask(mask, size, &is_func, &mut candidate);
        draw_format_bits(mask, size, &mut candidate);
        if spec.version >= 7 {
            draw_version_bits(spec.version, size, &mut candidate);
        }
        let penalty = compute_penalty(&candidate, size);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;

    Some(QrMatrix {
        version: spec.version,
        size,
        modules: best_modules,
    })
}

fn push_bits(bits: &mut Vec<bool>, val: u32, len: usize) {
    for i in (0..len).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn build_final_codewords(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let mut bits = Vec::with_capacity(spec.total_data_codewords * 8);
    // Mode indicator: Byte mode = 0100.
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    let cap_bits = spec.total_data_codewords * 8;
    let term = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut data_bytes = Vec::with_capacity(spec.total_data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        data_bytes.push(byte);
    }
    let mut pad_idx = 0usize;
    while data_bytes.len() < spec.total_data_codewords {
        data_bytes.push(if pad_idx.is_multiple_of(2) { 0xEC } else { 0x11 });
        pad_idx += 1;
    }

    let generator = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.group1_blocks + spec.group2_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.group1_blocks + spec.group2_blocks);
    let mut offset = 0usize;
    for _ in 0..spec.group1_blocks {
        let blk = &data_bytes[offset..offset + spec.group1_data];
        offset += spec.group1_data;
        ec_blocks.push(rs_remainder(blk, &generator));
        data_blocks.push(blk);
    }
    for _ in 0..spec.group2_blocks {
        let blk = &data_bytes[offset..offset + spec.group2_data];
        offset += spec.group2_data;
        ec_blocks.push(rs_remainder(blk, &generator));
        data_blocks.push(blk);
    }

    let max_data_len = spec.group1_data.max(spec.group2_data);
    let mut out = Vec::with_capacity(
        spec.total_data_codewords + (spec.group1_blocks + spec.group2_blocks) * spec.ec_per_block,
    );
    for i in 0..max_data_len {
        for blk in &data_blocks {
            if i < blk.len() {
                out.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            out.push(ec[i]);
        }
    }
    out
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let carry = (a & 0x80) != 0;
        a <<= 1;
        if carry {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], generator: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; generator.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        *rem.last_mut().expect("non-empty generator") = 0;
        for (r, &g) in rem.iter_mut().zip(generator.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn set_func(modules: &mut [bool], is_func: &mut [bool], size: usize, x: usize, y: usize, dark: bool) {
    let idx = y * size + x;
    modules[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder(modules: &mut [bool], is_func: &mut [bool], size: usize, ox: isize, oy: isize) {
    for dy in -1..=7 {
        for dx in -1..=7 {
            let x = ox + dx;
            let y = oy + dy;
            if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                continue;
            }
            let dark = (0..=6).contains(&dx)
                && (0..=6).contains(&dy)
                && (dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
            set_func(modules, is_func, size, x as usize, y as usize, dark);
        }
    }
}

fn draw_alignment(modules: &mut [bool], is_func: &mut [bool], size: usize, cx: usize, cy: usize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            set_func(
                modules,
                is_func,
                size,
                (cx as isize + dx) as usize,
                (cy as isize + dy) as usize,
                dark,
            );
        }
    }
}

fn place_function_patterns(spec: VersionSpec, size: usize, modules: &mut [bool], is_func: &mut [bool]) {
    // Timing patterns.
    for i in 0..size {
        set_func(modules, is_func, size, 6, i, i.is_multiple_of(2));
        set_func(modules, is_func, size, i, 6, i.is_multiple_of(2));
    }
    // Finder patterns + separators.
    draw_finder(modules, is_func, size, 0, 0);
    draw_finder(modules, is_func, size, (size - 7) as isize, 0);
    draw_finder(modules, is_func, size, 0, (size - 7) as isize);

    // Alignment patterns.
    let centers = spec.alignment;
    for (i, &cy) in centers.iter().enumerate() {
        for (j, &cx) in centers.iter().enumerate() {
            let overlaps_finder = (i == 0 && j == 0)
                || (i == 0 && j == centers.len() - 1)
                || (i == centers.len() - 1 && j == 0);
            if !overlaps_finder {
                draw_alignment(modules, is_func, size, cx, cy);
            }
        }
    }

    // Reserve format info strips + dark module.
    for i in 0..9 {
        if i != 6 {
            set_func(modules, is_func, size, 8, i, false);
            set_func(modules, is_func, size, i, 8, false);
        }
    }
    for i in 0..8 {
        set_func(modules, is_func, size, size - 1 - i, 8, false);
        set_func(modules, is_func, size, 8, size - 1 - i, false);
    }
    set_func(modules, is_func, size, 8, size - 8, true);

    // Reserve version info blocks for V7+.
    if spec.version >= 7 {
        for i in 0..6 {
            for j in 0..3 {
                set_func(modules, is_func, size, size - 11 + j, i, false);
                set_func(modules, is_func, size, i, size - 11 + j, false);
            }
        }
    }
}

fn place_data_bits(codewords: &[u8], size: usize, is_func: &[bool], modules: &mut [bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size as isize) - 1;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(mask: usize, size: usize, is_func: &[bool], modules: &mut [bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (x + y).is_multiple_of(3),
                4 => (y / 2 + x / 3).is_multiple_of(2),
                5 => (x * y).is_multiple_of(2) && (x * y).is_multiple_of(3),
                6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
                _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn draw_format_bits(mask: usize, size: usize, modules: &mut [bool]) {
    // EC Level L = 0b01.
    let data = (0b01u32 << 3) | (mask as u32);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    for i in 0..6 {
        modules[i * size + 8] = ((bits >> i) & 1) != 0;
    }
    modules[7 * size + 8] = ((bits >> 6) & 1) != 0;
    modules[8 * size + 8] = ((bits >> 7) & 1) != 0;
    modules[8 * size + 7] = ((bits >> 8) & 1) != 0;
    for i in 9..15 {
        modules[8 * size + (14 - i)] = ((bits >> i) & 1) != 0;
    }

    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = ((bits >> i) & 1) != 0;
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = ((bits >> i) & 1) != 0;
    }
    modules[(size - 8) * size + 8] = true;
}

fn draw_version_bits(version: usize, size: usize, modules: &mut [bool]) {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        modules[b * size + a] = dark;
        modules[a * size + b] = dark;
    }
}

fn compute_penalty(modules: &[bool], size: usize) -> usize {
    let mut penalty = 0usize;
    // Rule 1: adjacent modules in row/col of same color.
    for y in 0..size {
        let mut run_color = modules[y * size];
        let mut run_len = 1usize;
        for x in 1..size {
            let c = modules[y * size + x];
            if c == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    penalty += 3 + (run_len - 5);
                }
                run_color = c;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            penalty += 3 + (run_len - 5);
        }
    }
    for x in 0..size {
        let mut run_color = modules[x];
        let mut run_len = 1usize;
        for y in 1..size {
            let c = modules[y * size + x];
            if c == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    penalty += 3 + (run_len - 5);
                }
                run_color = c;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            penalty += 3 + (run_len - 5);
        }
    }
    // Rule 2: 2x2 blocks of same color.
    for y in 0..(size - 1) {
        for x in 0..(size - 1) {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                penalty += 3;
            }
        }
    }
    penalty
}

/// Renders a [`QrMatrix`] as a crisp high-contrast native GPUI element with standard white quiet zone.
pub fn render_qr_code(
    matrix: &QrMatrix,
    target_size_px: f32,
    palette: &crate::theme::DesktopPalette,
) -> impl IntoElement {
    let module_px = (target_size_px / (matrix.size as f32 + 8.0)).clamp(2.0, 6.0);
    let quiet_px = module_px * 4.0;
    let dark_color = gpui_kit::black();
    let light_color = gpui_kit::white();

    let mut rows = Vec::with_capacity(matrix.size);
    for y in 0..matrix.size {
        let mut row = div().flex().flex_row();
        // Run-length coalesce contiguous horizontal modules to keep GPUI element tree lightweight.
        let mut x = 0usize;
        while x < matrix.size {
            let dark = matrix.get(x, y);
            let start = x;
            while x < matrix.size && matrix.get(x, y) == dark {
                x += 1;
            }
            let run_w = (x - start) as f32 * module_px;
            row = row.child(
                div()
                    .w(px(run_w))
                    .h(px(module_px))
                    .bg(if dark { dark_color } else { light_color }),
            );
        }
        rows.push(row);
    }

    div()
        .p(px(quiet_px))
        .rounded_lg()
        .bg(light_color)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .flex_shrink_0()
        .children(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_relay_pairing_url_into_valid_qr_matrix() {
        let url = "https://relay.example.com/#v=2&h=host-0123456789abcdef&p=pair-a1b2c3d4e5f6&bs=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let qr = encode_qr_code(url).expect("encode relay pairing url");
        assert!(qr.version >= 6 && qr.version <= 10);
        assert_eq!(qr.size, 17 + 4 * qr.version);
        // Verify top-left, top-right, bottom-left 7x7 finder outer corners are dark.
        assert!(qr.get(0, 0));
        assert!(qr.get(6, 0));
        assert!(qr.get(0, 6));
        assert!(qr.get(3, 3));
        assert!(qr.get(qr.size - 1, 0));
        assert!(qr.get(0, qr.size - 1));
        // Dark module invariant at (8, size - 8).
        assert!(qr.get(8, qr.size - 8));
    }

    #[test]
    fn encodes_short_local_url_as_version_2_or_3() {
        let qr = encode_qr_code("http://127.0.0.1:8788/?pair=pair-123456789abc").unwrap();
        assert!(qr.version <= 3);
    }
}
