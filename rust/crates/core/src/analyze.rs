//! 时间维统计：哪一行真的在动、哪一段是固定条。
//!
//! 这一块本来是 W2 的内容，但 W1 的「真实视频端到端」没法绕过它：所有真机素材
//! （手机录屏有状态栏与底部导航条、电脑录屏有播放器覆盖层与任务栏）都会让整幅
//! 匹配失效 —— 实测 test001 与手机录屏在全幅匹配下每一步都判低置信度。
//!
//! 公式逐条照 `v1.0/src/video2long/core.py` 的 `_row_activity` / `_fixed_bands`，
//! 系数不改，这样与 v1.2 的判定口径一致，回归时才有可比性。

use crate::cancel::CancelToken;
use crate::decode::VideoDecoder;
use crate::stitch::{read_oriented, StitchError};
use crate::types::Rotation;
use crate::types::{Frame, PixelFormat, Rect};

/// 时间维统计结果（全部在「已旋转、已裁到 rect」的坐标系里）。
pub struct RowStats {
    /// 每行的时间维标准差（像素级方差对 x 求均值后开方）
    pub row_std: Vec<f32>,
    /// 0~1 的「这一行在动」权重，直接拿去做剖面加权
    pub act: Vec<f32>,
    /// 上/下固定条行数（`auto_band` 关掉时由调用方忽略）
    pub top: u32,
    pub bottom: u32,
    pub width: u32,
    pub height: u32,
    pub sampled: u32,
    /// 逐像素时间维均值（`width×height`，仅在 `analyze_maps` 里填）
    pub mean_map: Vec<f32>,
    /// 逐像素时间维标准差（同上）
    pub std_map: Vec<f32>,
    /// 每行「空间结构强度」：各采样帧内该行沿 x 的空间标准差，取**中位**。
    ///
    /// 用途（W7 实测反馈 ③/⑤）：判固定栏不能只看「时间上不变」——
    /// 大片留白/纯色底在时间上同样不变，但它属于画面内容（画卷的留白、
    /// 题记的纸面），裁掉就是丢内容。真正的屏幕 UI 栏在**大多数帧**里都带着
    /// 自己的结构（图标、文字、硬边），所以「中位空间结构」能把它和留白分开。
    pub row_struct: Vec<f32>,
    /// 每列同上的空间结构强度（横版整列切边用：旋转图的列 = 源图的行）
    pub col_struct: Vec<f32>,
    /// 每行「墨迹度」：该行内**有明显边缘**（相邻像素差 ≥ `INK_EDGE`）的像素占比（0~1，跨帧中位）。
    ///
    /// 为什么不能只看平均高频能量（v2.0 的 `band_is_ui`）：手机系统导航条是
    /// 一片灰底 + 三个细线图标，整行平均只有 0.1~0.2，会被均值判据否掉（W7 ⑤ 回归）；
    /// 而画卷留白虽然整行平滑，但留白里只要有一路题记文字，均值又能被抬到 0.9 以上
    /// 让留白被裁（W7 ③）。两者用「均值」永远分不开，用「占比」一眼分开：
    /// 留白几乎没有任何边缘像素（0），导航条/状态栏各自那几个图标就占 2%~20%。
    pub row_ink: Vec<f32>,
    /// 每列同上的墨迹度
    pub col_ink: Vec<f32>,
    /// 每行时间维平均灰度（`snap_cut` 找「亮暗硬分界」用）
    pub row_mean: Vec<f32>,
    /// 每列同上
    pub col_mean: Vec<f32>,
}

/// 采样帧号：等距取 `n` 个（v1.2 的写法：`in + (out-in)*i/(n-1)`）。
pub fn sample_indices(in_frame: u32, out_frame: u32, step: u32) -> Vec<u32> {
    let span = out_frame.saturating_sub(in_frame);
    let n = ((span / step.max(1)).clamp(8, 64)) as usize;
    if span == 0 || n < 2 {
        return vec![in_frame];
    }
    let mut v: Vec<u32> = (0..n)
        .map(|i| in_frame + (span as u64 * i as u64 / (n as u64 - 1)) as u32)
        .collect();
    v.dedup();
    v
}

