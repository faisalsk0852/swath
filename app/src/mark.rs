//! The app icon, drawn in code: three rounded bars on a pale tile. build.rs uses this file too.

/// `size` × `size` pixels, RGBA. Bars sit on whole pixels, so that 16 px stays sharp.
pub fn icon(size: u32) -> Vec<u8> {
    let s = size as f32;
    draw(size, [0.16, 0.07, 0.56], |px, py, ink| {
        let tile = cover(px, py, [0.0, 0.0, s, s], s * 0.22);
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * ink).round() as u8;
        [mix(0xDF, 0x23), mix(0xE0, 0x24), mix(0xD8, 0x1F), (tile * 255.0).round() as u8]
    })
}

/// Only the bars, larger and black, for the menu bar of a Mac.
#[allow(dead_code)]
pub fn bars(size: u32) -> Vec<u8> {
    draw(size, [0.19, 0.08, 0.72], |_, _, ink| [0, 0, 0, (ink * 255.0).round() as u8])
}

/// `share`: how wide a bar and a gap are and how high the bars, each a share of the size. `pixel` gets the middle of
/// each pixel and how much of it a bar covers.
fn draw(size: u32, share: [f32; 3], pixel: impl Fn(f32, f32, f32) -> [u8; 4]) -> Vec<u8> {
    let s = size as f32;
    let bar = (s * share[0]).round().max(2.0);
    let gap = (s * share[1]).round().max(1.0);
    let height = (s * share[2]).round();
    let (left, bottom) = (((s - 3.0 * bar - 2.0 * gap) / 2.0).ceil(), ((s + height) / 2.0).floor());
    let bars = [0.55, 1.0, 0.35].map(|h| (height * h as f32).round());
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let ink = (0..3)
                .map(|i| {
                    let l = left + i as f32 * (bar + gap);
                    cover(px, py, [l, bottom - bars[i], l + bar, bottom], bar / 2.0)
                })
                .fold(0.0, f32::max);
            out.extend(pixel(px, py, ink));
        }
    }
    out
}

/// How much of the pixel at (x, y) lies inside a rounded rectangle [left, top, right, bottom].
fn cover(x: f32, y: f32, [l, t, r, b]: [f32; 4], radius: f32) -> f32 {
    let dx = ((l + r) / 2.0 - x).abs() - (r - l) / 2.0 + radius;
    let dy = ((t + b) / 2.0 - y).abs() - (b - t) / 2.0 + radius;
    let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
    (0.5 - outside).clamp(0.0, 1.0)
}
