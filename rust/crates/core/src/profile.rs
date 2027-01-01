//! 一维行剖面与位移估计内核（W1 最小可用版）。
//!
//! v1.2 的 `_match_offset` 用「三带 NCC / 加权行剖面 / 相位相关 / 二维粗搜」四路候选
//! 再加二维失配择优，约 120 行 numpy。W2 会把它整体迁过来；W1 先落地坐标约定与
//! 加权剖面 + 降采样二维复核，确保「合成帧验数学」这一步真的能验出对错。
//!
//! 符号约定（`types.rs` 顶部）：`s > 0` 表示 `cur[y] ≈ prev[y + s]`，内容向上走。

/// 5 抽头高斯（1/16·[1,4,6,4,1]），只沿 y 方向，对应 v1.2 的 `GaussianBlur(gray,(1,5),0)`。
///
/// 注意：产品路径上不要用它再求和（那样是 `w×h` 次跨行的缓存不友好访问，实测
/// 1080×1920 单帧就要 3~4 ms）。`row_profile` 走的是「先按行求和、再对 1D 行和
/// 做同样的 5 抽头模糊」——数学上完全等价（纵向模糊与横向求和可交换），
/// 复杂度从 `O(w·h)` 的跨行访问降到 `O(w·h)` 连续访问 + `O(h)`。
pub fn blur_rows(data: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    if h == 0 || w == 0 {
        return out;
    }
    for x in 0..w {
        for y in 0..h {
            let g = |dy: i32| -> f32 {
                let yy = y as i32 + dy;
                if yy < 0 {
                    data[x] as f32
                } else if yy >= h as i32 {
                    data[(h - 1) * w + x] as f32
                } else {
                    data[yy as usize * w + x] as f32
                }
            };
            let v = g(-2) + 4.0 * g(-1) + 6.0 * g(0) + 4.0 * g(1) + g(2);
            out[y * w + x] = v / 16.0;
        }
    }
    out
}

/// 行剖面：每行均值再做 5 抽头纵向模糊。
///
/// 等价于「先 5 抽头纵向模糊再取行均值」，但先求和能让内存访问全程连续：
/// `profile[y] = (r[y-2] + 4r[y-1] + 6r[y] + 4r[y+1] + r[y+2]) / 16 / w`，
/// 其中 `r[y]` 是第 y 行像素和。
pub fn row_profile(data: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut p = vec![0f32; h];
    if w == 0 || h == 0 {
        return p;
    }
    let mut rsum = vec![0f64; h];
    for y in 0..h {
        let row = &data[y * w..(y + 1) * w];
        let mut acc = 0u64;
        for &v in row {
            acc += v as u64;
        }
        rsum[y] = acc as f64;
    }
    let at = |y: i32| -> f64 {
        if y < 0 {
            rsum[0]
        } else if y as usize >= h {
            rsum[h - 1]
        } else {
            rsum[y as usize]
        }
    };
    let inv = 1.0 / (16.0 * w as f64);
    for y in 0..h {
        let v = at(y as i32 - 2)
            + 4.0 * at(y as i32 - 1)
            + 6.0 * at(y as i32)
            + 4.0 * at(y as i32 + 1)
            + at(y as i32 + 2);
        p[y] = (v * inv) as f32;
    }
    p
}

/// 行活动度：相邻两行平均绝对差。用来给剖面加权（空白行不参与投票），
/// 也是后面固定条判定要用的量（`_row_activity`）。
pub fn row_activity(data: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut act = vec![0f32; h];
    if h < 2 || w == 0 {
        return act;
    }
    for y in 0..h - 1 {
        let mut acc = 0u64;
        let a = &data[y * w..(y + 1) * w];
        let b = &data[(y + 1) * w..(y + 2) * w];
        for i in 0..w {
            acc += (a[i] as i32 - b[i] as i32).unsigned_abs() as u64;
        }
        act[y] = acc as f32 / w as f32;
    }
    act[h - 1] = act[h - 2];
    act
}

/// 剖面在位移 `s` 处的加权平均绝对差。`s` 可为负。
pub fn profile_error(p_prev: &[f32], p_cur: &[f32], s: i32, weight: Option<&[f32]>) -> f32 {
    let n = p_prev.len().min(p_cur.len());
    let si = s as i64;
    if si.abs() as usize >= n.saturating_sub(8) {
        return f32::INFINITY;
    }
    let (a, b, ww): (usize, usize, (usize, usize)) = if si >= 0 {
        (si as usize, 0, (si as usize, 0))
    } else {
        (0, (-si) as usize, (0, (-si) as usize))
    };
    let len = n - (si.unsigned_abs() as usize);
    if len < 8 {
        return f32::INFINITY;
    }
    let mut num = 0f64;
    let mut den = 0f64;
    for i in 0..len {
        let d = (p_prev[a + i] - p_cur[b + i]).abs() as f64;
        let wgt = match weight {
            Some(wt) if wt.len() >= n => {
                let w1 = wt[ww.0 + i].max(0.0) as f64;
                let w2 = wt[ww.1 + i].max(0.0) as f64;
                (w1.min(w2)) + 1e-3
            }
            _ => 1.0,
        };
        num += d * wgt;
        den += wgt;
    }
    if den <= 0.0 {
        return f32::INFINITY;
    }
    (num / den) as f32
}

/// 一块灰度图（源方向）。
pub struct GrayView<'a> {
    pub data: &'a [u8],
    pub w: usize,
    pub h: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct ShiftEstimate {
    /// 位移（像素，可为负，带亚像素分量）
    pub s: f32,
    /// 0~1，越大越可信
    pub conf: f32,
    /// 该位移下的二维重叠失配（RMS 灰度差）
    pub resid: f32,
    /// 是否由小块投票改写了结果（周期宫格误锁的痕迹，供诊断）
    pub via_block: bool,
}

