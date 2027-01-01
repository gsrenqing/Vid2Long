//! 镜头切换检测（v1.2 `_scene_cut_start` 的迁移 + 判据重做）。
//!
//! 目标场景很具体：录屏常常「先看相册/聊天，之后才切到要滚的长页面」。
//! 跨场景拼接必然错位，所以要把起点挪到切换之后。
//!
//! ## 为什么没有照抄 v1.2 的判据
//!
//! v1.2 用「相邻采样帧灰度平均差 > 26 就算切换」。实测真素材后，这个门限在
//! 快速滚动的页面上也会触发：10 帧间隔滚动约 90px，缩略图的平均差就能到
//! 26~31（实测数据见 `BENCH.md` 的 `[scene] pair` 采样）。于是切点会「散落
//! 到后段」，v1.2 那条「切点散开就不跳」的兜底会把整个功能挡掉 —— 功能在
//! 真正有用的素材上反而不生效。
//!
//! 这里改成三条同时成立才切（宁可漏，不可误切）：
//!  1. **硬切**：平均差 > 40 且减掉最优位移后的残余仍 > 30（跳页与滚动的差别就在这）；
//!  2. **前缀安静**：切点之前的每一对采样帧平均差都 ≤ 8（用户在别的页面基本没动）；
//!  3. **后面在动**：切点之后至少 2 对样本平均差 > 12（确认切过去的是滚动页），
//!     并且被丢掉的长度不超过全段 45%。

/// 硬切门限：相邻采样帧的平均绝对差（0~255 灰度）。
pub const HARD_CUT: f32 = 40.0;
/// 前缀「安静」门限：切点之前每对采样帧的平均差都不该超过这个值。
pub const QUIET: f32 = 8.0;
/// 切点之后「确实在滚」门限。
pub const MOVING: f32 = 12.0;
/// 做位移对齐时最多找多少行（占小图高度的比例）。
const SHIFT_FRAC: f32 = 0.5;

/// 区域均值降采样到 `tw×th`。用于把整帧压成几十像素的小图做场景比较。
///
/// 只做整数区域平均，不引重采样依赖：每个输出像素覆盖
/// `[x*w/tw, (x+1)*w/tw) × [y*h/th, (y+1)*h/th)` 这块输入。
pub fn downscale_mean(data: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let tw = tw.max(1);
    let th = th.max(1);
    let mut out = vec![0u8; tw * th];
    if w == 0 || h == 0 || data.len() < w * h {
        return out;
    }
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = (((ty + 1) * h + th - 1) / th).max(y0 + 1).min(h);
        for tx in 0..tw {
            let x0 = tx * w / tw;
            let x1 = (((tx + 1) * w + tw - 1) / tw).max(x0 + 1).min(w);
            let mut sum = 0u32;
            let mut n = 0u32;
            for y in y0..y1 {
                let row = &data[y * w..y * w + w];
                for x in x0..x1 {
                    sum += row[x] as u32;
                    n += 1;
                }
            }
            out[ty * tw + tx] = if n == 0 { 0 } else { (sum / n) as u8 };
        }
    }
    out
}

/// 两帧小图在最优整行位移下的残余平均差（越低越像「同一页只是滚了一下」）。
pub fn best_shift_diff(a: &[u8], b: &[u8], tw: usize, th: usize) -> f32 {
    if th < 8 || tw == 0 {
        return 255.0;
    }
    let mut best = f32::MAX;
    let ms = ((th as f32 * SHIFT_FRAC) as usize).max(4).min(th - 4);
    for s in -(ms as i32)..=(ms as i32) {
        let (a0, b0) = if s >= 0 {
            (s as usize, 0usize)
        } else {
            (0usize, (-s) as usize)
        };
        let len = th - a0.max(b0);
        if len < th / 2 {
            continue;
        }
        let mut acc = 0u64;
        let mut n = 0u64;
        for y in 0..len {
            let ra = &a[(a0 + y) * tw..(a0 + y) * tw + tw];
            let rb = &b[(b0 + y) * tw..(b0 + y) * tw + tw];
            for x in 0..tw {
                acc += (ra[x] as i32 - rb[x] as i32).unsigned_abs() as u64;
            }
            n += tw as u64;
        }
        if n == 0 {
            continue;
        }
        let v = acc as f32 / n as f32;
        if v < best {
            best = v;
        }
    }
    if best == f32::MAX {
        255.0
    } else {
        best
    }
}

/// 一对相邻采样帧的相似度：`(原始平均差, 减掉最优位移后的残余)`。
pub fn pair_diff(a: &[u8], b: &[u8], tw: usize, th: usize) -> (f32, f32) {
    let len = tw * th;
    if tw == 0 || th == 0 || a.len() < len || b.len() < len {
        return (0.0, 0.0);
    }
    let mut acc = 0u64;
    for k in 0..len {
        acc += (a[k] as i32 - b[k] as i32).unsigned_abs() as u64;
    }
    let mean = acc as f32 / len as f32;
    if mean <= QUIET {
        // 安静的一对不必再算位移残余（省掉大头计算）
        return (mean, mean);
    }
    (mean, best_shift_diff(a, b, tw, th))
}

