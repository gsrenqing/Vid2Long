//! 多块模板匹配投票：专治「规则宫格」的周期性错锁。
//!
//! 整幅匹配与行剖面对「每个格子长得一模一样」的内容没有分辨力——锁到相邻格
//! （差一个格距）和锁到正确位置，残差几乎相同，margin 接近 0，误差分不出来。
//! 但每个格子里图标的花纹不同：取若干个小块各自匹配，只有**锁对了**位置时
//! 这些块才会给出一致答案。
//!
//! 移植自 v1.2 `core.py::_block_offset`（down=2、min_agree=4、9 个采样位置、
//! 中位数 + 4px 容差投票）。与 v1.2 的差异只有两处，都是性能考量：
//! 1. 先用「行和向量」粗筛候选 dy，再对少量候选做全精度 NCC（v1.2 用
//!    `cv2.matchTemplate` 的 FFT 路径，纯 Rust 暴力卷积太慢）；
//! 2. 横向只搜 ±2px（内容本应纯竖直运动），v1.2 搜全图宽度。

use crate::profile::GrayView;

/// 一块模板的投票结果。
#[derive(Clone, Copy, Debug)]
pub struct BlockVote {
    /// 位移（像素，正数=内容向上走），已还原到原分辨率
    pub shift: f32,
    /// 投票一致的块数
    pub agree: usize,
    /// 一致块的平均归一化相关峰值
    pub peak: f32,
}

/// 面积平均降采样（等价 `cv2.INTER_AREA` 的简化版：整数倍时退化为块平均）。
/// 常见情形（宽高都是 `down` 的整数倍）走无分支的快路径。
fn downscale(v: &GrayView<'_>, down: usize) -> (Vec<u8>, usize, usize) {
    let sw = (v.w / down).max(1);
    let sh = (v.h / down).max(1);
    let mut out = vec![0u8; sw * sh];
    let inv = 1.0f32 / (down * down) as f32;
    if down <= 4 && v.w % down == 0 && v.h % down == 0 {
        for y in 0..sh {
            for x in 0..sw {
                let mut acc = 0u32;
                for dy in 0..down {
                    let base = (y * down + dy) * v.w + x * down;
                    for dx in 0..down {
                        acc += v.data[base + dx] as u32;
                    }
                }
                out[y * sw + x] = (acc as f32 * inv).round().min(255.0) as u8;
            }
        }
        return (out, sw, sh);
    }
    for y in 0..sh {
        for x in 0..sw {
            let mut acc = 0u32;
            for dy in 0..down {
                let sy = y * down + dy;
                if sy >= v.h {
                    break;
                }
                let base = sy * v.w + x * down;
                for dx in 0..down {
                    if x * down + dx < v.w {
                        acc += v.data[base + dx] as u32;
                    }
                }
            }
            out[y * sw + x] = (acc as f32 * inv).round().min(255.0) as u8;
        }
    }
    (out, sw, sh)
}

/// 块内均值与标准差。
fn stats(img: &[u8], w: usize, x0: usize, y0: usize, bw: usize, bh: usize) -> (f32, f32) {
    let n = (bw * bh) as f32;
    let mut s = 0f64;
    let mut s2 = 0f64;
    for y in 0..bh {
        let base = (y0 + y) * w + x0;
        for x in 0..bw {
            let v = img[base + x] as f64;
            s += v;
            s2 += v * v;
        }
    }
    let mean = s / n as f64;
    let var = (s2 / n as f64) - mean * mean;
    (mean as f32, var.max(0.0).sqrt() as f32)
}

/// 归一化互相关（TM_CCOEFF_NORMED 等价）：
/// `Σ(a-ā)(b-b̄) / sqrt(Σ(a-ā)² · Σ(b-b̄)²)`。
///
/// 单遍整数累加：均值、方差、协方差一起算完，避免两遍扫描外加 f64 往返
/// （这是每次投票里最热的一段，9 块 × 十几个候选）。
#[allow(clippy::too_many_arguments)]
fn ncc_at(
    a: &[u8],
    b: &[u8],
    w: usize,
    ax0: usize,
    ay0: usize,
    bx0: usize,
    by0: usize,
    bw: usize,
    bh: usize,
) -> f32 {
    let n = (bw * bh) as u64;
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for y in 0..bh {
        let ra = (ay0 + y) * w + ax0;
        let rb = (by0 + y) * w + bx0;
        for x in 0..bw {
            let va = a[ra + x] as u64;
            let vb2 = b[rb + x] as u64;
            sa += va;
            sb += vb2;
            saa += va * va;
            sbb += vb2 * vb2;
            sab += va * vb2;
        }
    }
    let nf = n as f64;
    let da = saa as f64 - sa as f64 * sa as f64 / nf;
    let db = sbb as f64 - sb as f64 * sb as f64 / nf;
    let num = sab as f64 - sa as f64 * sb as f64 / nf;
    let den = (da.max(0.0) * db.max(0.0)).sqrt();
    if den < 1e-9 {
        0.0
    } else {
        (num / den) as f32
    }
}

