//! Packed device-independent bitmaps (`CF_DIB` / `CF_DIBV5`): validation, the offset of
//! the pixels, and the V5 -> classic header conversion. Pure functions, no Win32 calls.

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
/// Larger images are not believable clipboard content (and would not fit the size cap).
const MAX_SIDE: i64 = 65_535;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DibInfo {
    pub width: i32,
    /// Absolute height (the sign in the header only says top-down or bottom-up).
    pub height: i32,
    /// `biSize`: 40 for `BITMAPINFOHEADER`, 108/124 for V4/V5.
    pub header_size: usize,
    /// Where the pixel rows start, counted from the start of the header.
    pub bits_offset: usize,
    pub bits_len: usize,
    pub compression: u32,
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(d: &[u8], at: usize) -> Option<i32> {
    u32_at(d, at).map(|v| v as i32)
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

/// Checks that `d` is an uncompressed packed DIB whose pixels are all inside the buffer.
/// JPEG/PNG-compressed, RLE and core (12-byte header) bitmaps are rejected: GDI cannot
/// stretch the first ones onto a screen DC and nobody puts the others on the clipboard.
pub fn parse(d: &[u8]) -> Option<DibInfo> {
    let header_size = u32_at(d, 0)? as usize;
    if ![40, 52, 56, 108, 124].contains(&header_size) || d.len() < header_size {
        return None;
    }
    let width = i32_at(d, 4)?;
    let height = i32_at(d, 8)?;
    let planes = u16_at(d, 12)?;
    let bpp = u16_at(d, 14)? as i64;
    let compression = u32_at(d, 16)?;
    let clr_used = u32_at(d, 32)? as i64;
    let abs_h = (height as i64).abs();
    if planes != 1 || width <= 0 || width as i64 > MAX_SIDE || abs_h == 0 || abs_h > MAX_SIDE {
        return None;
    }
    match (compression, bpp) {
        (BI_RGB, 1 | 4 | 8 | 16 | 24 | 32) | (BI_BITFIELDS, 16 | 32) => {}
        _ => return None,
    }
    // A classic header with bit fields is followed by the three colour masks.
    let masks = if header_size == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let colors = if clr_used > 0 {
        clr_used.min(1 << 16)
    } else if bpp <= 8 {
        1 << bpp
    } else {
        0
    };
    let stride = (width as i64 * bpp + 31) / 32 * 4;
    let bits_len = stride * abs_h;
    let bits_offset = header_size as i64 + masks + colors * 4;
    if bits_offset + bits_len > d.len() as i64 {
        return None;
    }
    Some(DibInfo {
        width,
        height: abs_h as i32,
        header_size,
        bits_offset: bits_offset as usize,
        bits_len: bits_len as usize,
        compression,
    })
}

/// The same picture with a classic 40-byte `BITMAPINFOHEADER` (what `CF_DIB` readers
/// expect): the V4/V5 colour masks move after the header, colour space and profile go.
pub fn to_classic(d: &[u8]) -> Option<Vec<u8>> {
    let info = parse(d)?;
    let end = info.bits_offset + info.bits_len;
    if info.header_size == 40 {
        return Some(d[..end].to_vec());
    }
    let mut out = Vec::with_capacity(end);
    out.extend_from_slice(&d[..40]);
    out[..4].copy_from_slice(&40u32.to_le_bytes());
    if info.compression == BI_BITFIELDS {
        // bV5RedMask, bV5GreenMask, bV5BlueMask (also in the 52/56-byte headers).
        out.extend_from_slice(d.get(40..52)?);
    }
    out.extend_from_slice(&d[info.header_size..end]);
    Some(out)
}

/// `w`×`h` scaled to fit inside `max_w`×`max_h`, keeping the proportions and never
/// enlarging; at least 1×1.
pub fn fit(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    if w <= 0 || h <= 0 || max_w <= 0 || max_h <= 0 {
        return (1, 1);
    }
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (
        ((w as f64 * k).round() as i32).max(1),
        ((h as f64 * k).round() as i32).max(1),
    )
}

/// A packed DIB for tests: `w`×`h`, 24 bits per pixel, bottom-up, grey pixels.
#[cfg(test)]
pub fn sample(w: i32, h: i32) -> Vec<u8> {
    let stride = ((w * 24 + 31) / 32 * 4) as usize;
    let mut d = vec![0u8; 40];
    d[..4].copy_from_slice(&40u32.to_le_bytes());
    d[4..8].copy_from_slice(&w.to_le_bytes());
    d[8..12].copy_from_slice(&h.to_le_bytes());
    d[12..14].copy_from_slice(&1u16.to_le_bytes());
    d[14..16].copy_from_slice(&24u16.to_le_bytes());
    d.extend(std::iter::repeat_n(0x80, stride * h as usize));
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v5(w: i32, h: i32) -> Vec<u8> {
        let mut d = vec![0u8; 124];
        d[..4].copy_from_slice(&124u32.to_le_bytes());
        d[4..8].copy_from_slice(&w.to_le_bytes());
        d[8..12].copy_from_slice(&(-h).to_le_bytes()); // top-down
        d[12..14].copy_from_slice(&1u16.to_le_bytes());
        d[14..16].copy_from_slice(&32u16.to_le_bytes());
        d[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
        d[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        d[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        d[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        d[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        d.extend((0..w * h * 4).map(|i| i as u8));
        d
    }

    #[test]
    fn parses_a_classic_dib() {
        let d = sample(3, 2);
        let info = parse(&d).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(info.bits_offset, 40);
        assert_eq!(info.bits_len, 12 * 2, "rows are padded to 4 bytes");
    }

    #[test]
    fn rejects_truncated_or_odd_dibs() {
        let d = sample(3, 2);
        assert!(parse(&d[..d.len() - 1]).is_none());
        assert!(parse(&d[..20]).is_none());
        assert!(parse(&[]).is_none());
        let mut png = d.clone();
        png[16..20].copy_from_slice(&5u32.to_le_bytes()); // BI_PNG
        assert!(parse(&png).is_none());
        let mut wide = d.clone();
        wide[4..8].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(parse(&wide).is_none());
        let mut zero = d;
        zero[8..12].copy_from_slice(&0i32.to_le_bytes());
        assert!(parse(&zero).is_none());
    }

    #[test]
    fn palette_and_masks_move_the_pixels() {
        let mut d = sample(2, 2);
        d[14..16].copy_from_slice(&8u16.to_le_bytes());
        d.resize(40 + 256 * 4 + 4 * 2, 0);
        assert_eq!(parse(&d).unwrap().bits_offset, 40 + 1024);
        let mut b = sample(1, 1);
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        b[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
        b.truncate(40);
        b.resize(40 + 12 + 4, 0);
        assert_eq!(parse(&b).unwrap().bits_offset, 52);
    }

    #[test]
    fn v5_becomes_a_classic_dib_with_masks() {
        let d = v5(2, 3);
        let info = parse(&d).unwrap();
        assert_eq!((info.width, info.height, info.bits_offset), (2, 3, 124));
        let c = to_classic(&d).unwrap();
        assert_eq!(c.len(), 40 + 12 + 2 * 3 * 4);
        let back = parse(&c).unwrap();
        assert_eq!((back.width, back.height, back.bits_offset), (2, 3, 52));
        assert_eq!(&c[40..52], &d[40..52], "colour masks kept");
        assert_eq!(&c[52..], &d[124..], "pixels untouched");
        assert_eq!(i32_at(&c, 8), Some(-3), "still top-down");
    }

    #[test]
    fn fit_keeps_proportions() {
        assert_eq!(fit(1920, 1080, 64, 36), (64, 36));
        assert_eq!(fit(100, 400, 64, 36), (9, 36));
        assert_eq!(fit(10, 10, 64, 36), (10, 10), "small images are not enlarged");
        assert_eq!(fit(5000, 1, 64, 36), (64, 1));
        assert_eq!(fit(0, 10, 64, 36), (1, 1));
    }
}
