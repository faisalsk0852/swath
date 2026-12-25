//! Writes the pictures that `iconutil` makes the app icon from. bundle.sh: rustc icon.rs, then icon <folder>
#[path = "../../app/src/mark.rs"]
mod mark;

fn main() -> std::io::Result<()> {
    let folder = std::path::PathBuf::from(std::env::args_os().nth(1).expect("a folder"));
    for points in [16, 32, 128, 256, 512] {
        for (pixels, name) in [(points, format!("icon_{points}x{points}.png")), (points * 2, format!("icon_{points}x{points}@2x.png"))] {
            std::fs::write(folder.join(name), png(pixels, &icon(pixels)))?;
        }
    }
    Ok(())
}

/// The mark as Apple wants it: on 824 of 1024 pixels, with a soft shadow in the free space.
fn icon(size: u32) -> Vec<u8> {
    let (s, tile) = (size as f32, (size * 412).div_ceil(1024) * 2);
    let (margin, unit, mark) = ((size - tile) / 2, s / 1024.0, mark::icon(tile));
    let (half, radius) = (tile as f32 / 2.0, 185.0 * unit);
    let mut out = vec![0; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5 - s / 2.0).abs() - half + radius;
            let dy = (y as f32 + 0.5 - s / 2.0 - 10.0 * unit).abs() - half + radius;
            let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            let near = (0.5 - outside / (64.0 * unit)).clamp(0.0, 1.0);
            let shadow = 0.3 * near * near * (3.0 - 2.0 * near);
            let inside = x.wrapping_sub(margin) < tile && y.wrapping_sub(margin) < tile;
            let at = ((y.wrapping_sub(margin) * tile).wrapping_add(x.wrapping_sub(margin)) * 4) as usize;
            let top = if inside { &mark[at..at + 4] } else { &[0; 4] };
            let alpha = top[3] as f32 / 255.0;
            let both = alpha + shadow * (1.0 - alpha);
            let pixel = &mut out[((y * size + x) * 4) as usize..][..4];
            for i in 0..3 {
                pixel[i] = (top[i] as f32 * alpha / both.max(0.001)).round() as u8;
            }
            pixel[3] = (both * 255.0).round() as u8;
        }
    }
    out
}

fn png(size: u32, pixels: &[u8]) -> Vec<u8> {
    let line = size as usize * 4;
    let mut rows = Vec::new();
    for (y, row) in pixels.chunks(line).enumerate() {
        // Filter 2: each byte minus the one above it, so that most of them are 0.
        rows.push(2);
        rows.extend(row.iter().enumerate().map(|(x, b)| b.wrapping_sub(if y > 0 { pixels[(y - 1) * line + x] } else { 0 })));
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = [size.to_be_bytes(), size.to_be_bytes()].concat();
    header.extend([8, 6, 0, 0, 0]);
    for (kind, data) in [(b"IHDR", header), (b"IDAT", zlib(&rows)), (b"IEND", vec![])] {
        let body = [&kind[..], &data].concat();
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(&body);
        out.extend(crc(&body).to_be_bytes());
    }
    out
}

/// Deflate with its fixed codes, where only runs of the same byte are shortened.
fn zlib(data: &[u8]) -> Vec<u8> {
    let (mut out, mut held, mut count) = (vec![0x78, 0x01], 0u32, 0);
    let mut put = |code: u32, bits: u32| {
        // Codes go in from their highest bit.
        for i in (0..bits).rev() {
            held |= (code >> i & 1) << count;
            count += 1;
            if count == 8 {
                out.push(held as u8);
                (held, count) = (0, 0);
            }
        }
    };
    put(0b110, 3); // The last block, fixed codes.
    for run in data.chunk_by(|a, b| a == b) {
        let byte = run[0] as u32;
        let mut literal = || if byte < 144 { put(0x30 + byte, 8) } else { put(0x190 + byte - 144, 9) };
        literal();
        (0..(run.len() - 1) % 258).for_each(|_| literal());
        // 258 times the byte before.
        (0..(run.len() - 1) / 258).for_each(|_| put(0b11000101 << 5, 13));
    }
    put(0, 7);
    put(0, 7);
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &d| ((a + d as u32) % 65521, (b + (a + d as u32) % 65521) % 65521));
    out.extend((b << 16 | a).to_be_bytes());
    out
}

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |c, &b| (0..8).fold(c ^ b as u32, |c, _| c >> 1 ^ (c & 1) * 0xEDB8_8320))
}