/// 9 个采样位置各投一票，返回一致位移。
///
/// `down` 与 v1.2 一致取 2。内部只要求 3 块同意（9 个位置里有 2~3 个常常落在纯色上\n/// 被跳过）；调用方再按 `agree` / `peak` 决定「改写」还是「仅抬升置信度」。
pub fn block_offset(prev: &GrayView<'_>, cur: &GrayView<'_>, max_shift: i32, down: usize) -> Option<BlockVote> {
    block_offset_ext(prev, cur, max_shift, down, None)
}

/// 同 `block_offset`，但可以把每块的投票明细写进 `log`（开发期调参用）。
pub fn block_offset_ext(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    down: usize,
    mut log: Option<&mut Vec<String>>,
) -> Option<BlockVote> {
    macro_rules! note {
        ($($arg:tt)*) => {
            if let Some(l) = log.as_deref_mut() {
                l.push(format!($($arg)*));
            }
        };
    }
    let down = down.max(1);
    let (a, sw, sh) = downscale(prev, down);
    let (b, _, _) = downscale(cur, down);
    if sh < 80 || sw < 120 {
        // v1.2 的门槛按原分辨率 h<80 / w<120 判；降采样后要折算回原尺寸
        if prev.h < 80 || prev.w < 120 {
            return None;
        }
    }
    let bw = (sw / 4).clamp(12, 96 / down);
    let bh = (sh / 3).clamp(12, 96 / down);
    if bw + 2 >= sw || bh + 2 >= sh {
        return None;
    }
    let xs = [0.14f32, 0.42, 0.70];
    let ys = [0.18f32, 0.46, 0.74];
    let tol = (2 * down) as f32;
    let dy_lim = ((max_shift as f32 / down as f32).ceil() as i32).max(1);

    let mut ds: Vec<f32> = Vec::with_capacity(9);
    let mut peaks: Vec<f32> = Vec::with_capacity(9);
    // 按列条带循环：`x0` 只跟 `fx` 有关，所以 b 的列剖面每个条带只需算一次
    // （原先嵌在 9 个块里各算一遍，纯浪费 3 倍）。
    for fx in xs {
        let x0 = ((sw as f32 * fx) as usize).min(sw - bw);
        let mut b_band = vec![0f32; sh];
        for y in 0..sh {
            let base = y * sw + x0;
            let mut s = 0u32;
            for x in 0..bw {
                s += b[base + x] as u32;
            }
            b_band[y] = s as f32 / bw as f32;
        }
        for fy in ys {
            let y0 = ((sh as f32 * fy) as usize).min(sh - bh);
            let (_, sd) = stats(&a, sw, x0, y0, bw, bh);
            if sd < 6.0 {
                note!("块 ({x0},{y0}) 纯色 sd={sd:.1}，跳过");
                continue; // 纯色块没有信息
            }
            // 粗筛：用「块内每行均值」这条 1D 带剖面扫竖直候选（成本 O(bh) 每候选），
            // 取最好的几个再上全精度 2D NCC。直接用 2D NCC 扫全部候选要 2000 次
            // × 2304 像素，那是几十毫秒，不能放进每帧路径。
            let mut a_band = vec![0f32; bh];
            for y in 0..bh {
                let base = (y0 + y) * sw + x0;
                let mut s = 0u32;
                for x in 0..bw {
                    s += a[base + x] as u32;
                }
                a_band[y] = s as f32 / bw as f32;
            }
            let mut cand: Vec<(f32, i32)> = Vec::with_capacity(2 * dy_lim as usize + 1);
            for dy in -dy_lim..=dy_lim {
                let by = y0 as i32 - dy;
                if by < 0 || by as usize + bh > sh {
                    continue;
                }
                let mut e = 0f32;
                for y in 0..bh {
                    e += (a_band[y] - b_band[by as usize + y]).abs();
                }
                cand.push((e, dy));
            }
            if cand.is_empty() {
                continue;
            }
            cand.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut peak = f32::NEG_INFINITY;
            let mut best_dy = 0i32;
            for &(_, dy) in cand.iter().take(4) {
                let by = y0 as i32 - dy;
                if by < 0 || by as usize + bh > sh {
                    continue;
                }
                for dx in -1..=1i32 {
                    let bx = x0 as i32 + dx;
                    if bx < 0 || bx as usize + bw > sw {
                        continue;
                    }
                    let v = ncc_at(&a, &b, sw, x0, y0, bx as usize, by as usize, bw, bh);
                    if v > peak {
                        peak = v;
                        best_dy = dy;
                    }
                }
            }
            let (peak, dy) = (peak, best_dy);
            let d = dy as f32 * down as f32;
            note!("块 ({x0},{y0}) sd={sd:.1} peak={peak:.3} dy={dy} → d={d:.1}");
            if peak < 0.45 || d.abs() > max_shift as f32 {
                continue;
            }
            ds.push(d);
            peaks.push(peak);
        }
    }

    note!("投票数 {} : ds={:?} peaks={:?}", ds.len(), ds, peaks);
    if ds.len() < 3 {
        return None;
    }
    // 中位数 + 容差投票
    let mut sorted = ds.clone();
    sorted.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    let med = sorted[sorted.len() / 2];
    let agree: Vec<usize> = (0..ds.len()).filter(|&i| (ds[i] - med).abs() <= tol).collect();
    note!("中位数 {med:.1}，一致块 {}/{}", agree.len(), ds.len());
    if agree.len() < 3 {
        return None;
    }
    let mut vals: Vec<f32> = agree.iter().map(|&i| ds[i]).collect();
    vals.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    let shift = vals[vals.len() / 2];
    let peak = agree.iter().map(|&i| peaks[i]).sum::<f32>() / agree.len() as f32;
    Some(BlockVote {
        shift,
        agree: agree.len(),
        peak,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一张「规则宫格 + 每格花纹不同」的图：整幅剖面在格距整数倍上完全等价，
    /// 只有看块内花纹才能定出真实位移。
    fn grid_image(w: usize, h: usize, cell: usize, shift_rows: usize) -> (Vec<u8>, Vec<u8>) {
        let mut base = vec![200u8; w * h];
        for by in 0..(h / cell) {
            for bx in 0..(w / cell) {
                // 每格固定位置画一条竖条（格距整齐），再叠一条随格号变化的斜纹
                let cxk = bx * cell + cell / 2;
                for y in (by * cell + 4)..(by * cell + cell - 4) {
                    base[y * w + cxk] = 30;
                }
                let pat = ((bx * 7 + by * 13) % 5) as usize + 1;
                for i in 0..(cell / 2 - 2) {
                    let x = bx * cell + 4 + i;
                    let y = by * cell + 4 + ((i * pat) % (cell - 8));
                    base[y * w + x] = 60;
                }
            }
        }
        // cur = base 整体上移 shift_rows（内容向上走），底部补固定灰
        let mut cur = vec![200u8; w * h];
        for y in 0..(h - shift_rows) {
            let sy = y + shift_rows;
            cur[y * w..(y + 1) * w].copy_from_slice(&base[sy * w..(sy + 1) * w]);
        }
        (base, cur)
    }

    #[test]
    fn votes_through_periodic_grid() {
        let (a, b) = grid_image(640, 900, 120, 37);
        let av = GrayView { data: &a, w: 640, h: 900 };
        let bv = GrayView { data: &b, w: 640, h: 900 };
        let v = block_offset(&av, &bv, 400, 2).expect("宫格内容应能投票出结果");
        assert!(
            (v.shift - 37.0).abs() <= 4.0,
            "位移应为 37（±4），实际 {}，agree={} peak={:.3}",
            v.shift,
            v.agree,
            v.peak
        );
        assert!(v.agree >= 4);
    }

    #[test]
    fn rejects_flat_content() {
        let a = vec![128u8; 400 * 400];
        let b = vec![128u8; 400 * 400];
        let av = GrayView { data: &a, w: 400, h: 400 };
        let bv = GrayView { data: &b, w: 400, h: 400 };
        assert!(block_offset(&av, &bv, 100, 2).is_none());
    }
}
