//! 倾角检测（v1.2 `_tilt_deg` 的迁移）。
//!
//! 拖拽/摇拍摄影机如果歪了，帧间位移就不是纯平移，长图会越拼越斜。
//! 判据：把当前帧按候选角度（±3°、0.5° 一档）旋转后做行剖面匹配，取残差最小的角度；
//! 只有比 0° 明显更好（残差降到 75% 以下）才算真有倾角 —— 否则周期性行纹路
//! 会把角度拉偏，报出一堆假的 1.5°。
//!
//! 这里只负责「测出来并报警」，不做倾斜校正：真斜到 2° 以上时，任何平移模型
//! 都拼不直，与其偷偷旋转补偿（会把内容整体拧一下），不如让用户知道该重拍。

use crate::profile::{profile_error, row_profile};

/// 绕中心旋转一个小图（最近邻 + 边界复制）。只用于倾角探针，不追求画质。
pub fn rotate_deg(src: &[u8], w: usize, h: usize, deg: f32) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    if w == 0 || h == 0 || src.len() < w * h {
        return out;
    }
    let (sin, cos) = (deg.to_radians().sin(), deg.to_radians().cos());
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    for y in 0..h {
        let dy = y as f32 - cy;
        for x in 0..w {
            let dx = x as f32 - cx;
            // 逆映射：目标像素回原图取样
            let sx = cx + dx * cos + dy * sin;
            let sy = cy - dx * sin + dy * cos;
            let ix = sx.round().clamp(0.0, (w - 1) as f32) as usize;
            let iy = sy.round().clamp(0.0, (h - 1) as f32) as usize;
            out[y * w + x] = src[iy * w + ix];
        }
    }
    out
}

/// 一对小图之间最像的倾角（度）。`0.0` 表示没有明显倾角。
///
/// `max_shift` 给行剖面匹配的搜索范围；小图是降采样过的，120 足够覆盖
/// 「两帧之间滚了半屏」这种极端情形。
pub fn tilt_deg(
    prev: &[u8],
    cur: &[u8],
    w: usize,
    h: usize,
    limit: f32,
    step: f32,
    max_shift: i32,
) -> f32 {
    if w < 16 || h < 16 || prev.len() < w * h || cur.len() < w * h {
        return 0.0;
    }
    let p_prev = row_profile(prev, w, h);
    let step = if step.abs() < 1e-3 { 0.5 } else { step };
    let n = (limit / step).round() as i32;
    let mut best_e = f32::MAX;
    let mut best_deg = 0.0f32;
    let mut e0: Option<f32> = None;
    for k in -n..=n {
        let deg = k as f32 * step;
        let img = rotate_deg(cur, w, h, deg);
        let p_cur = row_profile(&img, w, h);
        let mut e = f32::MAX;
        for s in -max_shift..=max_shift {
            let v = profile_error(&p_prev, &p_cur, s, None);
            if v < e {
                e = v;
            }
        }
        if k == 0 {
            e0 = Some(e);
        }
        if e < best_e - 0.01 {
            best_e = e;
            best_deg = deg;
        }
    }
    let e0 = match e0 {
        Some(v) => v,
        None => return 0.0,
    };
    // 0° 本身就贴得很平时没有可解释的倾角：周期纹路上任何角度都能找到相等的残差，
    // 不设这道闸，纯条纹图案会被判成 -0.5°。
    if e0 < 0.5 || best_deg == 0.0 {
        return 0.0;
    }
    // 提升不到 25% 视为无倾角：宁可漏报，也不要每段视频都报 1~2° 吓人
    if best_e > e0 * 0.75 {
        return 0.0;
    }
    best_deg
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一张「每行一个亮度」的非周期图案（真实页面/画卷的行剖面就是不周期且不重复的）。
    /// 纯条纹图案是位移不变的，任何角度都能找到零残差，测不出倾角。
    fn banded(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut v = vec![0u8; w * h];
        let mut st = seed | 1;
        let mut prev: i32 = 128;
        for y in 0..h {
            st = st.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = ((st >> 16) & 0x3f) as i32 - 32;
            prev = (prev + noise).clamp(16, 240);
            for x in 0..w {
                v[y * w + x] = prev as u8;
            }
        }
        v
    }

    #[test]
    fn identical_frames_have_no_tilt() {
        let a = banded(64, 96, 7);
        assert_eq!(tilt_deg(&a, &a, 64, 96, 3.0, 0.5, 40), 0.0);
    }

    #[test]
    fn pure_vertical_shift_has_no_tilt() {
        // 同一个图上下错开几行：位移能完全解释，不该报倾角
        let a = banded(64, 120, 11);
        let mut b = vec![0u8; 64 * 120];
        b[..64 * 114].copy_from_slice(&a[64 * 6..]);
        assert_eq!(tilt_deg(&a, &b, 64, 120, 3.0, 0.5, 40), 0.0);
    }

    #[test]
    fn rotated_frame_is_flagged() {
        let a = banded(64, 160, 23);
        let b = rotate_deg(&a, 64, 160, 2.0);
        let t = tilt_deg(&a, &b, 64, 160, 3.0, 0.5, 40);
        assert!(t.abs() >= 1.0, "expected a tilt near 2°, got {t}");
    }
}
