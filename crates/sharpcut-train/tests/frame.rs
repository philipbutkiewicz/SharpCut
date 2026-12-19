use sharpcut_train::frame::upright;

fn px(data: &[u8], w: u32, x: u32, y: u32) -> u8 {
    data[((y * w + x) * 4) as usize]
}

/// Left half 0, right half 200.
fn halves(w: u32, h: u32) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| {
            let v = if i % w < w / 2 { 0 } else { 200 };
            [v, v, v, 255]
        })
        .collect()
}

#[test]
fn unchanged_when_square_upright_and_small() {
    let src = halves(8, 4);
    assert_eq!(upright(&src, 8, 4, (1, 1), 0, 1920), (src.clone(), 8, 4));
}

#[test]
fn anamorphic_pixels_are_widened() {
    let (_, w, h) = upright(&halves(720, 576), 720, 576, (64, 45), 0, 1920);
    assert_eq!((w, h), (1024, 576));
}

#[test]
fn rotation_turns_clockwise() {
    let (data, w, h) = upright(&halves(8, 4), 8, 4, (1, 1), 90, 1920);
    assert_eq!((w, h), (4, 8));
    assert_eq!(px(&data, w, 0, 0), 0);
    assert_eq!(px(&data, w, 0, 7), 200);
    let (data, w, _) = upright(&halves(8, 4), 8, 4, (1, 1), 180, 1920);
    assert_eq!(px(&data, w, 0, 0), 200);
    let (data, w, _) = upright(&halves(8, 4), 8, 4, (1, 1), 270, 1920);
    assert_eq!(px(&data, w, 0, 0), 200);
}

#[test]
fn large_pictures_are_capped_on_the_long_side() {
    let (data, w, h) = upright(&halves(3840, 2160), 3840, 2160, (0, 1), 0, 1920);
    assert_eq!((w, h), (1920, 1080));
    assert_eq!(data.len(), 1920 * 1080 * 4);
    assert_eq!(px(&data, w, 10, 10), 0);
    assert_eq!(px(&data, w, 1900, 10), 200);
}