/// 剖面按 `k` 行合并（盒式平均）。粗搜用，把 O(h) 的候选评估压到 O(h/k)。
fn decimate(p: &[f32], k: usize) -> Vec<f32> {
    if k <= 1 {
        return p.to_vec();
    }
    let m = p.len() / k;
    let mut out = Vec::with_capacity(m);
    let inv = 1.0 / k as f32;
    for i in 0..m {
        let mut s = 0.0f32;
        for j in 0..k {
            s += p[i * k + j];
        }
        out.push(s * inv);
    }
    out
}

/// 归一化活动度权重：低于中位数的行压到 0.2，避免大片纯色把剖面拉平。
///
/// 产品路径上用 `crate::analyze` 的时间维活动度（`RowStats::act`）当权重，
/// 这个函数只给单测造一个「不依赖视频统计」的等价权重。
#[cfg(test)]
fn weights_from(act: &[f32], h: usize) -> Vec<f32> {
    if act.len() < h {
        return vec![1.0; h];
    }
    let mut sorted: Vec<f32> = act[..h].to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = sorted[sorted.len() / 2].max(1e-3);
    act[..h]
        .iter()
        .map(|&a| (a / med).clamp(0.2, 1.0))
        .collect()
}

/// 零均值归一化互相关（NCC），在重叠区抽样计算。
///
/// 为什么置信度不能只看绝对 RMS：滚动内容每帧都在换，重叠区里的真实差异
/// （新内容、编码噪声）会把 RMS 顶到 30 上下，而错误位移的 RMS 也就 40 ——
/// 用 `1 - rms/30` 这种绝对口径，真素材会全被判成低置信度（实测手机录屏
/// 每一步 conf≈0.50，被判门限 0.55 全部丢弃，而位移其实是对的）。
/// NCC 只看「形状是否跟着一起平移」，与对比度、噪声水平无关。
#[doc(hidden)]
pub fn ncc_2d(a: &[u8], b: &[u8], w: usize, h: usize, s: i32) -> f32 {
    let si = s as i64;
    if si.unsigned_abs() as usize >= h.saturating_sub(8) {
        return 0.0;
    }
    let len = h - si.unsigned_abs() as usize;
    if len < 8 {
        return 0.0;
    }
    let (ra, rb) = if si >= 0 {
        (si as usize, 0usize)
    } else {
        (0usize, (-si) as usize)
    };
    let row_step = ((h / 400).max(1)).min(4);
    let col_step = ((w / 400).max(1)).min(4);

    // 整数累加：u64 足够（230k 像素 × 255² ≈ 1.5e10），比 f64 逐像素快数倍，
    // 而且能被向量化。只有最后那步除法用浮点。
    let (mut n, mut sa, mut sb, mut saa, mut sbb, mut sab) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut y = 0usize;
    while y < len {
        let oa = (ra + y) * w;
        let ob = (rb + y) * w;
        let mut x = 0usize;
        while x < w {
            let va = a[oa + x] as u64;
            let vb = b[ob + x] as u64;
            n += 1;
            sa += va;
            sb += vb;
            saa += va * va;
            sbb += vb * vb;
            sab += va * vb;
            x += col_step;
        }
        y += row_step;
    }
    if n < 8 {
        return 0.0;
    }
    let nf = n as f64;
    let cov = sab as f64 - sa as f64 * (sb as f64) / nf;
    let va = saa as f64 - (sa as f64) * (sa as f64) / nf;
    let vb = sbb as f64 - (sb as f64) * (sb as f64) / nf;
    if va <= 1e-6 || vb <= 1e-6 {
        return 0.0;
    }
    (cov / (va * vb).sqrt()) as f32
}

// ---------------------------------------------------------------- 多候选仲裁
//
// v1.2 `_match_offset` 的四路候选：三带 NCC / 加权行剖面 / 相位相关 / 二维粗搜，
// 再统一用二维重叠失配择优。缺哪一路，都会在某一类素材上崩：
//   行剖面快，但把左右结构压掉 —— 桌面图标宫格「按行重复」，剖面锁到隔壁行；
//   三带 NCC 抗运动模糊和明暗漂移，但只在 1/4 尺寸上做，量化到 4px；
//   二维粗搜能分辨「行距整数倍」的错锁，也能在 s<0 时取到负值；
//   共识聚类（三路指到同一处 ±2.5px）专门纠二维核验的量化误差。
// W2 之前只有「剖面 + 二维 NCC 复核」，test001 全片只到 1709 行，根因就在这里。

fn median_f(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[v.len() / 2]
}

/// 盒式降采样（面积平均）。输出尺寸至少 24，且不大于输入。
#[doc(hidden)]
pub fn box_down(data: &[u8], w: usize, h: usize, sc: usize) -> (Vec<u8>, usize, usize) {
    let sc = sc.max(1);
    let tw = (w / sc).max(24).min(w.max(1));
    let th = (h / sc).max(24).min(h.max(1));
    if tw == 0 || th == 0 {
        return (Vec::new(), 0, 0);
    }
    let mut out = vec![0u8; tw * th];
    for j in 0..th {
        let y0 = j * h / th;
        let y1 = (((j + 1) * h) / th).max(y0 + 1).min(h);
        for i in 0..tw {
            let x0 = i * w / tw;
            let x1 = (((i + 1) * w) / tw).max(x0 + 1).min(w);
            let mut acc = 0u32;
            let mut n = 0u32;
            for y in y0..y1 {
                let row = &data[y * w..y * w + w];
                for &v in &row[x0..x1] {
                    acc += v as u32;
                    n += 1;
                }
            }
            out[j * tw + i] = if n > 0 { (acc / n) as u8 } else { 0 };
        }
    }
    (out, tw, th)
}