/// 判断是否应该跳过开头的一段，返回应作为起点的帧号。
///
/// `frames` 是采样帧的实际帧号（升序），`small` 是对应的 `tw×th` 小图首尾相接。
pub fn prefix_cut(
    small: &[u8],
    frames: &[u32],
    tw: usize,
    th: usize,
    max_skip_ratio: f32,
) -> Option<u32> {
    let n = frames.len();
    if n < 4 || tw == 0 || th == 0 || small.len() < n * tw * th {
        return None;
    }
    let len = tw * th;
    let mut diffs: Vec<(f32, f32)> = Vec::with_capacity(n - 1);
    for i in 1..n {
        diffs.push(pair_diff(
            &small[(i - 1) * len..i * len],
            &small[i * len..(i + 1) * len],
            tw,
            th,
        ));
    }
    let debug = std::env::var("V2L_DEBUG_SCENE").is_ok();

    // 第一个硬切点
    let mut cut: Option<usize> = None;
    for (i, &(mean, resid)) in diffs.iter().enumerate() {
        if debug {
            eprintln!("[scene] pair {i}: mean={mean:.1} resid={resid:.1}");
        }
        if mean > HARD_CUT && resid > HARD_CUT * 0.75 {
            cut = Some(i);
            break;
        }
    }
    let cut = cut?;
    if cut == 0 {
        return None;
    }
    // 前缀必须安静：否则用户本来就在动，切过去只是换了页面继续动
    for (i, &(mean, _)) in diffs.iter().enumerate().take(cut) {
        if mean > QUIET {
            if debug {
                eprintln!("[scene] prefix pair {i} mean={mean:.1} > {QUIET}，不跳");
            }
            return None;
        }
    }
    // 后面必须在动：确认切过去的是滚动页，而不是停在另一个静止页面
    let moving = diffs
        .iter()
        .skip(cut + 1)
        .take(8)
        .filter(|&&(mean, _)| mean > MOVING)
        .count();
    if moving < 2 {
        if debug {
            eprintln!("[scene] 切点后只有 {moving} 对在动，不跳");
        }
        return None;
    }
    let start = frames[cut];
    let span = (frames[n - 1] - frames[0]) as f32;
    if (start - frames[0]) as f32 > span * max_skip_ratio {
        if debug {
            eprintln!("[scene] 跳过 {} 帧超过全段 {max_skip_ratio}", start - frames[0]);
        }
        return None;
    }
    if debug {
        eprintln!("[scene] 硬切点帧 {start}，跳过开头 {} 帧", start - frames[0]);
    }
    Some(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_mean_is_area_average() {
        // 4×2 输入压成 2×1：左右各平均一列
        let d = [10u8, 20, 30, 40, 20, 40, 60, 80];
        let s = downscale_mean(&d, 4, 2, 2, 1);
        assert_eq!(s, vec![22, 52]);
    }

    fn solid(v: u8, tw: usize, th: usize) -> Vec<u8> {
        vec![v; tw * th]
    }

    /// 生成一张「每行一个亮度」的随机小图（模拟真实页面：行不重复、不周期）
    fn random_bands(tw: usize, th: usize, seed: &mut u32, lo: u32, hi: u32) -> Vec<u8> {
        let mut f = vec![0u8; tw * th];
        for y in 0..th {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = (lo + ((*seed >> 14) % (hi - lo))) as u8;
            for x in 0..tw {
                f[y * tw + x] = v;
            }
        }
        f
    }

    #[test]
    fn prefix_cut_skips_still_preroll() {
        // 前 3 张纯黑（安静），之后 4 张是不断变化的页面（在动）
        let (tw, th) = (16usize, 64usize);
        let mut all = Vec::new();
        for _ in 0..3 {
            all.extend_from_slice(&solid(10, tw, th));
        }
        let mut st = 9999u32;
        for _ in 0..4 {
            let f = random_bands(tw, th, &mut st, 40, 200);
            all.extend_from_slice(&f);
        }
        let frames: Vec<u32> = vec![0, 100, 200, 300, 400, 500, 600];
        assert_eq!(prefix_cut(&all, &frames, tw, th, 0.45), Some(200));
    }

    #[test]
    fn prefix_cut_keeps_scrolling_video() {
        // 全程都在滚（每对都差很多）：没有安静前缀，不跳
        let (tw, th) = (16usize, 64usize);
        let mut all = Vec::new();
        let mut st = 4321u32;
        for _ in 0..6 {
            let f = random_bands(tw, th, &mut st, 30, 220);
            all.extend_from_slice(&f);
        }
        let frames: Vec<u32> = vec![0, 100, 200, 300, 400, 500];
        assert_eq!(prefix_cut(&all, &frames, tw, th, 0.45), None);
    }

    #[test]
    fn prefix_cut_needs_motion_after_cut() {
        // 前 2 张黑、后面也是纯白静止：切过去没在滚，不该跳
        let (tw, th) = (16usize, 64usize);
        let mut all = Vec::new();
        for _ in 0..2 {
            all.extend_from_slice(&solid(10, tw, th));
        }
        for _ in 0..4 {
            all.extend_from_slice(&solid(240, tw, th));
        }
        let frames: Vec<u32> = vec![0, 100, 200, 300, 400, 500];
        assert_eq!(prefix_cut(&all, &frames, tw, th, 0.45), None);
    }

    #[test]
    fn prefix_cut_respects_max_skip() {
        // 硬切点在后段（超过 45% 上限）：不跳
        let (tw, th) = (16usize, 64usize);
        let mut all = Vec::new();
        let mut st = 777u32;
        let quiet = random_bands(tw, th, &mut st, 40, 120);
        for _ in 0..6 {
            all.extend_from_slice(&quiet);
        }
        for _ in 0..3 {
            all.extend_from_slice(&random_bands(tw, th, &mut st, 30, 220));
        }
        let frames: Vec<u32> = vec![0, 100, 200, 300, 400, 500, 600, 700, 800];
        // 切点在 frames[6]=600，占全段 75% > 45%
        assert_eq!(prefix_cut(&all, &frames, tw, th, 0.45), None);
    }
}
