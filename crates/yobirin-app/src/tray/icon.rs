//! トレイのアイコンをプログラムで描く（画像ファイルを持たない）。
//!
//! 絵柄：金色のベル（呼び鈴。yobirin にちなむ）を濃い茶色で縁取ったもの。地は透明。
//! 右下に状態の色の点（白い縁取り）。

use yobirin_core::state::ModelState;

/// 状態ごとの点の色
pub fn dot_color(state: &ModelState) -> [u8; 3] {
    match state {
        ModelState::Unloaded => [0x9A, 0xA0, 0xA6], // 灰
        ModelState::Loading => [0xF4, 0xB4, 0x00],  // 黄
        ModelState::Ready => [0x34, 0xA8, 0x53],    // 緑
        ModelState::Sleeping => [0xA1, 0x42, 0xF4], // 紫
        ModelState::Busy => [0x42, 0x85, 0xF4],     // 青
        ModelState::Failed(_) => [0xEA, 0x43, 0x35], // 赤
    }
}

/// size × size の RGBA を描く（4×4 のスーパーサンプリングで縁を滑らかにする）。
pub fn render(size: u32, dot: [u8; 3]) -> Vec<u8> {
    render_with(size, Some(dot))
}

/// 状態の点を付けない、ベルだけの絵（設定画面のウィンドウのアイコン）。
pub fn render_bell(size: u32) -> Vec<u8> {
    render_with(size, None)
}

fn render_with(size: u32, dot: Option<[u8; 3]>) -> Vec<u8> {
    const SS: u32 = 4;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4]; // 乗算済みの RGBA
            for sy in 0..SS {
                for sx in 0..SS {
                    let p = (
                        (x as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32,
                        (y as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32,
                    );
                    if let Some(c) = shade(p, dot) {
                        acc[0] += c[0] as f32;
                        acc[1] += c[1] as f32;
                        acc[2] += c[2] as f32;
                        acc[3] += 1.0;
                    }
                }
            }
            let n = (SS * SS) as f32;
            let i = ((y * size + x) * 4) as usize;
            if acc[3] > 0.0 {
                // 色は覆った部分の平均、アルファは覆った割合（乗算しない）
                out[i] = (acc[0] / acc[3]) as u8;
                out[i + 1] = (acc[1] / acc[3]) as u8;
                out[i + 2] = (acc[2] / acc[3]) as u8;
                out[i + 3] = (acc[3] / n * 255.0).round() as u8;
            }
        }
    }
    out
}

const GOLD: [u8; 3] = [0xC8, 0x92, 0x22];
const INK: [u8; 3] = [0x3A, 0x2A, 0x10];
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

// ベルの寸法（拡大する前の、単位正方形の中の位置）
const BELL_CX: f32 = 0.43;
const BELL_TOP: f32 = 0.12;
const BELL_RIM: f32 = 0.66;
const OUTLINE: f32 = 0.05;
// ベルを BELL_SCALE 倍にし、拡大前の (BELL_CX, BELL_ANCHOR_Y) を BELL_AT に置く
const BELL_SCALE: f32 = 1.18;
const BELL_ANCHOR_Y: f32 = 0.45;
const BELL_AT: (f32, f32) = (0.44, 0.48);

/// 単位正方形の点 p の色。何も無ければ None（透明）。
fn shade(p: (f32, f32), dot: Option<[u8; 3]>) -> Option<[u8; 3]> {
    if let Some(dot) = dot {
        let dc = (0.77, 0.77);
        if dist(p, dc) <= 0.17 {
            return Some(dot);
        }
        if dist(p, dc) <= 0.235 {
            return Some(WHITE);
        }
    }
    if !in_bell(p) {
        return None;
    }
    // 外側から OUTLINE だけ内側は縁取り
    let o = OUTLINE;
    let d = o * 0.7;
    let around = [(o, 0.0), (-o, 0.0), (0.0, o), (0.0, -o), (d, d), (-d, d), (d, -d), (-d, -d)];
    if around.iter().any(|&(ax, ay)| !in_bell((p.0 + ax, p.1 + ay))) {
        return Some(INK);
    }
    Some(GOLD)
}

/// ベルの形：丸い頭、下に向かって広がる胴、縁、舌、頭の輪。
fn in_bell(p: (f32, f32)) -> bool {
    // 拡大前の座標に戻して判定する
    let p = (BELL_CX + (p.0 - BELL_AT.0) / BELL_SCALE, BELL_ANCHOR_Y + (p.1 - BELL_AT.1) / BELL_SCALE);
    let (x, y) = p;
    let t = (y - BELL_TOP) / (BELL_RIM - BELL_TOP);
    if (0.0..=1.0).contains(&t) {
        let mut half = 0.15 + 0.05 * t + 0.13 * t.powi(4); // 胴
        // 頭：上から 0.17 までを丸める。つなぎ目で幅も傾きも胴とそろうので、角ができない。
        let dome = 0.17 / (BELL_RIM - BELL_TOP);
        if t < dome {
            half *= (1.0 - (1.0 - t / dome).powi(2)).max(0.0).sqrt();
        }
        if (x - BELL_CX).abs() <= half {
            return true;
        }
    }
    rounded_rect(p, (BELL_CX - 0.34, BELL_RIM - 0.03), (BELL_CX + 0.34, BELL_RIM + 0.05), 0.04) // 縁
        || dist(p, (BELL_CX, BELL_RIM + 0.10)) <= 0.065 // 舌
        || dist(p, (BELL_CX, BELL_TOP - 0.025)) <= 0.05 // 頭の輪
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn rounded_rect(p: (f32, f32), min: (f32, f32), max: (f32, f32), r: f32) -> bool {
    let cx = (min.0 + max.0) / 2.0;
    let cy = (min.1 + max.1) / 2.0;
    let hx = (max.0 - min.0) / 2.0 - r;
    let hy = (max.1 - min.1) / 2.0 - r;
    let qx = ((p.0 - cx).abs() - hx).max(0.0);
    let qy = ((p.1 - cy).abs() - hy).max(0.0);
    (qx * qx + qy * qy).sqrt() <= r
}

/// RGBA から HICON を作る。
#[cfg(windows)]
pub fn create_hicon(size: u32, rgba: &[u8]) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size as i32;
        bmi.bmiHeader.biHeight = -(size as i32); // 上から下
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hdc = GetDC(std::ptr::null_mut());
        let color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        ReleaseDC(std::ptr::null_mut(), hdc);
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = s[3]; // A
        }
        let mask_bytes = vec![0u8; (size.div_ceil(16) * 2 * size) as usize];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, mask_bytes.as_ptr() as _);
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color as _);
        DeleteObject(mask as _);
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_transparent_bell_is_gold_and_dot_has_state_color() {
        let s = 32;
        let img = render(s, dot_color(&ModelState::Ready));
        let px = |x: u32, y: u32| &img[((y * s + x) * 4) as usize..((y * s + x) * 4 + 4) as usize];
        assert_eq!(px(0, 0)[3], 0, "角は透明");
        assert_eq!(px(31, 0)[3], 0, "右上も透明");
        assert_eq!(&px(25, 25)[..3], &[0x34, 0xA8, 0x53], "右下の点は緑");
        assert_eq!(px(25, 25)[3], 255);
        assert_eq!(&px(13, 12)[..3], &GOLD, "ベルの胴は金色");
        assert_eq!(&px(13, 0)[..3], &INK, "頭の輪は縁取りの色");
    }
}