/// 把逐行权重按同样的盒式规则压到 `th` 行。
fn rows_down(wt: &[f32], h: usize, th: usize) -> Vec<f32> {
    let mut out = vec![1f32; th];
    if h == 0 || th == 0 || wt.len() < h {
        return out;
    }
    for j in 0..th {
        let y0 = j * h / th;
        let y1 = (((j + 1) * h) / th).max(y0 + 1).min(h);
        let mut acc = 0f32;
        for y in y0..y1 {
            acc += wt[y];
        }
        out[j] = acc / (y1 - y0) as f32;
    }
    out
}

/// 二维重叠失配（降采样图上），按行权重加权。`s` 可为负。
///
/// 与行剖面的区别：这里保留左右结构，所以「行距整数倍」的错锁会真的失配变大。
#[doc(hidden)]
pub fn pixel_error_2d(
    a: &[u8],
    b: &[u8],
    w: usize,
    h: usize,
    s: i32,
    wrow: Option<&[f32]>,
) -> f32 {
    let si = s as i64;
    if si.unsigned_abs() as usize >= h.saturating_sub(3) || w == 0 {
        return f32::INFINITY;
    }
    let len = h - si.unsigned_abs() as usize;
    if len < 3 {
        return f32::INFINITY;
    }
    let (ra, rb) = if si >= 0 {
        (si as usize, 0usize)
    } else {
        (0usize, (-si) as usize)
    };
    let (mut num, mut den) = (0u64, 0u64);
    for y in 0..len {
        let oa = (ra + y) * w;
        let ob = (rb + y) * w;
        let mut acc = 0u64;
        for x in 0..w {
            acc += (a[oa + x] as i32 - b[ob + x] as i32).unsigned_abs() as u64;
        }
        let wgt = match wrow {
            Some(vv) if vv.len() >= h => {
                let w1 = vv[ra + y].max(0.0) as f64;
                let w2 = vv[rb + y].max(0.0) as f64;
                ((w1.min(w2)) * 1000.0) as u64
            }
            _ => 1000,
        };
        num += acc * wgt;
        den += wgt * w as u64;
    }
    if den == 0 {
        return f32::INFINITY;
    }
    num as f32 / den as f32
}

/// 含 0、含负值的全范围二维粗搜。
#[doc(hidden)]
pub fn pixel_search_2d(
    a: &[u8],
    b: &[u8],
    w: usize,
    h: usize,
    max_s: i32,
    wrow: Option<&[f32]>,
) -> (f32, i32) {
    let mut best = (f32::INFINITY, 0i32);
    for s in -max_s..=max_s {
        let e = pixel_error_2d(a, b, w, h, s, wrow);
        if e < best.0 {
            best = (e, s);
        }
    }
    best
}

/// 单条带 NCC：在 `b` 的 `y0 ± max_s` 内找 `a[y0..y0+band]`，返回 (位移, 峰值)。
fn ncc_band(
    a: &[u8],
    b: &[u8],
    w: usize,
    h: usize,
    band: usize,
    max_s: i32,
    y0: usize,
) -> (i32, f32) {
    let band = band.min(h);
    if band == 0 || h < band + 2 {
        return (y0 as i32, 0.0);
    }
    let y0 = y0.min(h - band);
    let col_step = ((w / 90).max(1)).min(4);
    // 行抽样：条带够高时隔行取（NCC 在 30 行上依旧稳，成本直接减半）。
    // 这是「窗口必须满幅」之后唯一能压成本的地方。
    let row_step = if band >= 24 { 2 } else { 1 };
    let (mut n, mut sa, mut saa) = (0u64, 0u64, 0u64);
    for dy in (0..band).step_by(row_step) {
        let off = (y0 + dy) * w;
        let mut x = 0usize;
        while x < w {
            let v = a[off + x] as u64;
            n += 1;
            sa += v;
            saa += v * v;
            x += col_step;
        }
    }
    if n < 8 {
        return (y0 as i32, 0.0);
    }
    let nf = n as f64;
    let va = saa as f64 - sa as f64 * sa as f64 / nf;
    if va <= 1e-6 {
        return (y0 as i32, 0.0);
    }
    let lo = (y0 as i32 - max_s).max(0);
    let hi = ((y0 as i32 + max_s).min(h as i32 - band as i32)).max(0);
    let mut best = (0.0f64, y0 as i32);
    for k in lo..=hi {
        let (mut sb, mut sbb, mut sab) = (0u64, 0u64, 0u64);
        for dy in (0..band).step_by(row_step) {
            let oa = (y0 + dy) * w;
            let ob = (k as usize + dy) * w;
            let mut x = 0usize;
            while x < w {
                let vacu = a[oa + x] as u64;
                let vb = b[ob + x] as u64;
                sb += vb;
                sbb += vb * vb;
                sab += vacu * vb;
                x += col_step;
            }
        }
        let vb2 = sbb as f64 - sb as f64 * sb as f64 / nf;
        if vb2 <= 1e-6 {
            continue;
        }
        let cov = sab as f64 - sa as f64 * sb as f64 / nf;
        let v = cov / (va * vb2).sqrt();
        if v > best.0 {
            best = (v, k as i32);
        }
    }
    (y0 as i32 - best.1, best.0 as f32)
}