/// 相邻帧差分的逐像素均值图（w×h，旋转后的坐标系）。
///
/// 为什么要单独一套判据：跨全片的时间维标准差会把「UI 栏自己的小动作」算成活跃 ——
/// 播放器进度条一路走、计时器一直跳、任务栏弹个通知，整条栏的行方差就被拉高，
/// 「自动去固定栏」在屏录素材上会整条漏掉（实测 test004：整列平均方差 44~63）。
/// 而相邻两帧之间 UI 栏的底色是一动不动的，只有底下的画面在走 —— 这才是固定栏的本质。
pub fn neighbor_diff_map(
    dec: &mut dyn VideoDecoder,
    in_frame: u32,
    out_frame: u32,
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<(usize, usize, Vec<f32>), StitchError> {
    let span = out_frame.saturating_sub(in_frame);
    let probes: usize = 24;
    let mut map: Vec<f32> = Vec::new();
    let (mut w, mut h) = (0usize, 0usize);
    let mut n = 0u32;
    for k in 0..probes {
        let base = in_frame + (span as u64 * k as u64 / probes as u64) as u32;
        let a_idx = base.min(out_frame);
        let b_idx = (base + 1).min(out_frame);
        if a_idx == b_idx {
            continue;
        }
        cancel.check().map_err(|_| StitchError::Cancelled)?;
        let a = crate::stitch::frame_at_pub(dec, a_idx, rect, rot, cancel)?;
        let b = crate::stitch::frame_at_pub(dec, b_idx, rect, rot, cancel)?;
        if a.width != b.width || a.height != b.height || a.width == 0 {
            continue;
        }
        if map.is_empty() {
            w = a.width;
            h = a.height;
            map = vec![0f32; w * h];
        } else if w != a.width || h != a.height {
            continue;
        }
        for i in 0..w * h {
            map[i] += (a.data[i] as i32 - b.data[i] as i32).unsigned_abs() as f32;
        }
        n += 1;
    }
    if n == 0 {
        return Ok((0, 0, Vec::new()));
    }
    for v in map.iter_mut() {
        *v /= n as f32;
    }
    Ok((w, h, map))
}

/// 逐行 / 逐列的活动度（0~1），供固定栏判据使用。
pub fn row_means(map: &[f32], w: usize, h: usize) -> Vec<f32> {
    (0..h)
        .map(|y| {
            let mut s = 0f32;
            for x in 0..w {
                s += map[y * w + x];
            }
            s / w.max(1) as f32
        })
        .collect()
}

pub fn col_means(map: &[f32], w: usize, h: usize) -> Vec<f32> {
    (0..w)
        .map(|x| {
            let mut s = 0f32;
            for y in 0..h {
                s += map[y * w + x];
            }
            s / h.max(1) as f32
        })
        .collect()
}
/// 逐像素累加时间维均值与平方均值，再折算成每行标准差与活动度。
pub fn analyze(
    dec: &mut dyn VideoDecoder,
    indices: &[u32],
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<RowStats, StitchError> {
    analyze_impl(dec, indices, rect, rot, cancel, false)
}

/// 同 `analyze`，但额外产出逐像素的均值 / 标准差图（固定元素掩膜要用）。
/// 1080×1920 上两张 f32 图约 16 MB，只在需要掩膜时才申请。
pub fn analyze_maps(
    dec: &mut dyn VideoDecoder,
    indices: &[u32],
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<RowStats, StitchError> {
    analyze_impl(dec, indices, rect, rot, cancel, true)
}

fn analyze_impl(
    dec: &mut dyn VideoDecoder,
    indices: &[u32],
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
    want_maps: bool,
) -> Result<RowStats, StitchError> {
    if indices.is_empty() {
        return Err(StitchError::NoContent);
    }

    let mut s1: Vec<f32> = Vec::new();
    let mut s2: Vec<f32> = Vec::new();
    let mut w = 0usize;
    let mut h = 0usize;
    let mut n = 0u32;
    // 空间结构：每帧算一次「逐行沿 x 的标准差」「逐列沿 y 的标准差」，收齐后取中位
    let mut frame_rows: Vec<Vec<f32>> = Vec::new();
    let mut frame_cols: Vec<Vec<f32>> = Vec::new();
    let mut frame_ink_rows: Vec<Vec<f32>> = Vec::new();
    let mut frame_ink_cols: Vec<Vec<f32>> = Vec::new();

    for &idx in indices {
        cancel.check().map_err(|_| StitchError::Cancelled)?;
        let f = read_oriented(dec, idx, PixelFormat::Gray8, cancel)?;
        let r = if rect.is_empty() {
            Rect::full(f.width as i32, f.height as i32)
        } else {
            rect.clamp_to(f.width as i32, f.height as i32)
        };
        let c = f.crop(r);
        let c = if rot == Rotation::None {
            c
        } else {
            // 横版：统计图必须在**旋转后**的坐标系里，否则固定条判据会拿错边
            let (data, w2, h2) = crate::geom::rotate(&c.data, c.width, c.height, 1, rot);
            Frame {
                width: w2,
                height: h2,
                format: PixelFormat::Gray8,
                data,
                index: c.index,
            }
        };
        if c.width == 0 || c.height == 0 {
            continue;
        }
        if s1.is_empty() {
            w = c.width;
            h = c.height;
            s1 = vec![0f32; w * h];
            s2 = vec![0f32; w * h];
        } else if c.width != w || c.height != h {
            continue; // 尺寸变了（不该发生），跳过该帧
        }
        for (i, &v) in c.data.iter().enumerate() {
            let fv = v as f32;
            s1[i] += fv;
            s2[i] += fv * fv;
        }
        // 同一份数据顺手算空间结构（不做第二遍解码）。
        // 用**高频能量**（相邻像素平均绝对差）而不是标准差：标准差会把「平滑的
        // 渐变/暗角」也算成结构（实测量过画卷留白 std 6~24，比阈值还高），
        // 而高阶差分对渐变几乎无感（纯留白 0.3 上下），对图标/字/硬边很敏感。
        let mut rs = vec![0f32; h];
        let mut cs = vec![0f32; w];
        let mut ri = vec![0f32; h];
        let mut ci = vec![0f32; w];
        if w >= 2 && h >= 2 {
            for y in 0..h {
                let base = y * w;
                let mut acc = 0f32;
                let mut ink = 0u32;
                for x in 1..w {
                    let d = c.data[base + x] as f32 - c.data[base + x - 1] as f32;
                    acc += d.abs();
                    if d.abs() >= INK_EDGE {
                        ink += 1;
                    }
                }
                rs[y] = acc / (w - 1) as f32;
                ri[y] = ink as f32 / (w - 1) as f32;
            }
            for x in 0..w {
                let mut acc = 0f32;
                let mut ink = 0u32;
                for y in 1..h {
                    let d = c.data[y * w + x] as f32 - c.data[(y - 1) * w + x] as f32;
                    acc += d.abs();
                    if d.abs() >= INK_EDGE {
                        ink += 1;
                    }
                }
                cs[x] = acc / (h - 1) as f32;
                ci[x] = ink as f32 / (h - 1) as f32;
            }
        }
        frame_rows.push(rs);
        frame_cols.push(cs);
        frame_ink_rows.push(ri);
        frame_ink_cols.push(ci);

        n += 1;
    }

    if n < 2 {
        return Err(StitchError::NoContent);
    }

    let inv = 1.0 / n as f32;
    let mut row_std = vec![0f32; h];
    for y in 0..h {
        let mut acc = 0f32;
        let base = y * w;
        for x in 0..w {
            let m = s1[base + x] * inv;
            let var = (s2[base + x] * inv - m * m).max(0.0);
            acc += var.sqrt();
        }
        row_std[y] = acc / w as f32;
    }

    let act = activity_from_std(&row_std);
    let (top, bottom) = fixed_bands(&act);

    // 平均灰度剖面：判「要不要裁」不需要它，定「裁在哪儿」需要（见 `snap_cut`）。
    let mut row_mean = vec![0f32; h];
    for y in 0..h {
        let base = y * w;
        let mut acc = 0f32;
        for x in 0..w {
            acc += s1[base + x];
        }
        row_mean[y] = acc * inv / w as f32;
    }
    let mut col_mean = vec![0f32; w];
    for x in 0..w {
        let mut acc = 0f32;
        for y in 0..h {
            acc += s1[y * w + x];
        }
        col_mean[x] = acc * inv / h as f32;
    }

    let (mean_map, std_map) = if want_maps {
        let mut mm = vec![0f32; w * h];
        let mut sm = vec![0f32; w * h];
        for i in 0..w * h {
            let m = s1[i] * inv;
            mm[i] = m;
            sm[i] = (s2[i] * inv - m * m).max(0.0).sqrt();
        }
        (mm, sm)
    } else {
        (Vec::new(), Vec::new())
    };

    Ok(RowStats {
        row_std,
        act,
        top,
        bottom,
        width: w as u32,
        height: h as u32,
        sampled: n,
        mean_map,
        std_map,
        row_struct: median_per_index(&frame_rows, h),
        col_struct: median_per_index(&frame_cols, w),
        row_ink: median_per_index(&frame_ink_rows, h),
        col_ink: median_per_index(&frame_ink_cols, w),
        row_mean,
        col_mean,
    })
}

/// 把「每帧一张曲线」压成「每个位置的中位数」。
///
/// 用中位而不是均值：录屏里 UI 栏偶尔会闪一下（通知、计时器），
/// 均值会被这些少数帧拉高，中位数反映的是「大多数时候长什么样」。
fn median_per_index(per_frame: &[Vec<f32>], len: usize) -> Vec<f32> {
    let mut out = vec![0f32; len];
    if per_frame.is_empty() || len == 0 {
        return out;
    }
    let mut buf: Vec<f32> = Vec::with_capacity(per_frame.len());
    for i in 0..len {
        buf.clear();
        for f in per_frame {
            if i < f.len() {
                buf.push(f[i]);
            }
        }
        if buf.is_empty() {
            continue;
        }
        buf.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        out[i] = buf[buf.len() / 2];
    }
    out
}

/// v1.2 `_row_activity`：把时间维标准差折算成 0~1 权重。
///
/// 先扣底噪（编码抖动、秒表跳动不算在动），再按「活跃行标准差的中位数」缩放。
pub fn activity_from_std(rows: &[f32]) -> Vec<f32> {
    let mut live: Vec<f32> = rows.iter().copied().filter(|&v| v > 0.5).collect();
    if live.is_empty() {
        return vec![0f32; rows.len()];
    }
    live.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let scale = live[live.len() / 2].max(1e-3);
    let floor = (scale * 0.12).max(1.2);
    let denom = (scale * 0.45).max(1.0);
    rows.iter()
        .map(|&v| ((v - floor) / denom).clamp(0.0, 1.0))
        .collect()
}

/// v1.2 `_fixed_bands`：按「累计活动行占比」判上下整宽固定条。
///
/// 为什么不「遇到第一个在动的行就停」：录屏左上角每秒跳动的计时器会让整块
/// 五六百行的固定卡漏掉。允许条内有少量零星变化（`tol`）。
pub fn fixed_bands(act: &[f32]) -> (u32, u32) {
    fixed_bands_thr(act, 0.18)
}

/// 同上，但「算静止」的活动度门限可调。
///
/// 相邻帧差分那一路要用更松的门限（0.35 左右）：半透明的手机系统导航条、
/// 沉在画面上的胶囊按钮，底下的内容一直在动，差分只有内容的 1/5~1/4，
/// 按 0.18 判就整条漏掉（W7 实测反馈 ⑤）。松门限由下面的 `band_is_ui`
/// 结构校验兜底，不会把留白当 UI 裁掉。
pub fn fixed_bands_thr(act: &[f32], thr: f32) -> (u32, u32) {
    let h = act.len();
    if h == 0 {
        return (0, 0);
    }
    let static_mask: Vec<bool> = act.iter().map(|&a| a < thr).collect();
    let static_ratio = static_mask.iter().filter(|&&s| s).count() as f32 / h as f32;
    if static_ratio > 0.92 {
        return (0, 0); // 整幅都不动：没有滚动，不裁
    }
    let limit = ((h as f32 * 0.5) as usize).max(8);

    let band = |seq: &[bool]| -> usize {
        let n = limit.min(seq.len());
        if n == 0 {
            return 0;
        }
        // v2.6：与 `still_prefix` 同一规则（只容忍孤立单行噪声），
        // 不再用「错过行数/已扫行数」的累计预算 —— 那个会随条长放大。
        still_run(n, |i| seq[i])
    };

    let mut top = band(&static_mask);
    let rev: Vec<bool> = static_mask.iter().rev().copied().collect();
    let bottom = band(&rev);

    // v2.6：不再无条件 `+= pad`。含白边的固定条靠行级贴边容差（≤8 px，
    // 见 `swallow_sliver`）把亮边吃掉，比「一律多裁 5%」精确，也不越进有字行。
    if h.saturating_sub(top + bottom) < 40 {
        return (0, 0);
    }
    (top as u32, bottom as u32)
}

/// 「这一行到底动没动」的**绝对**门限（相邻帧差分的灰度级）。
///
/// v2.6 起边缘固定条的判定不再走「按内容中位归一的相对比例」：同一段素材，
/// 整幅跑给 1191、裁到 2270 高给 1146，判定随拖框漂移（12-30 素材实测）。
/// 改成绝对值之后，判定与裁区无关 —— 这才是用户口径里「同一位置、同样的
/// 像素特征」该有的判法。
pub const STILL_ABS: f32 = 1.2;

/// 条内允许的**单行噪声**容差（v2.6）：最多跳过 1 行连续的非静止行，
/// 且其后必须紧跟 `STILL_CONFIRM` 行静止，才认为那 1 行是噪声而不是真内容。
///
/// 早先用「错过行数 / 已扫行数 ≤ 1%」的累计预算，问题在 12-30 素材上暴露：
/// 顶条长 1120 行，1% = 11 行，于是真分界之后**连续 11 行的滚动内容**整段被
/// 吞进条里（实测条长 1120，真值 1109）。累计预算会随条长放大，必须换成
/// 「只认孤立单行」——真内容的过渡带是连续多行的，跨不过去。
pub const STILL_TOL: f32 = 0.01;
const STILL_GAP_MAX: usize = 1;
const STILL_CONFIRM: usize = 8;

/// 从一端往里数「仍然静止」的行数：静止行推进边界，孤立 1 行非静止被容忍。
fn still_run(n: usize, is_still: impl Fn(usize) -> bool) -> usize {
    let mut i = 0usize;
    let mut last = 0usize;
    while i < n {
        if is_still(i) {
            i += 1;
            last = i;
            continue;
        }
        // 跳过一小段非静止
        let mut g = 0usize;
        while i + g < n && !is_still(i + g) {
            g += 1;
            if g > STILL_GAP_MAX {
                break;
            }
        }
        if g > STILL_GAP_MAX {
            break; // 连续多行在动 = 真内容，到此为止
        }
        let j = i + g;
        let mut ok = 0usize;
        while j + ok < n && is_still(j + ok) {
            ok += 1;
        }
        if ok >= STILL_CONFIRM {
            last = j + ok;
            i = j + ok;
        } else {
            break;
        }
    }
    last
}

/// 「从这一端的边缘往里数」连续静止的行数（绝对门限 + 单行噪声容差）。
///
/// `rows` 是**相邻帧差分**的逐行均值（没归一化），静止 = `<= STILL_ABS`。
/// 返回「最后一条静止行 + 1」—— 也就是边缘固定条应有的长度。
pub fn still_prefix(rows: &[f32], limit: usize) -> usize {
    let n = limit.min(rows.len());
    still_run(n, |i| rows[i] <= STILL_ABS)
}

/// 同上，从另一端往里数。
pub fn still_suffix(rows: &[f32], limit: usize) -> usize {
    let rev: Vec<f32> = rows.iter().rev().copied().collect();
    still_prefix(&rev, limit)
}

/// 半透明（磨砂）边缘条的补充判据（v2.6）。
///
/// 问题：磨砂底条**透出下面滚动的内容**，它的行在相邻帧差分里 nb ≈ 2.2，
/// 而旁边真正的地图内容 nb ≈ 7。用绝对门限 1.2 数它，只数出 101 行（真值 134）；
/// 用「按时长放大的百分比预算」数它，又会吞进内容。两个都不对。
///
/// 磨砂条的指纹是两条**局部**特征（与内容区紧邻的 64 行比，不看全片）：
/// ① 时间维变化只有内容区的 1/2 以下（底色把内容糊住了）；
/// ② 空间上明显更平（`row_struct` 只有内容区的 1/3 左右：磨砂底 + 几个图标）。
/// 两条同时成立才续，纯色/平滑的**内容**因为①不成立（内容行 nb 是内容量级）被挡住。
///
/// `interior` 是「从边缘往画面里」第二次采样出的 (nb, struct) 剖面。
pub fn soft_edge_run(nb: &[f32], struc: &[f32], hard: usize, limit: usize) -> usize {
    let n = limit.min(nb.len()).min(struc.len());
    if hard >= n {
        return hard;
    }
    // 注意 `hard == 0` 也要继续：磨砂条的行差分可能**全部**高于绝对门限
    // （12-28 11-29 素材底条：条长 134，绝对门限一行都没数到），此时参考区
    // 直接从边缘算起。
    let r0 = hard;
    let r1 = (hard + 64).min(n);
    let ref_nb = med_of(&nb[r0..r1]);
    let ref_st = med_of(&struc[r0..r1]);
    if ref_nb < 2.0 || ref_st < 6.0 {
        return hard; // 旁边就不怎么动 / 本来就平，这条判据不适用
    }
    let nb_cap = 0.5 * ref_nb;
    let st_cap = 0.55 * ref_st;
    let mut last = hard;
    let mut i = hard;
    let mut stray = 0usize;
    while i < n {
        if nb[i] <= STILL_ABS || (nb[i] <= nb_cap && struc[i] <= st_cap) {
            i += 1;
            last = i;
            stray = 0;
        } else if stray < 1 {
            // 允许 1 行杂点，但后面必须再续 8 行
            let j = i + 1;
            let mut ok = 0usize;
            while j + ok < n && (nb[j + ok] <= STILL_ABS || (nb[j + ok] <= nb_cap && struc[j + ok] <= st_cap)) {
                ok += 1;
            }
            if ok >= STILL_CONFIRM {
                i = j;
            } else {
                break;
            }
            stray += 1;
        } else {
            break;
        }
    }
    last
}

/// 一维剖面的中位数（会复制一份，量很小）。
fn med_of(v: &[f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s: Vec<f32> = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[s.len() / 2]
}

/// 「极窄且与相邻活动像素有明显亮度/色彩差异」的候选条校验（v2.6 用户口径）。
///
/// 墨迹校验（`band_has_ink`）认的是「条内有字/有图案」；但贴边的**极窄纯色**
/// 条（宽或高只有几像素的手势条、分隔带）本来就没图案，它成立的前提换成两条
/// 硬指标：**固定不动**（调用点已经判过）＋ **与相邻的活动像素有明显亮度/色彩
/// 差异**。两者都满足才认，纯色但和内容同色一律不认。
pub fn band_narrow_contrast(
    mean: &[f32],
    from: usize,
    len: usize,
    narrow_max: usize,
    k: usize,
    min_contrast: f32,
) -> bool {
    if len == 0 || len > narrow_max || mean.is_empty() {
        return false;
    }
    let a = from.min(mean.len());
    let b = (from + len).min(mean.len());
    if b <= a {
        return false;
    }
    let band = med_of(&mean[a..b]);
    // 相邻的「活动像素」（内容一侧）：只取紧邻的 k 行/列
    let c0 = b;
    let c1 = (b + k.max(1)).min(mean.len());
    if c1 <= c0 {
        return false;
    }
    let near = med_of(&mean[c0..c1]);
    (band - near).abs() >= min_contrast
}

/// 「贴边容差」：条外还贴着一条静止的窄条时，把它一起吞进裁切范围（v2.6 用户口径）。
///
/// 只允许在 `tol_px` 以内找，且一旦碰到会动的行就停 —— 容差是为了不漏掉
/// 「条与屏幕边之间夹了几像素内容」的情况，不是为了多吃内容。
pub fn swallow_sliver(
    nb: &[f32],
    ink: &[f32],
    mean: &[f32],
    band: usize,
    tol_px: usize,
) -> usize {
    if band == 0 || tol_px == 0 || band >= nb.len() {
        return band;
    }
    let end = (band + tol_px + 1).min(nb.len());
    let mut m = band;
    while m < end && nb[m] <= STILL_ABS {
        m += 1;
    }
    if m == band {
        return band;
    }
    // 吞进来的这几行得有东西：有墨迹，或与下面的内容有明显亮度差
    let has_ink = m <= ink.len() && ink[band..m].iter().fold(0f32, |a, &v| a.max(v)) >= BAND_INK_MIN;
    if has_ink || band_narrow_contrast(mean, band, m - band, tol_px.max(1), 8, 24.0) {
        m
    } else {
        band
    }
}

/// 「有明显边缘」的相邻像素差门限（灰度 0~255）。
///
/// 取 2：编码抖动、留白渐变、暗角都在 1 以内，图标细线、字边、硬边都在 10 以上，
/// 2 只用来把「几乎没有边缘」和「有边缘」分开，不追求精确定位。
pub const INK_EDGE: f32 = 2.0;

/// 固定栏候选项的「这真是屏幕 UI 吗」校验。
///
/// 只看「时间上不变」会把画卷的留白、题记的纸面也算成固定条 —— 那些是内容，
/// 裁掉就是丢东西（W7 ③）。反过来，手机系统导航条是灰底 + 三个细线图标，
/// 整行平均高频能量只有 0.1~0.2，用均值判据会被否掉（W7 ⑤）。
///
/// 所以判据改用**墨迹占比**：候选条里有边缘的像素占多大比例。
/// - 画卷留白 / 纯色底：≈ 0（怎么都过不了）
/// - 唯一能过的情况是条内确实画着东西（图标、字、硬边）
///
/// `ink` 就是 `row_ink` / `col_ink`，`from`/`len` 是候选条在其中的位置。
pub fn band_has_ink(ink: &[f32], from: usize, len: usize, min_frac: f32) -> bool {
    if len == 0 || ink.is_empty() {
        return false;
    }
    let end = (from + len).min(ink.len());
    if end <= from {
        return false;
    }
    let sum: f32 = ink[from..end].iter().sum();
    sum / (end - from) as f32 >= min_frac
}

/// 墨迹门限：候选条内「有边缘的像素」平均占比。
///
/// 实测口径（W7/v2.1）：
/// - 画卷留白、纯色页边：0.000 ~ 0.002
/// - 手机系统导航条（三键/手势条）：0.02 ~ 0.12
/// - 状态栏、标题栏、播放器栏：0.08 ~ 0.45
/// - 整幅纯色（无 UI 无内容）：0.000
///
/// 取 0.015：留白落选，只要有图标就能过。
pub const BAND_INK_MIN: f32 = 0.015;

/// 「这一行算有墨迹」的行门限（`snap_cut` 用，比 `BAND_INK_MIN` 严得多：
/// 这里只问「这一行有没有画东西」，不要求整条平均够 UI）。
pub const SNAP_INK_ROW: f32 = 0.006;
/// 硬分界门限：平均灰度台阶（UI 实底 vs 滚动像素）。
pub const SNAP_STEP_MIN: f32 = 12.0;
/// 判「UI 侧是实底」的平坦度门限（平均灰度标准差）。
pub const SNAP_FLAT: f32 = 3.5;
/// 跟着墨迹走时，≤ 这么多行空白仍算同一个固定元素（字号间的行距、图标间缝）。
pub const SNAP_GAP: usize = 6;
/// 墨迹外侧留白的参考行数。
///
/// v2.4 起**不再自动加**：加在内容那一侧就会吃字（实测顶部多吃 3 行）。边界一律
/// 落在「段外第一行」；只有调用方明确知道外侧是空白时才把它当余量用。
pub const SNAP_MARGIN: usize = 3;
/// 为躲到「整行无墨迹」的位置，最多挪几行。
pub const SNAP_NUDGE: usize = 24;
/// 找「这一行墨迹」能往两侧走多远（封顶）：再远就不是同一段了。
pub const SNAP_WALK: usize = 40;

/// 把「候选裁切行数」吸附到真正的分界上（v2.2 实测反馈 ②）。
///
/// 三条剖面都按「从这一端的边缘往里数」的顺序给：`ink[i]` 是离边缘 i 行的墨迹
/// 占比，`mean[i]` 是平均灰度，`act[i]` 是这一行「动不动」（0~1）。`cand` 是判据
/// 算出来的候选行数（要裁掉的行数），`limit` 是这一侧最多能裁到多少，
/// `act_thr` 是「算静止」的活动度门限。
///
/// 规则（用户口径）：
/// 1. **有明确亮度分界**的（导航条灰底、播放器栏）：在 cand 附近找最硬的平均
///    灰度台阶，且靠边缘那一侧必须是「实底」（平坦）—— 文字行里的明暗跳变
///    不够硬、也不平坦，不会被当成分界。
/// 2. **没有明确分界**的（白底黑字这种，如卡片标题「途经路」）：不猜。只有当
///    cand 正好落在**一行墨迹的中间**（两侧都有墨迹，等于把字切一半）时才修：
///    这段墨迹是静止的（属于固定元素）就往它外沿多裁一点，是滚动的（属于内容）
///    就往回收，宁少裁不切字。
/// 3. 结果夹在 `[1, limit]`，并且过一遍 `peel_moving`：条内不许留整行满速运动的内容行。
pub fn snap_cut(
    ink: &[f32],
    mean: &[f32],
    act: &[f32],
    cand: usize,
    limit: usize,
    act_thr: f32,
) -> usize {
    let n = ink.len().min(mean.len());
    if n == 0 || cand == 0 {
        return 0;
    }
    let limit = limit.min(n);
    if limit == 0 {
        return 0;
    }
    let cand = cand.min(limit);

    // ---- 1) 硬分界 ----
    // v2.6：吸附窗口从「n/8（最宽 80 行）」收到固定的 ±8 行。
    // 边界只该在小范围内微调；宽窗口会让边界被窗口里任何一条更硬的线拽走
    // （12-30 素材：真分界 1109 处亮度只差 0.5 级，条内 1086 的分隔线差 24.8 级，
    // 边界被拉到 1086，留下 23 行静止条尾 → 每个拼接块重复一条亮带）。
    let win = 8usize;
    let plateau = |a: usize, b: usize| -> Option<f32> {
        let b = b.min(n);
        if b <= a {
            return None;
        }
        let v = &mean[a..b];
        // 用「中位 + 中位绝对偏差」而不是标准差：窗口常常横跨分界本身，
        // 均值/标准差会被那一两行另一侧的像素带跑，中位不受影响。
        let mut s: Vec<f32> = v.to_vec();
        s.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
        let med = s[s.len() / 2];
        let mut dev: Vec<f32> = s.iter().map(|&t| (t - med).abs()).collect();
        dev.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
        if dev[dev.len() / 2] <= SNAP_FLAT {
            Some(med)
        } else {
            None
        }
    };
    let mut step_at: Option<usize> = None;
    let mut best = SNAP_STEP_MIN;
    let from = cand.saturating_sub(win).max(1);
    let to = (cand + win).min(n - 1);
    for i in from..=to {
        // 靠边缘一侧要有一段实底（UI 栏的底色），否则就是内容自己的明暗
        let Some(band_mean) = plateau(i.saturating_sub(18), i) else {
            continue;
        };
        // v2.6：台阶必须「条侧静止、内容侧在动」才算分界。
        // 条内部那条分隔线（12-30 素材 y=1086）两侧都是静止的，不可能是分界；
        // 不加这一条，它会把边界从 1109 拽到 1086。
        let band_still = act.get(i.saturating_sub(1)).map(|&v| v < act_thr).unwrap_or(false);
        let cont_moving = act.get(i).map(|&v| v >= act_thr).unwrap_or(false);
        if !band_still || !cont_moving {
            continue;
        }
        let d = (mean[i] - band_mean).abs();
        if d > best {
            best = d;
            step_at = Some(i);
        }
    }
    if let Some(i) = step_at {
        let c = fix_split(ink, act, i, limit, act_thr, n);
        return peel_moving(act, c, act_thr);
    }

    // ---- 2) 落在字中间才修 ----
    let c = fix_split(ink, act, cand, limit, act_thr, n);
    peel_moving(act, c, act_thr)
}

/// 候选边界如果**正好切开一行墨迹**（两侧都有墨迹），就把它挪出这行墨迹。
///
/// v2.3 改口径（实测反馈「底部三键导航条既没裁也没保留」）：
/// 1. 墨迹段的搜索**必须封顶**（`SNAP_WALK` 行）。以前无界，实测真实 UI 里
///    「整行没有任何边缘像素」的行几乎不存在（连片头黑边都有 0.006~0.02 的墨迹），
///    于是整幅连成一段，段内中位活动度=1.0 被判「滚动内容」，回收到段首=0，
///    整条候选裁切被清零 —— 这正是底部条反复出现几十次的直接原因。
/// 2. 段内混着「静止的条」和「滚动的内容」时，**收到静止段的末端**：
///    条属于边缘固定元素，边界该落在条与内容的交接处，而不是整段回退。
/// 3. 结果永不为 0（除非候选本来为 0）：宁可多裁一点，也不能什么都不裁。
fn fix_split(ink: &[f32], act: &[f32], cut: usize, limit: usize, act_thr: f32, n: usize) -> usize {
    let cut = cut.min(limit);
    if cut == 0 {
        return 0;
    }
    let l = ink[cut - 1];
    let r = if cut >= n { 0.0 } else { ink[cut] };
    if l < SNAP_INK_ROW || r < SNAP_INK_ROW {
        return cut;
    }
    let a0 = cut.saturating_sub(SNAP_WALK);
    let b0 = (cut + SNAP_WALK).min(n - 1);
    // 这一行墨迹的跨度（封顶在 walk 窗口内）
    let mut a = cut;
    while a > a0 && ink[a - 1] >= SNAP_INK_ROW {
        a -= 1;
    }
    let mut b = cut;
    while b < b0 && b + 1 < n && ink[b + 1] >= SNAP_INK_ROW {
        b += 1;
    }
    let still = |i: usize| -> bool { act.get(i).map(|&v| v < act_thr).unwrap_or(false) };
    let (mut n_still, mut n_all) = (0usize, 0usize);
    for i in a..=b {
        n_all += 1;
        if still(i) {
            n_still += 1;
        }
    }
    let out = if n_all == 0 {
        cut
    } else if n_still == n_all {
        // 整段是固定元素：裁到它外沿。v2.4 实测：这里以前再加 SNAP_MARGIN，
        // 但外沿之外就是滚动内容，多走一行就吃掉一行字沿（11-30 顶部多吃 3 行）。
        // `b` 受 `SNAP_WALK` 封顶，长条可能还没走到自己外沿，所以在「仍然静止且
        // 仍然有墨迹」的前提下允许再往内走一段（最多再一个 walk），把整条走完；
        // 一旦碰到会动的行就停，绝不走进内容。
        let stop = (cut + SNAP_WALK * 2).min(limit.saturating_sub(1)).min(n - 1);
        let mut e = b;
        while e < stop && ink[e + 1] >= SNAP_INK_ROW && still(e + 1) {
            e += 1;
        }
        e + 1
    } else if n_still == 0 {
        // 整段都在滚（是内容）：退到段首，别切字
        a
    } else {
        // 交接处：从候选处往回找最近一行「静止」，边界收到它后面
        let mut e = cut - 1;
        loop {
            if still(e) {
                break;
            }
            if e == a {
                // 段内靠边缘这侧全是滚动的 → 交界面在 a 之外，按「别切字」退到 a
                e = a;
                break;
            }
            e -= 1;
        }
        if still(e) {
            // 边界正好收到「最后一个静止行」之后：再往里就是滚动内容，不多走一行
            (e + 1).min(b + 1)
        } else {
            a
        }
    };
    out.clamp(1, limit)
}

/// 条内不得留着「整行满速运动」的行（v2.4 实测反馈 ①）。
///
/// `fixed_bands` 的容差是**相对条长**的（`frac <= 0.06`），条越高吞得越多：
/// 11-30 的 137 行卡片带就多吞了 3 行内容。墨迹判据只在「有字」时救得回来，
/// 纯色/留白内容它看不见，于是再补一道纯运动度判据：从内沿往外退，
/// 只要连着是满速行就把它们还给内容。
///
/// 只在条里**本来就有静止核心**时才退（否则这一侧压根没有固定元素，退了没意义）。
fn peel_moving(act: &[f32], out: usize, act_thr: f32) -> usize {
    let n = out.min(act.len());
    if n == 0 {
        return out;
    }
    if !(0..n).any(|i| act[i] < act_thr) {
        return out;
    }
    let hot = |i: usize| act.get(i).map(|&v| v >= 0.9).unwrap_or(false);
    let mut o = out;
    while o > 1 && hot(o - 1) {
        o -= 1;
    }
    o
}

/// 结构门限：**高频能量**（相邻像素平均绝对差，灰度 0~255）。///
/// 实测口径（W7）：
/// - 画卷留白 / 纸面：0.1 ~ 0.5
/// - 手机系统导航条（半透明灰底 + 三个细线图标）：1.1 ~ 1.6
/// - 状态栏 / 标题栏 / 任务栏（图标 + 文字 + 硬边）：4 ~ 26
/// - 画卷里的字迹：1.6 ~ 3.8
///
/// 只留给调试打印与掩膜判定参考；「是不是 UI 栏」已改用 `band_has_ink`。
pub const BAND_STRUCT_MIN: f32 = 0.9;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_rows_get_zero_activity() {
        // 前 100 行完全不动，后 300 行有 ±20 的抖动
        let mut rows = vec![0f32; 100];
        rows.extend(std::iter::repeat(6.0).take(300));
        let act = activity_from_std(&rows);
        assert!(act[..100].iter().all(|&a| a == 0.0));
        assert!(act[100..].iter().all(|&a| a > 0.9));
    }

    #[test]
    fn bands_detected_on_both_edges() {
        // 60 行静止 + 600 行动 + 80 行静止。
        // 注意 v1.2 的容差是「条内允许 6% 的行在动」，所以判出来的边界会比真值
        // 往外多吃几行（这里 80 → 86），这是设计如此，不是错。
        let mut act = vec![0f32; 60];
        act.extend(std::iter::repeat(1.0).take(600));
        act.extend(std::iter::repeat(0f32).take(80));
        let (top, bottom) = fixed_bands(&act);
        assert!(top >= 60 && top <= 70, "top={top}");
        assert!(bottom >= 80 && bottom <= 92, "bottom={bottom}");
    }

    #[test]
    fn snap_cut_never_eats_content_rows() {
        // 11-30 的实测剖面（rect 1080×341）：0..136 静止（卡片带），137..272 满速内容，
        // 273..340 静止；墨迹从 131 起（卡片下沿阴影 + 字头）。候选 146（`fixed_bands`
        // 的 6% 相对容差多吞了 9 行）必须被拉回到 137，一行内容都不能吃。
        let mut ink = vec![0f32; 341];
        for i in 131..341 {
            ink[i] = 0.05;
        }
        let mean = vec![250f32; 341];
        let mut act = vec![0f32; 341];
        for i in 137..273 {
            act[i] = 1.0;
        }
        let c = snap_cut(&ink, &mean, &act, 146, 153, 0.18);
        assert_eq!(c, 137, "边界必须落在内容第一行，c={c}");
    }

    #[test]
    fn peel_moving_trims_over_cut_without_ink() {
        // 纯色内容（整幅无墨迹）：墨迹判据看不见，只能靠 peel_moving 把多吞的满速行还回去
        let ink = vec![0f32; 200];
        let mean = vec![200f32; 200];
        let mut act = vec![0f32; 100];
        act.extend(std::iter::repeat(1.0).take(100));
        let c = snap_cut(&ink, &mean, &act, 110, 150, 0.18);
        assert_eq!(c, 100, "多吞的 10 行满速行要还给内容，c={c}");
    }

    #[test]
    fn no_bands_when_everything_moves() {
        let act = vec![1.0f32; 500];
        assert_eq!(fixed_bands(&act), (0, 0));
    }

    #[test]
    fn all_static_is_not_cropped() {
        let act = vec![0f32; 500];
        assert_eq!(fixed_bands(&act), (0, 0));
    }

    #[test]
    fn sample_indices_are_even_and_deduped() {
        let v = sample_indices(0, 446, 6);
        assert!(v.len() >= 8);
        assert_eq!(*v.first().unwrap(), 0);
        assert_eq!(*v.last().unwrap(), 446);
        let mut sorted = v.clone();
        sorted.dedup();
        assert_eq!(sorted.len(), v.len(), "索引必须严格递增");
    }

    #[test]
    fn snap_cut_follows_hard_step() {
        // 前 80 行是灰色导航条（实底 mean=200，条内有图标），之后是白底内容（mean=250）。
        let mut mean = vec![200f32; 80];
        mean.extend(std::iter::repeat(250f32).take(200));
        let mut ink = vec![0f32; 220];
        for i in 0..80 {
            ink[i] = 0.03;
        }
        let act = vec![0f32; 220];
        let c = snap_cut(&ink, &mean, &act, 70, 140, 0.18);
        assert_eq!(c, 80, "硬分界优先，裁在台阶上");
    }

    #[test]
    fn snap_cut_extends_over_static_ink_run() {
        // 白底黑字：静止的固定标题占 45..115 行（字高 70），候选边界 72 正好切在字中间
        let mean = vec![248f32; 300];
        let mut ink = vec![0f32; 300];
        for i in 45..115 {
            ink[i] = 0.05;
        }
        let act = vec![0.02f32; 300]; // 全片几乎不动（标题就是固定元素）
        let c = snap_cut(&ink, &mean, &act, 72, 170, 0.18);
        // v2.3：墨迹段搜索封顶 SNAP_WALK=40，段尾不再无界外扩 —— 但边界必须
        // 永远落在墨迹段之外（115 之后），不能切在字里。
        // v2.4：不再加 SNAP_MARGIN，正好落在段外第一行（115）。
        assert!(c >= 115, "静止墨迹段：边界必须落在段外，c={c}");
        assert!(c <= 118, "不加多余的裁切，c={c}");
    }

    #[test]
    fn snap_cut_steps_back_when_run_is_content() {
        // 同样的位置，但这段墨迹是**滚动内容**（act 高）：宁可少裁，也不切字
        let mean = vec![248f32; 300];
        let mut ink = vec![0f32; 300];
        for i in 45..115 {
            ink[i] = 0.05;
        }
        let act = vec![1.0f32; 300];
        let c = snap_cut(&ink, &mean, &act, 72, 170, 0.18);
        assert_eq!(c, 45, "内容墨迹往回收，整行完整保留");
    }

    #[test]
    fn snap_cut_leaves_clean_boundary_alone() {
        let mean = vec![248f32; 300];
        let mut ink = vec![0f32; 300];
        for i in 45..115 {
            ink[i] = 0.05;
        }
        let act = vec![0.02f32; 300];
        let c = snap_cut(&ink, &mean, &act, 40, 170, 0.18);
        assert_eq!(c, 40, "边界本来就在留白里，不动");
    }
}
