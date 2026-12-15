//! The ring that marks where Freefall acts: drawn in code, premultiplied
//! BGRA for a layered window, supersampled for smooth edges.

const BLUE: [u8; 3] = [0x1d, 0x4e, 0xd8];
const SAMPLES: usize = 4;

/// Premultiplied BGRA pixels of a `size`-pixel ring, top row first: a blue
/// band with a thin white edge each side, so it shows on dark and light.
pub fn ring(size: usize) -> Vec<[u8; 4]> {
    let c = size as f32 / 2.0;
    let outer = c - 1.0;
    let band = (size as f32 / 9.0).max(2.0);
    let edge = (band / 3.0).max(1.0);
    let mut out = Vec::with_capacity(size * size);
    for py in 0..size {
        for px in 0..size {
            let (mut blue, mut white) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = px as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - c;
                    let y = py as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - c;
                    let d = (x * x + y * y).sqrt();
                    let inner = outer - band - 2.0 * edge;
                    if d > outer || d < inner {
                        continue;
                    }
                    if d > outer - edge || d < inner + edge {
                        white += 1;
                    } else {
                        blue += 1;
                    }
                }
            }
            let n = (SAMPLES * SAMPLES) as u32;
            let a = (255 * (blue + white) / n) as u8;
            // Premultiplied: each channel is colour times coverage.
            let ch = |b: u8| ((b as u32 * blue + 255 * white) / n) as u8;
            out.push([ch(BLUE[2]), ch(BLUE[1]), ch(BLUE[0]), a]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_is_open_in_the_middle_and_premultiplied() {
        let n = 64;
        let p = ring(n);
        assert_eq!(p[(n / 2) * n + n / 2], [0, 0, 0, 0], "centre clear");
        assert_eq!(p[0], [0, 0, 0, 0], "corner clear");
        let band = p[(n / 2) * n + 4];
        assert_eq!(band, [0xd8, 0x4e, 0x1d, 255], "solid blue in the band");
        assert!(p.iter().all(|[b, g, r, a]| b <= a && g <= a && r <= a), "premultiplied");
    }
}