/// 三条带 NCC 投票（1/4 尺寸）：`prev`/`cur` 版，内部自己降采样。
/// 主路径请用 `band_ncc_grid` 复用外面已经算好的降采样图，省两次全幅降采样。
#[doc(hidden)]
pub fn band_ncc_offset(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    weight: Option<&[f32]>,
) -> Option<(f32, f32)> {
    let w = prev.w.min(cur.w);
    let h = prev.h.min(cur.h);
    if h < 48 || w < 64 {
        return None;
    }
    let (a, tw, th) = box_down(prev.data, w, h, 4);
    let (b, _, _) = box_down(cur.data, w, h, 4);
    if tw == 0 || th < 24 {
        return None;
    }
    let wd = weight
        .filter(|wt| wt.len() >= h)
        .map(|wt| rows_down(wt, h, th));
    band_ncc_grid(&a, &b, tw, th, (max_shift / 4).max(4), wd.as_deref(), 4.0)
}

/// 三条带 NCC 投票（已在网格 `tw×th` 上）。返回 (原分辨率位移, 置信度)；
/// 条带按纹理密度挑，避开空白区。`scale` 是网格到原分辨率的倍数。
///
/// `max_s` 是**网格单位**的搜索半径。剖面候选通常已经把位置圈到几十像素以内，
/// 调用方把窗口收窄后成本随窗口线性下降（满幅 ±400 时这里是 201 个偏移 ×3 条带，
/// 实测 5.7 ms/对，是全流程最大的一笔）。
#[doc(hidden)]
pub fn band_ncc_grid(
    a: &[u8],
    b: &[u8],
    tw: usize,
    th: usize,
    max_s: i32,
    weight_ds: Option<&[f32]>,
    scale: f32,
) -> Option<(f32, f32)> {
    if tw == 0 || th < 24 || tw < 64 {
        return None;
    }
    let band = (th / 8).max(12).min(th);

    // 行纹理密度：相邻两行差的绝对值行均值（代替 Sobel，等价于只看纵向梯度）
    let mut edge = vec![0f32; th];
    for y in 0..th {
        let y1 = (y + 1).min(th - 1);
        let y0 = y.saturating_sub(1);
        let mut acc = 0u64;
        for x in 0..tw {
            acc += (a[y1 * tw + x] as i32 - a[y0 * tw + x] as i32).unsigned_abs() as u64;
        }
        edge[y] = acc as f32 / tw as f32;
    }
    if let Some(wd) = weight_ds {
        if wd.len() >= th {
            for y in 0..th {
                edge[y] *= 0.10 + 0.90 * wd[y].clamp(0.0, 1.0);
            }
        }
    }

    // 起带位置的滑窗和 = 该条带的纹理总量
    let n_pos = th.saturating_sub(band) + 1;
    if n_pos == 0 {
        return None;
    }
    let mut score = vec![0f32; n_pos];
    let mut run = 0f32;
    for &e in edge.iter().take(band) {
        run += e;
    }
    score[0] = run;
    for i in 1..n_pos {
        run += edge[i + band - 1] - edge[i - 1];
        score[i] = run;
    }
    let mut order: Vec<usize> = (0..n_pos).collect();
    order.sort_by(|&x, &y| score[y].partial_cmp(&score[x]).unwrap_or(std::cmp::Ordering::Equal));
    let mut starts: Vec<usize> = Vec::with_capacity(3);
    for y0 in order {
        if starts.iter().all(|&c| (c as i32 - y0 as i32).abs() > band as i32) {
            starts.push(y0);
        }
        if starts.len() >= 3 {
            break;
        }
    }
    if starts.is_empty() {
        return None;
    }

    let mut votes: Vec<(i32, f32)> = starts
        .iter()
        .map(|&y0| ncc_band(&a, &b, tw, th, band, max_s, y0))
        .collect();
    votes.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap_or(std::cmp::Ordering::Equal));
    let (base_d, base_peak) = votes[0];
    if base_peak < 0.35 {
        return Some((base_d as f32 * scale, base_peak * 0.5));
    }
    let agree: Vec<(i32, f32)> = votes
        .iter()
        .copied()
        .filter(|v| (v.0 - base_d).abs() <= 2)
        .collect();
    if agree.len() == 1 && votes.len() >= 3 {
        // 只有一条带支持，且第二条同样强、位置又不同 → 明显有歧义
        if votes[1].1 > base_peak * 0.9 && (votes[1].0 - base_d).abs() > 2 {
            return Some((base_d as f32 * scale, base_peak * 0.45));
        }
    }
    let mut ds: Vec<f32> = agree.iter().map(|v| v.0 as f32).collect();
    let d = if ds.is_empty() {
        base_d as f32
    } else {
        median_f(&mut ds)
    };
    let mut conf = if agree.is_empty() {
        base_peak
    } else {
        agree.iter().map(|v| v.1).sum::<f32>() / agree.len() as f32
    };
    if agree.len() >= 2 {
        conf = (conf + 0.15).min(1.0);
    }
    Some((d * scale, conf))
}

