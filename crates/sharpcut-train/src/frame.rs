//! Turns a decoded frame into what a model sees: upright, square pixels.

/// `sar` is the pixel aspect (0 counts as square), `rotation` is clockwise
/// degrees. The long side is at most `max_side`.
pub fn upright(
    rgba: &[u8],
    width: u32,
    height: u32,
    sar: (u32, u32),
    rotation: u16,
    max_side: u32,
) -> (Vec<u8>, u32, u32) {
    let sar = if sar.0 > 0 && sar.1 > 0 {
        f64::from(sar.0) / f64::from(sar.1)
    } else {
        1.0
    };
    let wide = f64::from(width) * sar;
    let fit = (f64::from(max_side) / wide.max(f64::from(height))).min(1.0);
    let w = ((wide * fit).round() as u32).max(1);
    let h = ((f64::from(height) * fit).round() as u32).max(1);
    let scaled = if (w, h) == (width, height) {
        rgba.to_vec()
    } else {
        resize(rgba, width, height, w, h)
    };
    turn(scaled, w, h, rotation)
}

fn resize(src: &[u8], sw: u32, sh: u32, w: u32, h: u32) -> Vec<u8> {
    let at = |to: u32, from: u32, len: u32| {
        let p = ((f64::from(to) + 0.5) * f64::from(from) / f64::from(len) - 0.5).max(0.0);
        let a = p.floor() as u32;
        (a, (a + 1).min(from - 1), p - f64::from(a))
    };
    let mut out = vec![0; (w * h * 4) as usize];
    let (sw_us, w_us) = (sw as usize, w as usize);
    for y in 0..h {
        let (y0, y1, fy) = at(y, sh, h);
        for x in 0..w {
            let (x0, x1, fx) = at(x, sw, w);
            for c in 0..4 {
                let p = |x: u32, y: u32| f64::from(src[(y as usize * sw_us + x as usize) * 4 + c]);
                let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                let bottom = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                out[(y as usize * w_us + x as usize) * 4 + c] =
                    (top * (1.0 - fy) + bottom * fy).round() as u8;
            }
        }
    }
    out
}

fn turn(src: Vec<u8>, w: u32, h: u32, rotation: u16) -> (Vec<u8>, u32, u32) {
    if !matches!(rotation, 90 | 180 | 270) {
        return (src, w, h);
    }
    let (ow, oh) = if rotation == 180 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(src.len());
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match rotation {
                90 => (y, h - 1 - x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            let i = (sy * w + sx) as usize * 4;
            out.extend_from_slice(&src[i..i + 4]);
        }
    }
    (out, ow, oh)
}
