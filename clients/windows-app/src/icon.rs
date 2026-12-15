//! The app icon, drawn in code: the shape of clients/linux/packaging/freefall.svg
//! (a blue rounded square with a white arrow), supersampled so its edges stay
//! smooth at tray sizes.

/// The arrow, in the SVG's 256-unit box.
const ARROW: [(f32, f32); 6] = [
    (128.0, 52.0),
    (176.0, 140.0),
    (140.0, 132.0),
    (128.0, 204.0),
    (116.0, 132.0),
    (80.0, 140.0),
];
const BLUE: [u8; 3] = [0x1d, 0x4e, 0xd8];
const RADIUS: f32 = 56.0;
const SAMPLES: usize = 4;

fn in_rounded_square(x: f32, y: f32) -> bool {
    let cx = x.clamp(RADIUS, 256.0 - RADIUS);
    let cy = y.clamp(RADIUS, 256.0 - RADIUS);
    (0.0..=256.0).contains(&x) && (0.0..=256.0).contains(&y) && (x - cx).powi(2) + (y - cy).powi(2) <= RADIUS * RADIUS
}

fn in_arrow(x: f32, y: f32) -> bool {
    // Even-odd rule.
    let mut inside = false;
    let mut prev = ARROW[ARROW.len() - 1];
    for &(xi, yi) in &ARROW {
        let (xj, yj) = prev;
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        prev = (xi, yi);
    }
    inside
}

/// Straight (not premultiplied) BGRA pixels, top row first.
pub fn pixels(size: usize) -> Vec<[u8; 4]> {
    let scale = 256.0 / size as f32;
    let mut out = Vec::with_capacity(size * size);
    for py in 0..size {
        for px in 0..size {
            let (mut square, mut arrow) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * scale;
                    if in_rounded_square(x, y) {
                        square += 1;
                        if in_arrow(x, y) {
                            arrow += 1;
                        }
                    }
                }
            }
            let n = (SAMPLES * SAMPLES) as u32;
            if square == 0 {
                out.push([0, 0, 0, 0]);
                continue;
            }
            // Mix blue and white by the arrow's share of the covered samples.
            let mix = |c: u8| ((c as u32 * (square - arrow) + 255 * arrow) / square) as u8;
            out.push([mix(BLUE[2]), mix(BLUE[1]), mix(BLUE[0]), (255 * square / n) as u8]);
        }
    }
    out
}

#[cfg(windows)]
pub fn make(size: i32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
    let px = pixels(size as usize);
    // SAFETY: a top-down 32-bit DIB of exactly size*size pixels, filled from
    // `px`; the bitmaps are freed once the icon has copied them.
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };
        std::ptr::copy_nonoverlapping(px.as_ptr() as *const u8, bits as *mut u8, px.len() * 4);
        let mask = CreateBitmap(size, size, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        })
        .unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_clear_the_middle_is_blue_and_the_arrow_white() {
        let n = 32;
        let p = pixels(n);
        let at = |x: usize, y: usize| p[y * n + x];
        assert_eq!(at(0, 0)[3], 0, "rounded corner");
        assert_eq!(at(3, 16), [0xd8, 0x4e, 0x1d, 255], "blue edge");
        assert_eq!(at(16, 16), [255, 255, 255, 255], "arrow body");
        assert_eq!(at(16, 30)[0..3], [0xd8, 0x4e, 0x1d], "below the arrow tip");
    }
}