/// 加权行剖面的**多个**局部极小（4 行合并粗搜定位 → 原分辨率 ±5 精修去重）。
///
/// 为什么返回一组而不是一个：强周期画面（37 行一条带、185 行一循环这类）在
/// 4 行合并后到处都是几乎等深的坑，只取全局最小会一头扎进隔壁格——实测真值
/// -9 的用例，粗搜全局最小是 +28（错了一个循环），真值根本没被看一眼。
/// 把候选摊开交给二维/块投票去裁决，才是 v1.2 `_match_offset` 的正确形状。
#[doc(hidden)]
pub fn profile_minima(
    p_prev: &[f32],
    p_cur: &[f32],
    weight: Option<&[f32]>,
    limit: i32,
) -> Vec<(f32, i32)> {
    let co = 4usize;
    let pc_prev = decimate(p_prev, co);
    let pc_cur = decimate(p_cur, co);
    let wc = weight.map(|wt| decimate(wt, co));
    let limit_c = ((limit as usize) / co).max(1) as i32;
    let mut cerrs: Vec<f32> = Vec::with_capacity((2 * limit_c + 1) as usize);
    for s in -limit_c..=limit_c {
        cerrs.push(profile_error(&pc_prev, &pc_cur, s, wc.as_deref()));
    }
    let rad = co as i32 + 1;
    let mut mins: Vec<(f32, i32)> = Vec::new();
    for (i, &e) in cerrs.iter().enumerate() {
        let left = if i > 0 { cerrs[i - 1] } else { f32::INFINITY };
        let right = if i + 1 < cerrs.len() {
            cerrs[i + 1]
        } else {
            f32::INFINITY
        };
        if !(e <= left && e <= right) || !e.is_finite() {
            continue;
        }
        let s0 = (i as i32 - limit_c) * co as i32;
        let mut bs = s0;
        let mut be = f32::INFINITY;
        for s in (s0 - rad)..=(s0 + rad) {
            if s.abs() > limit {
                continue;
            }
            let ee = profile_error(p_prev, p_cur, s, weight);
            if ee < be {
                be = ee;
                bs = s;
            }
        }
        if be.is_finite() {
            mins.push((be, bs));
        }
    }
    mins.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen: Vec<i32> = Vec::with_capacity(6);
    mins.retain(|&(_, s)| {
        if seen.contains(&s) {
            false
        } else {
            seen.push(s);
            true
        }
    });
    mins.truncate(6);
    mins
}

/// 抛物线亚像素（±0.6 限幅，同 v1.2 `_subpixel`）。
fn subpixel_profile(p_prev: &[f32], p_cur: &[f32], s: i32, weight: Option<&[f32]>) -> f32 {
    let e1 = profile_error(p_prev, p_cur, s, weight);
    let e0 = profile_error(p_prev, p_cur, s - 1, weight);
    let e2 = profile_error(p_prev, p_cur, s + 1, weight);
    let den = e0 - 2.0 * e1 + e2;
    let mut out = s as f32;
    if den.abs() > 1e-6 {
        out += (0.5 * (e0 - e2) / den).clamp(-0.6, 0.6);
    }
    out
}

/// 共识聚类：≥`need` 个候选落在某个 ±`tol` 内就取它们的中位数（v1.2 `_consensus`）。
fn consensus(vals: &[f32], tol: f32, need: usize) -> Option<f32> {
    if vals.len() < need {
        return None;
    }
    let mut sorted: Vec<f32> = vals.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut best: Option<Vec<f32>> = None;
    for &v in &sorted {
        let grp: Vec<f32> = sorted
            .iter()
            .copied()
            .filter(|x| (x - v).abs() <= tol)
            .collect();
        if grp.len() >= need && best.as_ref().map_or(true, |b| grp.len() > b.len()) {
            best = Some(grp);
        }
    }
    best.map(|mut g| median_f(&mut g))
}

/// 主入口：估计 `cur` 相对 `prev` 的位移。
///
/// 流程：候选池（加权剖面多极小 / 三带 NCC / 二维粗搜）→ 回原分辨率用整幅 NCC
/// 裁决（剖面误差做同分与兜底）→ 共识抬置信度 → 小块投票改周期错锁。置信度由
/// 「整幅 NCC 绝对值」和「与次优候选的裕度」合成。
pub fn estimate_shift(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    weight: Option<&[f32]>,
) -> ShiftEstimate {
    estimate_shift_ext(prev, cur, max_shift, weight, None, None)
}

/// 带「方向倾向」的位移估计：`prefer` 取 -1 / 0 / +1，供拼接主循环把上一段的
/// 运动方向传进来，用来拆**镜像双胞胎**（见函数内部说明）。
pub fn estimate_shift_pref(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    weight: Option<&[f32]>,
    p_prev_in: Option<&[f32]>,
    p_cur_in: Option<&[f32]>,
    prefer: i32,
) -> ShiftEstimate {
    estimate_shift_full(prev, cur, max_shift, weight, p_prev_in, p_cur_in, prefer)
}

/// 同上，但允许调用方把**已经算过的行剖面**传进来。
///
/// 拼接主循环里 `prev` 的剖面上一轮已经算过（上一轮的 `cur`），传进来可以省
/// 一次全幅行剖面（1080×1920 上约 1~2 ms/对）。
pub fn estimate_shift_ext(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    weight: Option<&[f32]>,
    p_prev_in: Option<&[f32]>,
    p_cur_in: Option<&[f32]>,
) -> ShiftEstimate {
    estimate_shift_full(prev, cur, max_shift, weight, p_prev_in, p_cur_in, 0)
}

fn estimate_shift_full(
    prev: &GrayView<'_>,
    cur: &GrayView<'_>,
    max_shift: i32,
    weight: Option<&[f32]>,
    p_prev_in: Option<&[f32]>,
    p_cur_in: Option<&[f32]>,
    prefer: i32,
) -> ShiftEstimate {
    let p_prev_buf;
    let p_prev: &[f32] = match p_prev_in {
        Some(p) if p.len() == prev.h => p,
        _ => {
            p_prev_buf = row_profile(prev.data, prev.w, prev.h);
            &p_prev_buf
        }
    };
    let p_cur_buf;
    let p_cur: &[f32] = match p_cur_in {
        Some(p) if p.len() == cur.h => p,
        _ => {
            p_cur_buf = row_profile(cur.data, cur.w, cur.h);
            &p_cur_buf
        }
    };
    let h = p_prev.len().min(p_cur.len());
    let w = prev.w.min(cur.w);
    let limit = max_shift.min(h as i32 - 16).max(1);

    // ---- 候选 1：加权行剖面的多个局部极小 ----
    let prof_mins = profile_minima(&p_prev, &p_cur, weight, limit);
    let s_prof = prof_mins.first().map(|&(_, s)| s).unwrap_or(0);

    // ---- 降采样二维图：三带 NCC 与二维粗搜共用同一份（省掉两次全幅降采样）----
    let sc = ((prev.w as f32 / 180.0).round() as usize).max(2);
    let (sa, tw, th) = box_down(prev.data, prev.w, prev.h, sc);
    let (sb, _, _) = box_down(cur.data, cur.w, cur.h, sc);
    if tw == 0 || th < 24 || sa.len() != sb.len() || sa.is_empty() {
        return ShiftEstimate {
            s: s_prof as f32,
            conf: 0.3,
            resid: f32::INFINITY,
            via_block: false,
        };
    }
    let wsm = match weight {
        Some(wt) if wt.len() >= prev.h => Some(rows_down(wt, prev.h, th)),
        _ => None,
    };
    let max_s_ds = ((max_shift - 1) / sc as i32).max(2);

    // ---- 候选 2：三带 NCC（抗运动模糊与明暗漂移）----
    // 搜索窗按剖面候选的跨度收窄：候选彼此一致时窗只有几格，成本随之线性下降；
    // 候选分布散开（强周期画面上锁到不同格、或剖面几乎没给信息）时自动放开到满幅，
    // 保持它「独立救援」的角色。
    //
    // 网格尺度：三带投票靠「条带内行结构」说话，降到 1/6、1/7 就只剩十几个行样本，
    // 票会偏（实测 test001 从 2651 行掉到 2355）。所以它最多只降到 1/4——
    // 宽画面下额外做一次 1/4 降采样（两次约 0.6 ms），窄画面直接复用二维网格。
    let (lo_s, hi_s) = prof_mins.iter().fold((i32::MAX, i32::MIN), |(lo, hi), &(_, s)| {
        (lo.min(s), hi.max(s))
    });
    let spread = if prof_mins.is_empty() { max_shift } else { (hi_s - lo_s).max(0) };
    let _ = spread;
    // **窗口不能按剖面候选收窄**（试过，实测回退）：剖面在强周期画面上会
    // 「一致地锁错格」，4 个极小全挤在同一个错位置附近 → spread 很小 → 窗口一窄，
    // 三带 NCC 就再也看不到真位置（test001 这种一步跳 190~380px 的快速滚屏，
    // 窗口收到 112px 后总高从 2651 掉到 2355，低置信步从 25 涨到 30）。
    // 它本来就是「独立救援」手段，必须满幅。成本用行抽样压，不靠缩窗。
    let band_sc = sc.min(4);
    let bm_full = (max_shift / band_sc as i32).max(4);
    let ncc_c = if band_sc == sc {
        band_ncc_grid(&sa, &sb, tw, th, bm_full, wsm.as_deref(), sc as f32)
    } else {
        let (ba, btw, bth) = box_down(prev.data, prev.w, prev.h, band_sc);
        let (bb, btw2, bth2) = box_down(cur.data, cur.w, cur.h, band_sc);
        if btw == 0 || bth < 24 || btw != btw2 || bth != bth2 || ba.len() != bb.len() {
            None
        } else {
            let bwd = match weight {
                Some(wt) if wt.len() >= prev.h => Some(rows_down(wt, prev.h, bth)),
                _ => None,
            };
            band_ncc_grid(&ba, &bb, btw, bth, bm_full, bwd.as_deref(), band_sc as f32)
        }
    };

    // ---- 候选 3：降采样二维粗搜，也是「行距整数倍」错锁与横向漂移的分辨手段 ----
    let (_e_2d, s_2d) = pixel_search_2d(&sa, &sb, tw, th, max_s_ds, wsm.as_deref());

    // ---- 候选池：剖面多极小 + 三带 NCC + 二维粗搜 ----
    let mut pool: Vec<i32> = prof_mins.iter().take(4).map(|&(_, s)| s).collect();
    if let Some((d, _)) = ncc_c {
        pool.push(d.round() as i32);
    }
    pool.push(s_2d * sc as i32);
    let pool_f: Vec<f32> = pool.iter().map(|&s| s as f32).collect();

    // ---- 原分辨率裁决：整幅 NCC 定胜负，剖面误差做同分与兜底 ----
    // 为什么用 NCC 而不是二维失配：1/sc 的量化本身带着系统性偏差——sc=2 时
    // 「真值 3」只能被评成 4，凭空多出 1px 失配，而「错一个周期」的假位置恰好
    // 是 sc 的整数倍、不吃这笔罚分，于是错锁反而胜出（实测合成用例真值 3
    // 被判成 40、真值 -9 被判成 28）。回到原分辨率后，正确位置是逐像素相同的，
    // NCC 才是唯一能把它们分开的量。
    let rad = sc as i32 + 1;
    let refine_int = |center: i32| -> (i32, f32) {
        let mut bs = center;
        let mut be = profile_error(&p_prev, &p_cur, center, weight);
        for s in (center - rad).max(-limit)..=(center + rad).min(limit) {
            let e = profile_error(&p_prev, &p_cur, s, weight);
            if e < be {
                be = e;
                bs = s;
            }
        }
        (bs, be)
    };
    let mut best_ncc = f32::NEG_INFINITY;
    let mut s_pick = s_prof;
    let mut e_pick = f32::INFINITY;
    let mut e_min = f32::INFINITY;
    let mut s_emin = s_prof;
    let mut ncc_list: Vec<(i32, f32)> = Vec::with_capacity(pool.len());
    // 候选去重：剖面 4 个极小 + 三带 + 二维常常落在同一处，精修后差 ≤2px 的
    // 再算一遍原分辨率 NCC（1080×1920 上约 0.3 ms）纯属浪费。
    let mut tested: Vec<i32> = Vec::with_capacity(pool.len());
    for c in pool {
        let (s_r, e_p) = refine_int(c);
        if e_p < e_min {
            e_min = e_p;
            s_emin = s_r;
        }
        if tested.iter().any(|&t| (t - s_r).abs() <= 2) {
            continue;
        }
        tested.push(s_r);
        let nv = ncc_2d(prev.data, cur.data, w, h, s_r);
        ncc_list.push((s_r, nv));
        if nv > best_ncc + 1e-4 || ((nv - best_ncc).abs() <= 1e-4 && e_p < e_pick) {
            best_ncc = nv;
            s_pick = s_r;
            e_pick = e_p;
        }
    }
    // NCC 会被「大片平坦/慢变」抬起来（分母小、形状都对得上），剖面误差差太多
    // 说明这个位置的行结构就是不对，退回剖面最优。
    if e_pick > e_min * 1.5 + 1e-6 {
        s_pick = s_emin;
        best_ncc = ncc_2d(prev.data, cur.data, w, h, s_pick);
    }
    let mut s_f = subpixel_profile(&p_prev, &p_cur, s_pick, weight);

    // ---- 置信度：NCC 绝对值 + 与「离最优至少 8px」候选的裕度 ----
    let mut alt_ncc = 0.0f32;
    let mut has_alt = false;
    for &(s_r, nv) in &ncc_list {
        if (s_r - s_pick).abs() > 8 && nv > alt_ncc {
            alt_ncc = nv;
            has_alt = true;
        }
    }
    let margin = if has_alt {
        ((best_ncc - alt_ncc) / (1.0 - alt_ncc).max(1e-3)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut conf = (0.6 * best_ncc + 0.4 * margin).clamp(0.0, 1.0);
    if s_pick.abs() >= limit - 1 || s_2d.abs() >= max_s_ds {
        conf *= 0.6; // 落在搜索边界，多半被截断
    }

    // ---- 镜像双胞胎消歧 ----
    // 强周期内容（桌面图标宫格、商品格子）整页翻动时，画面「往前翻一页」和
    // 「往回翻一页」给出的是同一张图：cur[y]≈prev[y+d] 与 cur[y]≈prev[y-d]
    // 同时成立，像素里没有任何信息能区分。实测 test001 每隔一段就有一次
    // -379 的「假反向」，五步后就断段。
    // 唯一的额外信息是时间连续性：上一段往哪个方向走，这一段极大概率同向。
    // 所以只在「镜像位置同样对得上」（NCC 差 ≤0.03）且方向与倾向相反时翻转，
    // 置信度封到 0.60——翻转不是新证据，只是把歧义按倾向定下来。
    if prefer != 0 && s_pick * prefer < 0 && s_pick.abs() > 40 {
        let mirror = -s_pick;
        let nv_m = ncc_2d(prev.data, cur.data, w, h, mirror);
        if nv_m >= best_ncc - 0.03 {
            s_pick = mirror;
            s_f = subpixel_profile(&p_prev, &p_cur, s_pick, weight);
            conf = conf.max(0.60);
        }
    }

    // ---- 共识抬置信度（只抬置信度，不改写位置）----
    // 三路独立方法指到同一处（±2.5px）是「这个位置更可信」的证据。曾经让它直接
    // 改写 s，手机录屏反而从 12704 行掉到 10020 行：降采样量化误差足够把位置
    // 带偏一格，改写权只能交给块投票那种全分辨率证据。
    if let Some(c) = consensus(&pool_f, 2.5, 3) {
        if (c - s_f).abs() <= 2.0 {
            conf = conf.max(0.72);
        }
    }
    // 周期歧义复核（v1.2 同款触发条件）：整幅匹配在「格子长得都一样」的宫格上
    // 会锁到相邻格，两边误差几乎相同，margin≈0；降采样又抹平了图标花纹。
    // 小块匹配只在 1/2 尺寸上做，花纹还在，几块独立投票一致才采信：
    // - 投出来的位置和当前结果差 >16px → 说明当前结果锁错了格，改写；
    // - 差 ≤16px → 当前结果被独立证据支持，把置信度抬到可用线以上
    //   （v1.2 的 `_consensus` 分支就是靠这一步把周期内容从「低置信全丢」救回来的）。
    //
    // 但有一条铁律：整幅 NCC 已经 ≥0.97 时不允许改写。那说明两帧在这个位移上
    // 几乎逐像素相同，没有「锁错格」可纠；此时块投票反而会在「37 行一条带、
    // 185 行一循环」这类强周期画面上给出隔壁一格（实测把真值 3 改写成 40，
    // 单测 recovers_known_shift_positive 就是这么红掉的）。
    let mut via_block = false;
    if (margin < 0.30 || conf < 0.62) && best_ncc < 0.97 {
        if let Some(v) = crate::blocks::block_offset(prev, cur, max_shift, 2) {
            let agree_shift = (v.shift - s_f).abs() <= 16.0;
            if v.agree >= 4 && v.peak >= 0.60 {
                if !agree_shift {
                    // 投出来的位置和当前结果差 >16px → 当前结果多半锁错了格，改写
                    s_f = subpixel_profile(&p_prev, &p_cur, v.shift.round() as i32, weight);
                    via_block = true;
                }
                conf = conf.max(0.72);
            } else if v.agree == 3 && v.peak >= 0.85 && agree_shift {
                // 只有 3 块同意时不足以单独定案（宫格里恰好有 2 块落在纯色上很常见，
                // test001 就是这样），但「块投票」与「整幅剖面」两个独立方法指向
                // 同一位置，就足够把置信度抬到可用线——这正是周期内容能拼下去的关键。
                conf = conf.max(0.70);
            }
        }
    }

    let resid = rms_2d(prev.data, cur.data, w, h, s_f.round() as i32);
    ShiftEstimate {
        s: s_f,
        conf: conf.clamp(0.0, 1.0),
        resid,
        via_block,
    }
}

/// 二维抽样 RMS，只用于诊断输出（不再参与置信度判定）。
fn rms_2d(a: &[u8], b: &[u8], w: usize, h: usize, s: i32) -> f32 {
    let si = s as i64;
    if si.unsigned_abs() as usize >= h.saturating_sub(8) {
        return f32::INFINITY;
    }
    let len = h - si.unsigned_abs() as usize;
    let (ra, rb) = if si >= 0 {
        (si as usize, 0usize)
    } else {
        (0usize, (-si) as usize)
    };
    let (mut acc, mut cnt) = (0f64, 0u64);
    let mut y = 0usize;
    while y < len {
        let oa = (ra + y) * w;
        let ob = (rb + y) * w;
        let mut x = 0usize;
        while x < w {
            let d = a[oa + x] as f64 - b[ob + x] as f64;
            acc += d * d;
            cnt += 1;
            x += 3;
        }
        y += 3;
    }
    if cnt == 0 {
        return f32::INFINITY;
    }
    ((acc / cnt as f64).sqrt()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 确定性「假网页」：横条 + 方框 + 斜线，避免周期性完全自相似（否则整幅匹配会歧义）。
    fn tall_image(w: usize, h: usize) -> Vec<u8> {
        let mut img = vec![0u8; w * h];
        let mut seed: u32 = 0x1234_5678;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as u8
        };
        for y in 0..h {
            for x in 0..w {
                let mut v = 235u8;
                // 每 37 行一条带，带内有随机方块，行位置彼此可区分
                if y % 37 < 3 {
                    v = 40;
                }
                if (y / 37) % 5 == 0 && (x / 29) % 3 == 0 {
                    v = v.saturating_sub(60);
                }
                let n = rnd() % 12;
                v = v.saturating_sub(n);
                img[y * w + x] = v;
            }
        }
        img
    }

    fn view<'a>(img: &'a [u8], w: usize, y0: usize, h: usize) -> Vec<u8> {
        img[y0 * w..(y0 + h) * w].to_vec()
    }

    #[test]
    fn recovers_known_shift_positive() {
        let (w, h) = (240, 400);
        let img = tall_image(w, h + 200);
        let prev = view(&img, w, 0, h);
        let act = row_activity(&prev, w, h);
        let wt = weights_from(&act, h);
        for truth in [3i32, 6, 12, 37, 61] {
            let cur = view(&img, w, truth as usize, h);
            let e = estimate_shift(
                &GrayView { data: &prev, w, h },
                &GrayView { data: &cur, w, h },
                120,
                Some(&wt),
            );
            assert!(
                (e.s - truth as f32).abs() < 0.75,
                "truth={truth} got={} conf={}",
                e.s,
                e.conf
            );
            assert!(e.conf > 0.3, "truth={truth} conf={}", e.conf);
        }
    }

    #[test]
    fn recovers_known_shift_negative() {
        let (w, h) = (200, 320);
        let img = tall_image(w, h + 200);
        // cur 的内容比 prev 更靠上（往回摇），等价 cur[y] ≈ prev[y-9]
        let prev = view(&img, w, 40, h);
        let cur = view(&img, w, 40 - 9, h);
        let act = row_activity(&prev, w, h);
        let wt = weights_from(&act, h);
        let e = estimate_shift(
            &GrayView { data: &prev, w, h },
            &GrayView { data: &cur, w, h },
            120,
            Some(&wt),
        );
        assert!((e.s + 9.0).abs() < 0.75, "got {}", e.s);
    }

    #[test]
    fn zero_shift_is_zero() {
        let (w, h) = (160, 240);
        let img = tall_image(w, h);
        let act = row_activity(&img, w, h);
        let wt = weights_from(&act, h);
        let e = estimate_shift(
            &GrayView { data: &img, w, h },
            &GrayView { data: &img, w, h },
            80,
            Some(&wt),
        );
        assert!(e.s.abs() < 0.5, "got {}", e.s);
        assert!(e.conf > 0.5, "conf {}", e.conf);
    }

    #[test]
    fn profile_error_is_translation_invariant() {
        let p: Vec<f32> = (0..100).map(|i| (i as f32 * 0.37).sin() * 50.0 + 100.0).collect();
        let q: Vec<f32> = p[7..].to_vec();
        let e7 = profile_error(&p, &q, 7, None);
        assert!(e7 < 1e-3, "e7={e7}");
        let e0 = profile_error(&p, &q, 0, None);
        assert!(e0 > e7);
    }
}
