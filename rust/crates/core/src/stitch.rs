//! 最小拼接引擎（W1 版）：只做「逐帧估计位移 → 追加新行」这条主链，
//! 目的是在第 1 个工作包就把坐标约定、帧索引、取消、预算、质量报告全部跑通，
//! 并用合成帧与真实素材双向验证数学。
//!
//! 与 v1.2 的差异（明确的后续工作包）：
//! - 固定条裁剪 / 悬浮元素掩膜 / 反向（s<0）拼接 / 倾斜校正 / 大位移连续性检查 → W2~W3
//! - 位移估计只保留「加权行剖面 + 降采样二维复核」两路，v1.2 的 NCC 与相位相关 → W2
//! - 只产出灰度画布；彩色与导出 → W4

use crate::analyze::{analyze, sample_indices, RowStats};
use crate::cancel::CancelToken;
use crate::canvas::Canvas;
use crate::decode::{DecodeError, VideoDecoder};
use crate::geom::rotate;
use crate::mask::{motion_vote, Mask};
use crate::profile::{row_profile, GrayView};
use crate::types::Rotation;
use crate::types::{Frame, PixelFormat, QualityReport, Rect, StitchOptions, MAX_SECONDS};

#[derive(Debug)]
pub enum StitchError {
    Cancelled,
    Decode(DecodeError),
    /// 选区太短（v1.2 要求至少 5 帧）
    TooShort { frames: u32 },
    /// 超过单次处理时长上限
    TooLong { seconds: f64, limit: f64 },
    /// 预估或实测画布高度超预算
    OverBudget { need_h: u32, limit_h: u32 },
    /// 没有任何一帧可用
    NoContent,
}

impl std::fmt::Display for StitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StitchError::Cancelled => f.write_str("已取消"),
            StitchError::Decode(e) => write!(f, "解码失败：{e}"),
            StitchError::TooShort { frames } => {
                write!(f, "选区只有 {frames} 帧，至少需要 5 帧")
            }
            StitchError::TooLong { seconds, limit } => write!(
                f,
                "片段 {seconds:.1} 秒，超过 {:.0} 分钟上限，请先裁剪",
                limit / 60.0
            ),
            StitchError::OverBudget { need_h, limit_h } => write!(
                f,
                "画布需要 {need_h} 行，超过该宽度上限 {limit_h} 行，请缩短视频或收缩选区"
            ),
            StitchError::NoContent => f.write_str("有效帧不足，无法分析"),
        }
    }
}

impl std::error::Error for StitchError {}

impl From<DecodeError> for StitchError {
    fn from(e: DecodeError) -> Self {
        match e {
            DecodeError::Cancelled => StitchError::Cancelled,
            other => StitchError::Decode(other),
        }
    }
}

/// 取出某帧「边缘固定条」的整块像素（拼接坐标系，宽 = 内容宽）。
///
/// 用于 `auto_band` 关掉时把条原样贴回长图两端。`base` 是**未裁条**的选区，
/// 所以这里能把被裁掉的那几行取回来。`from_head` 决定取顶条还是底条。
pub fn band_rows(
    dec: &mut dyn VideoDecoder,
    index: u32,
    base: Rect,
    rot: Rotation,
    from_head: bool,
    n: u32,
    cancel: &CancelToken,
) -> Result<Vec<u8>, StitchError> {
    let f = read_oriented(dec, index, PixelFormat::Gray8, cancel)?;
    let c = f.crop(base);
    let c = if rot == Rotation::None {
        c
    } else {
        let (data, w2, h2) = crate::geom::rotate(&c.data, c.width, c.height, 1, rot);
        Frame {
            width: w2,
            height: h2,
            format: PixelFormat::Gray8,
            data,
            index: c.index,
        }
    };
    let w = c.width;
    let total = c.height;
    if w == 0 || total == 0 || n == 0 {
        return Ok(Vec::new());
    }
    let n = (n as usize).min(total);
    let start = if from_head { 0 } else { total - n };
    Ok(c.data[start * w..(start + n) * w].to_vec())
}

/// 每一步的记录，结果窗的「接缝检查 / 偏移微调」直接用这个列表。
#[derive(Clone, Copy, Debug)]
pub struct StepLog {
    pub frame: u32,
    pub s: f32,
    pub conf: f32,
    /// 实际写进画布的行数（0 = 该步被丢弃或没有新内容）
    pub rows: u32,
    pub accepted: bool,
}

/// 一段「画布第 dst_row 行起、共 rows 行，来自第 frame 帧的第 src_row0 行起」。
///
/// 拼接本身是灰度的（比彩色快一倍、匹配也更稳），**成品要彩色**，
/// 所以每一步写进画布的同时记下这张「来源账」，收尾再按账重放一遍彩色帧。
/// 每个被接受的步只产生一条，一个 5 分钟视频也就两三千条，内存可忽略。
#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub frame: u32,
    /// 画布上的起始行（从顶部数）
    pub dst_row: u32,
    /// 本段占多少行
    pub rows: u32,
    /// 源帧（已旋转、已裁区）里的起始行
    pub src_row0: u32,
}

/// 「边缘固定元素保留一份」的账（`auto_band` 关掉时用）。
///
/// 用户口径（v2.1 实测反馈 ③）：关掉「自动去除边缘固定元素」时，不要让固定条
/// 参与拼接（参与就会被上一步的内容反复"拉毛"），而是**拼完之后原样贴回来**：
/// 一直贴在屏幕上方的条，就贴在长图最上方一份；一直贴在屏幕下方的，贴在长图最下方一份。
#[derive(Clone, Copy, Debug, Default)]
pub struct KeepBands {
    /// 贴在最上方的行数（= 检测到的顶固定条行数）
    pub top: u32,
    /// 贴在最下方的行数
    pub bottom: u32,
    /// 取顶条像素的帧号（起点帧）
    pub top_frame: u32,
    /// 取底条像素的帧号（最后一个被接受的帧）
    pub bot_frame: u32,
    /// 横版专用（v2.3）：源图 y 方向的整条 UI，切掉之后要在成品**上/下端**
    /// 各保留一次（第一帧整片，其后再用该行背景色延展）。竖版这里是 0。
    pub side_top: u32,
    pub side_bot: u32,
    pub side_top_frame: u32,
    pub side_bot_frame: u32,
    /// 竖版专用（v2.6）：源图左右两侧被切掉的列数，拼完在成品**左/右端**各保留
    /// 一次（一次 = 一屏高，之后的行用条自身最下面一行像素延展，符合「压着长边
    /// 的固定元素、长边占位全程以尾部像素拉伸适配」的口径）。
    pub side_l: u32,
    pub side_r: u32,
    pub side_l_frame: u32,
    pub side_r_frame: u32,
    /// 成品长轴方向上「一帧画面」的起点（旋转后 prepend 掉的行数）。
    /// 仅作诊断信息：贴条一律从 x=0 贴（输出 x ≡ 源 x，见 `compose::add_side_strips`）。
    pub x_start: u32,
}

#[derive(Debug)]
pub struct StitchOutcome {
    pub canvas: Canvas,
    pub report: QualityReport,
    /// 正常跑完的「处理动作」记录（横版转向、固定条保留、真像素补齐、反向补行…）。
    ///
    /// 与 `report` 分开：这些是**预期行为**，混进橙色「N 项提示」会让用户对提示脱敏，
    /// 真正「内容可能缺失」的告警反而被淹掉（DP 复审 #10）。
    pub actions: Vec<String>,
    pub steps: Vec<StepLog>,
    /// 内核对齐所用的内容宽度（= 选区宽）
    pub width: u32,
    /// 自动裁掉的上下固定条行数
    pub top_cut: u32,
    pub bottom_cut: u32,
    /// 拼彩色成品时按这个账重放（见 `Seg`）
    pub plan: Vec<Seg>,
    /// 裁区（源画面坐标，旋转之前）
    pub rect: Rect,
    /// 未裁条的选区（`keep_bands` 有值时，彩色重放要按它把固定条还原）
    pub base: Rect,
    /// 边缘固定元素「保留一份」的账（仅 `auto_band` 关掉时）
    pub keep_bands: Option<KeepBands>,
    /// 横版转向（成品最后要逆旋转回去）
    pub rot: Rotation,
    /// 固定元素掩膜（内容区坐标，宽 = `width`、高 = 内容高）。
    ///
    /// 灰度画布已经在收尾时按它回填过；**彩色重放必须再按它回填一次**，
    /// 否则成品里悬浮按钮会原样留下、还会随滚动重复出现（W7 实测反馈 ④/⑥：
    /// 灰度时代掩膜是生效的，加了彩色重放之后就被绕过去了）。
    pub mask: Option<Mask>,
}

/// 候选「整条 UI」的业务校验（v2.3）：该区块必须在**全片范围内**基本不变。
///
/// 起因（富春山居复测）：画卷滚动很慢，画面顶端的大片留白在**相邻帧**之间几乎
/// 没有差异，`neighbor_diff_map` 因此把它当成「整条 UI」；可一旦按新规则「切掉
/// 再在成品端贴一次 + 尾列延展」，这片留白就被拉成一道横贯全长的色带。
/// 真正的 UI 栏（标题栏 / 卡片头 / 导航条）首帧和末帧**同一位置像素一样**，
/// 而慢速滚动的内容首末帧一比就全变了 —— 用逐行差的中位数区分：
/// 中位数小说明整块位置纹丝不动，个别行（时钟、进度数字）的跳动不影响判定。
fn band_static_across_clip(
    dec: &mut dyn VideoDecoder,
    rect: Rect,
    fa: u32,
    fb: u32,
    cancel: &CancelToken,
) -> Result<bool, StitchError> {
    let (w, h) = (rect.width(), rect.height());
    if w <= 0 || h <= 0 {
        return Ok(false);
    }
    let a = read_oriented(dec, fa, PixelFormat::Gray8, cancel)?;
    let b = read_oriented(dec, fb, PixelFormat::Gray8, cancel)?;
    let ca = a.crop(rect);
    let cb = b.crop(rect);
    let (wd, hd) = (w as usize, h as usize);
    if ca.data.len() < wd * hd || cb.data.len() < wd * hd {
        return Ok(false);
    }
    let mut rowdiff: Vec<f32> = Vec::with_capacity(hd);
    for r in 0..hd {
        let s = r * wd;
        let mut sum = 0u32;
        for i in 0..wd {
            sum += (ca.data[s + i] as i32 - cb.data[s + i] as i32).unsigned_abs();
        }
        rowdiff.push(sum as f32 / wd as f32);
    }
    rowdiff.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
    Ok(rowdiff[rowdiff.len() / 2] < 8.0)
}

/// 抹掉「1 行亮度条带」（v2.6.4，分段判据）。
///
/// 现象：成品图上放大 100% 能看到极浅的横纹，颜色总是被它穿过那片区域的补色，
/// 落在白底就变灰。对成品逐行量化：119 处「本行比上下行亮/暗 2~7 级、上下行彼此
/// 几乎一样」，而**只有 1 处的“整行 85% 列同向”**——其余 118 处的列向是乱的。
/// 这说明它不是「贯穿全宽的膜」，而是**局部的、只在一段里成立**的偏移：绿块内、
/// 浅灰卡片内整齐地偏，出了那块就消失（在白底看不见，正因为白底那里它不成立）。
///
/// 所以判据改成幂等的**按列分段**：
/// 1. 整行先过一道粗筛：上下行差 ≤4 级、本行相对中值偏 2~9 级；
/// 2. 每段（约 1/10 画面宽）各自算段内平均偏移，也须在 2~9 级；
/// 3. 段内抽样列里 ≥80% 的方向与段偏移同号、且幅度 ≥1 级 —— 局部笔画、文字边缘
///    只会少数列偏，凑不满 80%。
/// 三段全过才把**这一段**替换成上下行的均值；段外的像素一个都不动。
pub fn suppress_row_bands(data: &mut [u8], w: usize, h: usize, ch: usize) {
    if w == 0 || h < 4 || ch == 0 {
        return;
    }
    let stride = w * ch;
    if data.len() < stride * h {
        return;
    }
    let step = (w / 128).max(1);
    let ncols = w.div_ceil(step);
    if ncols == 0 {
        return;
    }
    let seg = (w / 10).max(64);
    let mut mean = vec![0f32; h];
    for y in 0..h {
        let base = y * stride;
        let mut acc = 0f32;
        for x in (0..w).step_by(step) {
            for c in 0..ch {
                acc += data[base + x * ch + c] as f32;
            }
        }
        mean[y] = acc / (ncols * ch) as f32;
    }
    let mut fixed_rows = 0usize;
    let mut fixed_segs = 0usize;
    for y in 1..h - 1 {
        let up = mean[y - 1];
        let dn = mean[y + 1];
        if (up - dn).abs() > 8.0 {
            continue;
        }
        let dev = mean[y] - (up + dn) * 0.5;
        if dev.abs() < 2.0 || dev.abs() > 10.0 {
            continue;
        }
        let (by, bu, bd) = (y * stride, (y - 1) * stride, (y + 1) * stride);
        let mut hit = 0usize;
        let mut x0 = 0usize;
        while x0 < w {
            let x1 = (x0 + seg).min(w);
            let mut ds: Vec<f32> = Vec::with_capacity(ncols);
            for x in (x0..x1).step_by(step) {
                let (mut dy, mut dm) = (0f32, 0f32);
                for c in 0..ch {
                    dy += data[by + x * ch + c] as f32;
                    dm += (data[bu + x * ch + c] as f32 + data[bd + x * ch + c] as f32) * 0.5;
                }
                ds.push(dy / ch as f32 - dm / ch as f32);
            }
            let n = ds.len();
            if n > 0 {
                let sdev = ds.iter().sum::<f32>() / n as f32;
                if sdev.abs() >= 2.0 && sdev.abs() <= 10.0 {
                    let same = ds
                        .iter()
                        .filter(|d| d.abs() >= 1.0 && (d.is_sign_positive() == sdev.is_sign_positive()))
                        .count();
                    if (same as f32) >= 0.75 * n as f32 {
                        for x in x0..x1 {
                            for c in 0..ch {
                                let v = (data[bu + x * ch + c] as f32
                                    + data[bd + x * ch + c] as f32)
                                    * 0.5;
                                data[by + x * ch + c] = v.round().clamp(0.0, 255.0) as u8;
                            }
                        }
                        hit += 1;
                    }
                }
            }
            x0 = x1;
        }
        if hit > 0 {
            fixed_rows += 1;
            fixed_segs += hit;
            // 抹完立刻刷新本行均值：否则下一行会拿「抹之前」的 mean 判，
            // 刚被拉平的那行被当成台阶，连带把好行也判成条带。
            let mut acc = 0f32;
            for x in (0..w).step_by(step) {
                for c in 0..ch {
                    acc += data[by + x * ch + c] as f32;
                }
            }
            mean[y] = acc / (ncols * ch) as f32;
        }
    }
    if fixed_segs > 0 && std::env::var("V2L_DEBUG_BANDS").is_ok() {
        eprintln!("[rowband] 抹掉 {fixed_rows} 行 / {fixed_segs} 段条带");
    }
}

/// 按索引读帧并旋转到「正向观看」方向（旋转只在这里发生一次）。
pub fn read_oriented(
    dec: &mut dyn VideoDecoder,
    index: u32,
    format: PixelFormat,
    cancel: &CancelToken,
) -> Result<Frame, StitchError> {
    let f = dec.read_frame(index, format, cancel)?;
    let rot = dec.info().rotation;
    if rot == crate::types::Rotation::None {
        return Ok(f);
    }
    let pb = f.pixel_bytes();
    let (data, nw, nh) = rotate(&f.data, f.width, f.height, pb, rot);
    Ok(Frame {
        width: nw,
        height: nh,
        format: f.format,
        data,
        index: f.index,
    })
}

/// 取一帧、裁选区、必要时旋转成「向上长」的方向。
///
/// **旋转只在这一个地方发生**（计划 §4.6）：预览、内核、导出共用同一方向约定，
/// 别处不许各转一次。裁区在旋转之前做（与 v1.2 的 `_iter_frames` 同序），
/// 所以 `rect` 永远是「源画面坐标」。
///
/// `rot` 只会是 `None`（竖版）/ `Cw90` / `Ccw90`（横版）：横版取哪一个，
/// 由运动方向决定 —— 顺时针转后画面若朝下走，就改逆时针转，
/// 保证「画面内容向上走」这条符号约定对整段视频成立（见 `guess_axis`）。
fn frame_at(
    dec: &mut dyn VideoDecoder,
    index: u32,
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<Frame, StitchError> {
    let f = read_oriented(dec, index, PixelFormat::Gray8, cancel)?;
    let c = f.crop(rect);
    if rot == Rotation::None {
        return Ok(c);
    }
    let (data, w, h) = crate::geom::rotate(&c.data, c.width, c.height, 1, rot);
    Ok(Frame {
        width: w,
        height: h,
        format: PixelFormat::Gray8,
        data,
        index: c.index,
    })
}

/// 横版整列切边：旋转图里「一整列都几乎不动」，说明源图上那几行是横贯整幅、
/// 从头到尾固定在屏幕上的 UI（任务栏、播放器栏、字幕条）。它遮掉的不是画面内容
/// 而是整条占位，抹不如切 —— 直接从源图行范围里裁掉。
///
/// 判据优先用**相邻帧差分**（`analyze::neighbor_diff_map`）：UI 栏的底色在相邻帧间
/// 一动不动，只有底下的画面在走；而跨全片的时间维方差会被进度条、计时器、任务栏
/// 通知拉高（实测整列平均方差 44~63，写死阈值根本判不出来）。
fn fixed_cols(act: &[f32]) -> (u32, u32) {
    if act.len() < 8 {
        return (0, 0);
    }
    let act = crate::analyze::activity_from_std(act);
    let (lo, hi) = crate::analyze::fixed_bands(&act);
    // 单侧上限 45%：真到这份上说明整帧都没在动，交给上层报「素材不适合拼接」
    let cap = (act.len() as u32 * 45 / 100).max(4);
    (lo.min(cap), hi.min(cap))
}
/// 把「从某一端数出来的候选裁切行数」吸附到真正的分界（v2.2 实测反馈 ②）。
///
/// `ink` / `mean` 都是**从这一端的边缘往里数**的剖面；`reversed` 表示要从另一端
/// 往里数（即 hi / bottom 这种「从远端往回收」的条）。上限 `limit` 是这一侧
/// 最多允许裁掉的行数。
fn snap_from_edge(
    ink: &[f32],
    mean: &[f32],
    act: &[f32],
    cand: u32,
    reversed: bool,
    limit: usize,
    act_thr: f32,
) -> u32 {
    if cand == 0 || ink.is_empty() || mean.is_empty() {
        return cand;
    }
    let rev = |v: &[f32]| -> Vec<f32> { v.iter().rev().copied().collect() };
    if reversed {
        let (ri, rm, ra) = (rev(ink), rev(mean), rev(act));
        crate::analyze::snap_cut(&ri, &rm, &ra, cand as usize, limit, act_thr) as u32
    } else {
        crate::analyze::snap_cut(ink, mean, act, cand as usize, limit, act_thr) as u32
    }
}

/// 可恢复闸（v2.2 实测反馈 ③）：一块被判成「压在内容上的固定元素」的像素，只有
/// 当它遮住的每一行内容都能在**别的帧**里找到「同一内容行露在它外面」的位置时，
/// 才允许抹除。只要有一行找不到替身（长图最前面那一段只在开头出现过、正好被它
/// 盖着），整块放弃、原样保留 —— 宁可留一块 UI，也不许补出一块假像素。
///
/// 返回被放弃的块数。
fn prune_unfixable(m: &mut Mask, plan: &[Seg], canvas_h: u32, ch: u32) -> usize {
    let h = canvas_h as usize;
    if h == 0 || ch == 0 || m.w == 0 || m.h == 0 {
        return 0;
    }
    // 画布每一行来自源图的哪一行（与 compose 的铺法一致）
    let mut src: Vec<u16> = vec![u16::MAX; h];
    for s in plan {
        if s.rows == 0 {
            continue;
        }
        for r in 0..s.rows as usize {
            let d = s.dst_row as usize + r;
            if d < h {
                src[d] = (s.src_row0 as usize + r).min(u16::MAX as usize) as u16;
            }
        }
    }
    // 全局内容偏移表（一帧一个）：内容第 d 行在第 f 帧里落在 d - o 行
    let mut offs: Vec<i64> = plan
        .iter()
        .filter(|s| s.rows > 0)
        .map(|s| s.dst_row as i64 - s.src_row0 as i64)
        .collect();
    offs.sort_unstable();
    offs.dedup();
    if offs.is_empty() {
        return 0;
    }
    let has = |lo: i64, hi: i64| -> bool {
        if hi < lo {
            return false;
        }
        let p = offs.partition_point(|&v| v < lo);
        p < offs.len() && offs[p] <= hi
    };

    let (lab, comps) = crate::mask::components(m);
    let (w, mh) = (m.w, m.h);
    let mut dropped = 0usize;
    for (id, c) in comps.iter().enumerate() {
        let id = id as i32;
        let (mut r0, mut r1) = (usize::MAX, 0usize);
        for y in c.y..(c.y + c.h).min(mh) {
            for x in c.x..(c.x + c.w).min(w) {
                if lab[y * w + x] == id {
                    r0 = r0.min(y);
                    r1 = r1.max(y);
                    break;
                }
            }
        }
        if r0 == usize::MAX {
            continue;
        }
        let mut ok_rows = 0usize;
        let mut bad_rows = 0usize;
        for (d, &fr) in src.iter().enumerate() {
            if fr == u16::MAX {
                continue;
            }
            let fr = fr as usize;
            if fr < r0 || fr > r1 {
                continue;
            }
            let d = d as i64;
            // 替身要求在 [0, ch) 内，且**不在** [r0, r1]（那一段被盖着）
            let below = (d - ch as i64 + 1).max(0); // sy < ch
            let below_hi = d - r1 as i64 - 1; // sy > r1
            let above = d - r0 as i64 + 1; // sy < r0
            let above_hi = d; // sy >= 0
            if has(below, below_hi) || has(above, above_hi) {
                ok_rows += 1;
            } else {
                bad_rows += 1;
            }
        }
        // 只有**一行都补不了**才整块放弃；剩下那几行（长图最首/最尾，跳不出这一段）
        // 由 fill_holes_strided 原样留着 —— 不再为了让统计干净而牺牲整块。
        if ok_rows == 0 && bad_rows > 0 {
            dropped += 1;
            if std::env::var("V2L_DEBUG_PRUNE").is_ok() {
                eprintln!(
                    "[prune] 放弃一块 c=({},{}) {}x{} 面积={} 行范围={}..{} 可补={} 不可补={}",
                    c.x, c.y, c.w, c.h, c.area, r0, r1, ok_rows, bad_rows
                );
            }
            for y in c.y..(c.y + c.h).min(mh) {
                for x in c.x..(c.x + c.w).min(w) {
                    if lab[y * w + x] == id {
                        m.set(x, y, false);
                    }
                }
            }
        } else if std::env::var("V2L_DEBUG_PRUNE").is_ok() && bad_rows > 0 {
            eprintln!(
                "[prune] 部分保留 c=({},{}) {}x{} 行范围={}..{} 可补={} 不可补={}",
                c.x, c.y, c.w, c.h, r0, r1, ok_rows, bad_rows
            );
        }
    }

    dropped
}

/// 把「旋转坐标系里量到的上下固定条」折回源图坐标，得到真正要裁的选区。
///
/// 固定条是在**旋转后**的图上判的（横版素材的状态栏在旋转图里才是上下边），
/// 而 `frame_at` 的裁区写在源图坐标上，所以这里做一次换算：
/// - 竖版：上条 = 源图上边，下条 = 源图下边；
/// - CW90：旋转行 `y' = x - x0`，上条落在源图**左**列、下条落在**右**列；
/// - CCW90：旋转行 `y' = x1 - 1 - x`，上条落在**右**列、下条落在**左**列。
fn band_rect(base: Rect, rot: Rotation, top: u32, bottom: u32) -> Rect {
    let top = top as i32;
    let bottom = bottom as i32;
    match rot {
        Rotation::None | Rotation::R180 => {
            Rect::new(base.x0, base.y0 + top, base.x1, base.y1 - bottom)
        }
        Rotation::Cw90 => Rect::new(base.x0 + top, base.y0, base.x1 - bottom, base.y1),
        Rotation::Ccw90 => Rect::new(base.x0 + bottom, base.y0, base.x1 - top, base.y1),
    }
}

/// `frame_at` 的公开包装：只给 `analyze` 里的相邻帧探针用（保持「旋转只在一处发生」）。
#[doc(hidden)]
pub fn frame_at_pub(
    dec: &mut dyn VideoDecoder,
    index: u32,
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<Frame, StitchError> {
    frame_at(dec, index, rect, rot, cancel)
}

/// 反向旋转：拼接用的角度 → 成品转回原方向用的角度。
fn inverse_rot(rot: Rotation) -> Rotation {
    match rot {
        Rotation::None => Rotation::None,
        Rotation::Cw90 => Rotation::Ccw90,
        Rotation::Ccw90 => Rotation::Cw90,
        Rotation::R180 => Rotation::R180,
    }
}

/// 判方向：真滚动的那一侧位移会稳定累加，另一侧只是抖动。
///
/// 只比「一对帧的残差」不行 —— 摇拍稍带上下晃动，竖向就能测出几个像素、
/// 残差还更好看，于是横版摇拍被判成竖轴，长图退化成一张帧（v1.2 踩过）。
/// 这里取三段、每段 4 帧，累计**带符号**位移：抖动正负抵消，真滚动越走越远。
///
/// 横版还会返回**转向哪一个**：顺时针转 90° 后画面朝下走的素材，改用逆时针转，
/// 否则整段位移恒为负，会被当成「一直往回滚」整段丢掉（实测千里江山图
/// 2243 行、306 步被判成回滚，正是这个原因）。
fn guess_axis(
    dec: &mut dyn VideoDecoder,
    in_frame: u32,
    out_frame: u32,
    rect: Rect,
    cancel: &CancelToken,
) -> Result<Rotation, StitchError> {
    let span = out_frame.saturating_sub(in_frame);
    // 每个取向都留下「逐对位移」而不只是总和：只有符号一致、量级可比的一串位移
    // 才算「这个方向真的在走」。只比总和的绝对值会被周期性纹理骗过去
    // （竖着滚的素材转 90° 后，横过来那面常常也能凑出一大串假位移）。
    let mut shifts: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()]; // [竖版, 顺时针, 逆时针]
    for frac in [0.0f32, 0.34, 0.67] {
        let base = in_frame + (span as f32 * frac) as u32;
        let mut idxs: Vec<u32> = Vec::with_capacity(4);
        for k in [0u32, 3, 6, 9] {
            let i = (base + k).min(out_frame);
            if idxs.last().copied() != Some(i) {
                idxs.push(i);
            }
        }
        if idxs.len() < 3 {
            continue;
        }
        for (slot, rot) in [
            (0usize, Rotation::None),
            (1usize, Rotation::Cw90),
            (2usize, Rotation::Ccw90),
        ] {
            let mut prev: Option<Frame> = None;
            for &i in &idxs {
                let f = match frame_at(dec, i, rect, rot, cancel) {
                    Ok(f) => f,
                    Err(StitchError::Cancelled) => return Err(StitchError::Cancelled),
                    Err(_) => continue,
                };
                if let Some(p) = prev {
                    let est = crate::profile::estimate_shift(
                        &GrayView {
                            data: &p.data,
                            w: p.width,
                            h: p.height,
                        },
                        &GrayView {
                            data: &f.data,
                            w: f.width,
                            h: f.height,
                        },
                        400,
                        None,
                    );
                    if est.conf >= 0.35 {
                        shifts[slot].push(est.s);
                    }
                }
                prev = Some(f);
            }
        }
    }

    // 方向得分：一致的那一串，总和 ÷ 绝对值和 = 符号一致度（1.0 表示每步都朝同一边走）
    // 同时保留带符号的总和：横版往哪边转决定「内容向上还是向下走」，
    // 挑错边整段都会变成反向补行，虽然不丢内容但会被当成回滚。
    let score = |v: &Vec<f32>| -> (f32, f32) {
        if v.is_empty() {
            return (0.0, 0.0);
        }
        let tot: f32 = v.iter().sum();
        let abs: f32 = v.iter().map(|s| s.abs()).sum();
        let cons = if abs > 1e-3 { tot.abs() / abs } else { 0.0 };
        (tot, cons)
    };
    let (v_signed, v_cons) = score(&shifts[0]);
    let (cw_signed, cw_cons) = score(&shifts[1]);
    let (ccw_signed, ccw_cons) = score(&shifts[2]);
    let v_tot = v_signed.abs();
    // 先挑位移更大的一侧；若它朝下走（s<0），而另一侧朝上且量级相当（≥60%），
    // 就换另一侧——同一个摇拍换个转向角度，位移符号正好反过来。
    let (mut best_h, mut h_signed, mut h_cons) = if cw_signed.abs() >= ccw_signed.abs() {
        (Rotation::Cw90, cw_signed, cw_cons)
    } else {
        (Rotation::Ccw90, ccw_signed, ccw_cons)
    };
    if h_signed < 0.0 {
        let (other, other_signed, other_cons) = if matches!(best_h, Rotation::Cw90) {
            (Rotation::Ccw90, ccw_signed, ccw_cons)
        } else {
            (Rotation::Cw90, cw_signed, cw_cons)
        };
        if other_signed > 0.0 && other_signed.abs() >= h_signed.abs() * 0.6 {
            best_h = other;
            h_signed = other_signed;
            h_cons = other_cons;
        }
    }
    let h_tot = h_signed.abs();
    // 横版胜出要同时满足：①走够 4px；②比竖版大三成以上；
    // ③符号一致度 ≥0.7（竖版自己也得站得住，否则宁可留在竖版）
    let horizontal_wins = h_tot >= 4.0
        && h_cons >= 0.7
        && h_tot > v_tot * 1.3
        && (v_tot < 4.0 || v_cons < 0.5);
    if horizontal_wins {
        return Ok(best_h);
    }
    Ok(Rotation::None)
}
/// 主流程。`progress` 回调在每一步被调用（值 0~100，消息给 UI 显示）。
pub fn stitch(
    dec: &mut dyn VideoDecoder,
    opts: &StitchOptions,
    cancel: &CancelToken,
    mut progress: Option<&mut dyn FnMut(f32, &str)>,
) -> Result<StitchOutcome, StitchError> {
    let info = dec.info().clone();
    let fps = {
        let f = info.fps.as_f64();
        if f > 0.0 {
            f
        } else {
            30.0
        }
    };

    let out_frame = opts.out_frame.min(info.frames.saturating_sub(1));
    if out_frame <= opts.in_frame || out_frame - opts.in_frame + 1 < 5 {
        return Err(StitchError::TooShort {
            frames: out_frame.saturating_sub(opts.in_frame) + 1,
        });
    }
    let seconds = (out_frame - opts.in_frame) as f64 / fps;
    if seconds > MAX_SECONDS + 0.5 {
        return Err(StitchError::TooLong {
            seconds,
            limit: MAX_SECONDS,
        });
    }

    let tick = |progress: &mut Option<&mut dyn FnMut(f32, &str)>, v: f32, m: &str| {
        if let Some(cb) = progress.as_mut() {
            cb(v, m);
        }
    };
    tick(&mut progress, 1.0, "准备…");
    cancel.check().map_err(|_| StitchError::Cancelled)?;

    let step = opts.step.max(1);
    let first = read_oriented(dec, opts.in_frame, PixelFormat::Gray8, cancel)?;
    let base = if opts.rect.is_empty() {
        Rect::full(first.width as i32, first.height as i32)
    } else {
        opts.rect.clamp_to(first.width as i32, first.height as i32)
    };
    if base.is_empty() {
        return Err(StitchError::NoContent);
    }

    // 方向：横版摇拍把每一帧顺时针转 90°，之后全程沿用「向上长」这一套约定；
    // 成品最后再逆时针转回去（v1.2 同款）。
    let rot = match opts.axis {
        crate::types::Axis::Vertical => Rotation::None,
        crate::types::Axis::Auto => {
            tick(&mut progress, 2.0, "判断方向…");
            guess_axis(dec, opts.in_frame, out_frame, base, cancel)?
        }
        crate::types::Axis::Horizontal => {
            // 用户明确说横向：方向一定要横，只是顺时针/逆时针按运动方向挑
            tick(&mut progress, 2.0, "判断方向…");
            match guess_axis(dec, opts.in_frame, out_frame, base, cancel)? {
                Rotation::None => Rotation::Cw90,
                r => r,
            }
        }
    };

    // 镜头切换：录屏常常「先看别的，再切到要滚的页面」，跨场景拼接必然错位。
    // 切点全挤在开头时把起点挪到最长那一段，切点一路散开就不动（内容本身在切换）。
    let mut in_frame = opts.in_frame;
    // 分析阶段的报备（切镜头、整列切边…），最后统一并入 reasons
    let mut reasons_early: Vec<String> = Vec::new();
    let mut skipped: u32 = 0;
    if opts.auto_band {
        tick(&mut progress, 2.0, "检查镜头切换…");
        if let Some(start) = scene_scan(dec, opts.in_frame, out_frame, base, rot, cancel)? {
            skipped = start - in_frame;
            in_frame = start;
        }
    }

    // 取帧改为「游标 + 自适应步长」（W3.5），不再预先铺等步长网格。
    // 起因：在 test001 上做步长敏感性实验，长度随密度单调上升且都不是重复 ——
    // step2 3614 / step3 2966 / step6 2645 / step12 2311，
    // 自相似扫描最优 lag 平均差 5.5（重复门限是 3），说明多出来的是真内容。
    // 也就是说「长时间静止 + 整段跳变」素材的损失全在快段取帧太稀。

    // 时间维统计：判「哪些行真的在动」，并把上下整宽固定条切掉。
    // 不做这一步，全幅匹配在任何带状态栏/播放器覆盖层的真机素材上都会崩。
    tick(&mut progress, 4.0, "分析画面…");
    let samples = sample_indices(opts.in_frame, out_frame, step);
    let mut stats = if opts.auto_overlay {
        crate::analyze::analyze_maps(dec, &samples, base, rot, cancel)?
    } else {
        analyze(dec, &samples, base, rot, cancel)?
    };
    let mut base = base;

    // 横版专用的「整列切边」：横贯整幅的 UI（任务栏、播放器栏、字幕条）旋转 90° 后
    // 是一条整高的竖带，落在源图的某几行上。它遮掉的不是画面里的内容，而是整条占位，
    // 抹不如切 —— 直接从源图的行范围里裁掉，再重算一次统计（省得带着 UI 去匹配）。
    // 相邻帧差分图：一份数据两用 —— 逐行给「长条两端的固定条」，逐列给「整条 UI」。
    // **无论开关都要算**：关掉「自动去除边缘固定元素」时，条仍然不能参与拼接
    // （参与就会被上一步的内容反复"拉毛"，v2.1 实测反馈 ③），所以照样要检出、
    // 照样要从拼接区里去掉，只是拼完之后把条原样贴回长图两端。
    let nb = if opts.detect_bands {
        crate::analyze::neighbor_diff_map(dec, in_frame, out_frame, base, rot, cancel)?
    } else {
        (0usize, 0usize, Vec::new())
    };
    // 横版被切掉的两条（源图 y 方向）要在成品上/下端保留一次
    let mut side_top = 0u32;
    let mut side_bot = 0u32;
    if rot != Rotation::None && nb.0 > 0 {
        let cols = crate::analyze::col_means(&nb.2, nb.0, nb.1);
        let (lo0, hi0) = fixed_cols(&cols);
        // v2.3 规则：边缘固定元素**不再提供「自动去除」开关**，一律
        // 「排除出拼接区 + 拼完在成品对应端保留一次」（竖版的上下条同理）。
        // 横版的这两处（源图 y 方向的整条 UI）必须裁掉：它们沿滚动轴方向会
        // 被每帧重复贴上，留在拼接区就会在长图里重复几十次（v2.1/v2.2 实测）。
        // 裁掉之后由 `KeepBands.side_*` 用第一帧的整片贴回来、再把尾列拉长。
        let keep_all = false;
        // 判据（v2.1）：候选条的**墨迹占比**够高才算 UI。
        // 画卷的留白在时间上也不动，但它没有任何边缘像素；任务栏/播放器栏满是图标与硬边。
        // 「整条 UI」还必须在全片范围内纹丝不动（见 `band_static_across_clip`）：
        // 慢速滚动的画卷留白、纯色天空也能骗过相邻帧差分，但不能骗过首末帧对比。
        let side_rect = |n: u32, top: bool| -> Rect {
            if top {
                Rect::new(base.x0, base.y0, base.x1, base.y0 + n as i32)
            } else {
                Rect::new(base.x0, base.y1 - n as i32, base.x1, base.y1)
            }
        };
        let lo_is_ui = lo0 > 0
            && crate::analyze::band_has_ink(&stats.col_ink, 0, lo0 as usize, crate::analyze::BAND_INK_MIN)
            && band_static_across_clip(
                dec,
                side_rect(lo0, matches!(rot, Rotation::Ccw90)),
                in_frame,
                out_frame,
                cancel,
            )?;
        let hi_is_ui = if hi0 > 0 {
            let n = stats.col_ink.len();
            let from = n.saturating_sub(hi0 as usize);
            crate::analyze::band_has_ink(&stats.col_ink, from, n - from, crate::analyze::BAND_INK_MIN)
                && band_static_across_clip(
                    dec,
                    side_rect(hi0, matches!(rot, Rotation::Cw90)),
                    in_frame,
                    out_frame,
                    cancel,
                )?
        } else {
            false
        };
        let lo = if !keep_all && lo_is_ui { lo0 } else { 0 };
        let hi = if !keep_all && hi_is_ui { hi0 } else { 0 };
        if std::env::var("V2L_DEBUG_BAND").is_ok() {
            let n = 48usize;
            let head: Vec<String> = (0..n.min(cols.len()))
                .map(|x| format!("{:.1}", cols[x]))
                .collect();
            let tail: Vec<String> = (cols.len().saturating_sub(n)..cols.len())
                .map(|x| format!("{:.1}", cols[x]))
                .collect();
            let shead: Vec<String> = (0..n.min(stats.col_ink.len()))
                .map(|x| format!("{:.3}", stats.col_ink[x]))
                .collect();
            let stail: Vec<String> = (stats.col_ink.len().saturating_sub(n)..stats.col_ink.len())
                .map(|x| format!("{:.3}", stats.col_ink[x]))
                .collect();
            eprintln!(
                "[band] nb={}x{} lo={lo0}->{lo} hi={hi0}->{hi}\n  nb_head(0..{})={}\n  nb_tail={}\n  ink_head={}\n  ink_tail={}",
                nb.0,
                nb.1,
                n,
                head.join(" "),
                tail.join(" "),
                shead.join(" "),
                stail.join(" ")
            );
        }
        if lo + hi > 0 {
            // v2.2 实测反馈 ②：判据只说「这里有条」，没说「切在哪儿」。把边界
            // 吸附到真正的分界上 —— 有硬亮度台阶就切在台阶上，没有就切在固定
            // 元素自己的墨迹外沿，绝不落在字中间（见 `analyze::snap_cut`）。
            let cap = (stats.col_ink.len() as f32 * 0.45) as usize;
            let col_act = crate::analyze::activity_from_std(&cols);
            let lo = snap_from_edge(&stats.col_ink, &stats.col_mean, &col_act, lo, false, cap, 0.18);
            let hi = snap_from_edge(&stats.col_ink, &stats.col_mean, &col_act, hi, true, cap, 0.18);
            // 旋转图的列 = 源图的行，方向要按旋转正负号分清楚：
            //   CW90 ：列 x' = h-1-y → 低列是源图**下**边，高列是上边
            //   CCW90：列 x' = y     → 低列是源图**上**边，高列是下边
            let (y0, y1) = match rot {
                Rotation::Cw90 => (base.y0 + hi as i32, base.y1 - lo as i32),
                _ => (base.y0 + lo as i32, base.y1 - hi as i32),
            };
            if y1 - y0 >= 40 {
                match rot {
                    Rotation::Cw90 => {
                        side_top = hi;
                        side_bot = lo;
                    }
                    _ => {
                        side_top = lo;
                        side_bot = hi;
                    }
                }
                base = Rect::new(base.x0, y0, base.x1, y1);
                stats = if opts.auto_overlay {
                    crate::analyze::analyze_maps(dec, &samples, base, rot, cancel)?
                } else {
                    analyze(dec, &samples, base, rot, cancel)?
                };
                reasons_early.push(format!(
                    "横版：已从画面两端切掉 {lo} + {hi} 行整条 UI（任务栏/播放器栏之类）"
                ));
            }
        }
    } else if rot == Rotation::None && nb.0 > 0 {
        // 竖版：左右两侧的固定元素（侧边工具栏、滚动条、状态柱）。
        // 放到下面（top/bottom 定下来之后）再判 —— 需要"只看内容行"的列活动度，
        // 否则整幅地图/横幅压着的边缘列会被误判成侧边固定元素。
    }

    // 上下固定条取两套判据的并集：全片方差（经典状态栏）+ 相邻帧差分（自带小动作的 UI 栏）
    // 再做一次「墨迹校验」（v2.1）：候选条内要有边缘像素才认，画卷留白一律不认。
    let mut t = 0u32;
    let mut b = 0u32;
    let (mut t_nb, mut b_nb) = (0u32, 0u32);
    // 相邻帧差分算出来的逐行活动度（v2.5 起给吸附用）。
    // 为什么不能拿 `stats.act`（全片时间方差的归一）去吸附：半透明导航条底下一直在动，
    // 它的时间方差与内容同一量级，`stats.act` 判它是「流动的内容」，于是吸附会
    // **把条缩小**、把条自己那几行（含条顶那条亮边）留进拼接区 —— 实测 11-29 素材
    // 由 153 行缩到 132 行，那 21 行固定像素每一帧都在，长图里就每隔一段冒一条白亮线。
    let mut nb_rows_act: Option<Vec<f32>> = None;
    // v2.6：相邻帧差分的**原始**逐行均值（未归一）。边缘条长度按它的绝对门限算，
    // 这样判定与拖框/裁区无关（旧写法按内容中位归一，整幅给 1191、裁到 2270 高给 1146）。
    let mut nb_rows_raw: Option<Vec<f32>> = None;
    if nb.0 > 0 {
        let rows = crate::analyze::row_means(&nb.2, nb.0, nb.1);
        if std::env::var("V2L_DEBUG_BAND").is_ok() {
            let n = 48usize;
            let head: Vec<String> = (0..n.min(rows.len())).map(|y| format!("{:.1}", rows[y])).collect();
            let tail: Vec<String> = (rows.len().saturating_sub(n)..rows.len())
                .map(|y| format!("{:.1}", rows[y]))
                .collect();
            let ihead: Vec<String> = (0..n.min(stats.row_ink.len()))
                .map(|y| format!("{:.3}", stats.row_ink[y]))
                .collect();
            let itail: Vec<String> = (stats.row_ink.len().saturating_sub(n)..stats.row_ink.len())
                .map(|y| format!("{:.3}", stats.row_ink[y]))
                .collect();
            eprintln!(
                "[rows_nb] rot={rot:?} h={}\n  head(0..{})={}\n  tail={}\n  ink_head={}\n  ink_tail={}",
                rows.len(),
                n,
                head.join(" "),
                tail.join(" "),
                ihead.join(" "),
                itail.join(" ")
            );
        }
        let rows_act = crate::analyze::activity_from_std(&rows);
        // v2.6：边缘条长度改用**绝对**门限的静止前缀。旧写法是「按内容中位归一的
        // 0.35 相对门限 + 6% 累计容差」，两个病都实测到了：同一素材整幅跑给 1191、
        // 裁到 2270 高给 1146（判定随拖框漂移）；6% 容差让条一路吞进 37~82 行内容。
        let cap_rows = (rows.len() / 2).max(8);
        let t2 = crate::analyze::still_prefix(&rows, cap_rows) as u32;
        let b2 = crate::analyze::still_suffix(&rows, cap_rows) as u32;
        // v2.6：磨砂/半透明条自己的行差分也有 2 点几（透出下面的滚动内容），
        // 绝对门限只数得出它的一部分。再走一路「更平 + 变化只有内容一半」的续长。
        let rows_rev: Vec<f32> = rows.iter().rev().copied().collect();
        let st = &stats.row_struct;
        let st_rev: Vec<f32> = st.iter().rev().copied().collect();
        let t2 = crate::analyze::soft_edge_run(&rows, st, t2 as usize, cap_rows).max(t2 as usize) as u32;
        let b2 = crate::analyze::soft_edge_run(&rows_rev, &st_rev, b2 as usize, cap_rows).max(b2 as usize) as u32;
        t_nb = t2;
        b_nb = b2;
        t = t.max(t2);
        b = b.max(b2);
        nb_rows_act = Some(rows_act);
        nb_rows_raw = Some(rows);
    }
    t = t.max(stats.top);
    b = b.max(stats.bottom);
    // 半透明固定条（手机系统导航条这种）靠差分判不出：底下内容一直在动，
    // 差分只被压到内容的 1/4~1/3。但它有一个差分看不见的特征：
    // **时间方差比内容区小一大截**（实测 9 vs 44），于是再走一路贴边扫描，与上面两路取并。
    let (t_edge, b_edge) = edge_band_scan(&stats.row_std, &stats.row_ink);
    t = t.max(t_edge);
    b = b.max(b_edge);
    // 墨迹校验：没墨迹的候选条一律不裁（留白、纯色页边、纯色页头都不动）
    let h_ink = stats.row_ink.len();
    // v2.6 用户口径：极窄的纯色条没有图案，但「与相邻活动像素有明显亮度/色彩差异
    // 且固定不动」同样成立 → 也算边缘固定条（黑边、手势条、纯色分隔带）。
    let narrow_ok = |from: usize, len: usize, mean: &[f32]| -> bool {
        crate::analyze::band_narrow_contrast(mean, from, len, 8, 8, 24.0)
    };
    if t > 0
        && !crate::analyze::band_has_ink(&stats.row_ink, 0, (t as usize).min(h_ink), crate::analyze::BAND_INK_MIN)
        && !narrow_ok(0, (t as usize).min(h_ink), &stats.row_mean)
    {
        t = 0;
    }
    if b > 0 {
        let from = h_ink.saturating_sub(b as usize);
        let len = h_ink - from;
        // 底条要「从下面数」，所以把剖面反过来再问色差
        let mean_rev: Vec<f32> = stats.row_mean.iter().rev().copied().collect();
        if !crate::analyze::band_has_ink(&stats.row_ink, from, len, crate::analyze::BAND_INK_MIN)
            && !narrow_ok(0, len, &mean_rev)
        {
            b = 0;
        }
    }
    if !opts.detect_bands {
        // 数学一致性测试：不给任何条，`rect` 原样
        t = 0;
        b = 0;
    }
    if t > 0 || b > 0 {
        // v2.2 实测反馈 ②：同上，边界要吸附到真正的分界（硬亮度台阶 / 墨迹外沿）。
        let cap = (h_ink / 2).max(8);
        // 0.35（不是 0.18）：半透明导航条压在滚动内容上时，它的活动度只有内容的
        // 1/5~1/4（实测 0.19 一档）。按 0.18 判，整条会被当成「滚动的内容」。
        let (t_before, b_before) = (t, b);
        // 活动度优先用相邻帧差分那一路（它才看得见半透明固定条）；长度不一致
        // （横版切条之后统计重算过、行数变了）时退回全片方差那一路。
        let act_rows: &[f32] = match nb_rows_act.as_deref() {
            Some(v) if v.len() == stats.row_ink.len() => v,
            _ => &stats.act,
        };
        t = snap_from_edge(&stats.row_ink, &stats.row_mean, act_rows, t, false, cap, 0.35);
        b = snap_from_edge(&stats.row_ink, &stats.row_mean, act_rows, b, true, cap, 0.35);
        // 边界只差 1~2 行（框正好压在条沿上）时，按「整条排除」处理：这 1~2 行
        // 是膜的边，不是内容，留给拼接就一定会露出来。
        if t > 0 && t <= 2 {
            t = t.max(t_edge);
        }
        if b > 0 && b <= 2 {
            b = b.max(b_edge);
        }
        // v2.6 硬下限：已确认「一整段都静止」的行一条也不许留在拼接区。
        // 12-30 素材就是 snap 把边界从 1109 往回拉到 1086，把 23 行静止条尾
        // 留成内容，每个拼接块起点各带一条亮带（181 处）。
        t = t.max(t_nb);
        b = b.max(b_nb);
        // v2.6.3：`snap` 只许把边界往外挪，不许缩回 `edge` 的判定以内。
        // `edge_band_scan` 给的是「时间方差小 + 有墨迹」的连续行，它是条自己的膜；
        // `snap` 拿活动度判边界时，半透明条最上沿透出下面滚动的内容，活动度偏高，
        // 于是把边界收回 1 行（实测 12-30：edge=133 → snap=132）。那 1 行是压在白底上
        // 的半透明膜（灰度 228），当内容拼进去后，落在深色区域就是一条贯穿全宽的
        // 白亮线（22-38 成图 y=2175/2188/2276）。宁可多裁 1 行，也不能留。
        t = t.max(t_edge);
        b = b.max(b_edge);
        // v2.6 贴边容差 8 px：条外还贴着一条静止窄条（条与屏幕边之间夹了几像素）时
        // 一起吞进来，避免它被当内容逐块重复。
        if let Some(rows) = nb_rows_raw.as_deref() {
            t = crate::analyze::swallow_sliver(rows, &stats.row_ink, &stats.row_mean, t as usize, 8) as u32;
            let rows_rev: Vec<f32> = rows.iter().rev().copied().collect();
            let ink_rev: Vec<f32> = stats.row_ink.iter().rev().copied().collect();
            let mean_rev: Vec<f32> = stats.row_mean.iter().rev().copied().collect();
            b = crate::analyze::swallow_sliver(&rows_rev, &ink_rev, &mean_rev, b as usize, 8) as u32;
        }
        // v2.6.8：恢复 v1.2 式边界余量（对齐 pycore `_fixed_bands` 的 +h*0.005）。
        // 膜与内容交界那条中性灰描边行，时间方差与内容同级，静止性 / snap 都会把
        // 它算成内容留在裁区，每段拼接首行贴入即形成贯穿灰线。判定边界再内收一小段，
        // 把这段过渡描边一并裁掉。余量只叠加在**已确认有固定条**的那一侧（t>0 / b>0），
        // 另一侧本就无条的不许借余量裁内容；余量后中间内容不足 40 行则回退，不裁空。
        let margin_on = std::env::var("V2L_BAND_MARGIN").map(|v| v != "0").unwrap_or(true);
        let margin = if margin_on {
            ((stats.row_mean.len() as f32) * 0.005).round() as u32
        } else {
            0
        };
        let t_margin = if t > 0 { t.saturating_add(margin) } else { t };
        let b_margin = if b > 0 { b.saturating_add(margin) } else { b };
        if stats.row_mean.len().saturating_sub(t_margin as usize + b_margin as usize) >= 40 {
            t = t_margin;
            b = b_margin;
        }
        if std::env::var("V2L_DEBUG_BAND").is_ok() {
            eprintln!(
                "[bands] nb={t_nb}/{b_nb} stats={}/{} edge={t_edge}/{b_edge} → 合={t_before}/{b_before} → snap={t}/{b}",
                stats.top, stats.bottom
            );
        }
    }
    // 临时取证：打印上/下边界附近逐行的 mean/act/std/ink，定过渡台阶门槛。
    if std::env::var("V2L_DEBUG_BAND").is_ok() {
        let hh = stats.row_mean.len();
        for (tag, c) in [("top", t), ("bot", b)] {
            let c = c as usize;
            let lo: usize = if tag == "top" { c.saturating_sub(6) } else { hh.saturating_sub(c + 6) };
            let hi: usize = if tag == "top" { (c + 6).min(hh) } else { hh.saturating_sub(c) };
            let mut s = format!("[{tag} cut={c}] ");
            for y in lo..hi {
                s += &format!(
                    " y{}:m{:.0}/a{:.2}/s{:.1}/i{:.2}",
                    y,
                    stats.row_mean[y],
                    stats.act.get(y).copied().unwrap_or(0.0),
                    stats.row_std[y],
                    stats.row_ink.get(y).copied().unwrap_or(0.0)
                );
            }
            eprintln!("{s}");
        }
    }
    // 关掉「自动去除边缘固定元素」时，横版的首尾两端条不能丢（v2.2 实测反馈）：
    // 旋转后它们落在滚动轴的端部，留在画布里会被逐帧重复追加、把字拉毛，
    // 所以照样裁掉、照样不参与拼接，拼完再用 `KeepBands` 把一帧的整块贴回
    // （对横版长图来说就是贴在左右两端，符合「保留一个完整范例」的口径）。
    // v2.6.6（2026-12-31 归因）：选框边界紧贴固定 UI 时，再向内收 4 行。
    //
    // 实测 22-39 素材，只改选框上边界一个变量（其余参数不动）：
    //   上边界 1105/1107/1109 → 成图整行突变 45 处
    //   上边界 1111 → 18 处；1113/1117 → 14 处
    // 门槛卡在 1109~1111 之间。1109 是那层膜（原图 y1104~1108 亮度恒定 244~249）
    // 之后的第一个内容行，它与膜交界：同一行在相邻帧里亮度是 251 / 226 / 221，
    // 帧间根本不稳定。反向拼接走 `push_head`，每一块都从画布首行起步，
    // 首行既不是纯内容又不是纯固定，接缝就稳定地错 1 行 —— 长图上就是那条
    // 贯穿全宽、在白区显灰、在彩色图标区显对撞色的横带。
    //
    // 为什么不用「差分够不够大」来认这两行：选区顶部这一带的相邻帧差分只有
    // 5.0~9.0（膜压着内容，差分被压平），1111 起的纯内容也只有 5.4~6.2，
    // 两者分辨不开。所以改成「只看框外紧邻的那几行是否真的一直不动」：
    // 是，说明框压着固定 UI 的边缘，往里让 4 行；不是，绝不乱动。
    // 2026-12-31 晚：这套「边界内收 4 行」实测无效（22-39 仍是 45 处整行突变，
    // 用户目测与 v2.6.4 相当甚至更差），已退回 v2.6.3 行为，默认不生效。
    // 保留为 V2L_EDGE_SKIP=1 的实验开关，只为以后复核这条思路是否真有作用。
    if rot == Rotation::None && std::env::var("V2L_EDGE_SKIP").is_ok() {
        const EDGE_SKIP: u32 = 4;
        if base.y0 >= EDGE_SKIP as i32 {
            let probe = Rect::new(base.x0, base.y0 - EDGE_SKIP as i32, base.x1, base.y0);
            if band_static_across_clip(dec, probe, opts.in_frame, out_frame, cancel)? {
                t = t.max(EDGE_SKIP);
            }
        }
        if base.y1 + EDGE_SKIP as i32 <= first.height as i32 {
            let probe = Rect::new(base.x0, base.y1, base.x1, base.y1 + EDGE_SKIP as i32);
            if band_static_across_clip(dec, probe, opts.in_frame, out_frame, cancel)? {
                b = b.max(EDGE_SKIP);
            }
        }
    }
    let (top, bottom) = (t, b);

    // 竖版：左右两侧的固定元素（侧边工具栏、滚动条、状态柱）。
    // 判据比上下条更严，理由：竖版页面本身常常在左右留出整块纯色页边，
    // 那属于内容，裁掉会把卡片贴边切掉。所以这里要求
    // ① 只看**内容行**（去掉上下条）的列活动度都低；
    // ② 这一列在内容行里有墨迹（真的画着东西，不是页边空白）——
    //    v2.6 起「极窄 + 与内容有明显色差」也算（纯色手势条/分隔带）；
    // ③ 条要窄（≤ 6% 宽）—— 侧边工具栏/滚动条都是窄条，宽条多半是页边。
    // v2.6：切下来的列不再「直接消失」，而是记进 `KeepBands` 的左右栏，
    // 拼完由 `compose::add_side_cols` 原位保留一次、余下高度按尾行像素延展
    // （用户口径：压着长边的固定元素，长边占位全程由头/尾像素拉伸适配）。
    let (mut side_l, mut side_r) = (0u32, 0u32);
    // v2.6.1 实测反馈：竖幅左右长边出现可疑涂抹（贴回时按「尾行像素」拉伸，
    // 44 列一旦判错就是把地图糊成一条）。按用户指令改为**保留、不裁、不贴回、
    // 不拉伸**：整段侧边判定默认关闭，代码留着，`SIDE_BANDS_ON` 改回 true 即可复测。
    const SIDE_BANDS_ON: bool = false;
    if SIDE_BANDS_ON && opts.auto_band && opts.detect_bands && rot == Rotation::None && nb.0 > 0 && nb.1 > 0 {
        let w = nb.0;
        let y0 = (top as usize).min(nb.1);
        let y1 = nb.1.saturating_sub(bottom as usize).max(y0 + 1);
        let mut cols = vec![0f32; w];
        for x in 0..w {
            let mut acc = 0f32;
            for y in y0..y1 {
                acc += nb.2[y * w + x];
            }
            cols[x] = acc / (y1 - y0).max(1) as f32;
        }
        let (lo0, hi0) = fixed_cols(&cols);
        let cap = ((w as f32 * 0.06) as u32).max(4);
        let col_ink_n = stats.col_ink.len();
        let col_mean_rev: Vec<f32> = stats.col_mean.iter().rev().copied().collect();
        // v2.6：侧边条必须先过「与周边活动像素有明显亮度/色彩差异」这道硬指标
        // （用户口径）。不加这条，12-30/11-29 素材会把左侧 44 列**地图内容**
        // （白色卡片内部在相邻帧差分里几乎为零）当成侧边条切掉 —— v2.5 的成图
        // 只有 1036 宽就是这个误判；切掉再拉伸贴回等于把内容糊成一条。
        let lo = if lo0 > 0 && lo0 <= cap {
            let len = (lo0 as usize).min(col_ink_n);
            let contrast = crate::analyze::band_narrow_contrast(&stats.col_mean, 0, len, 8, 8, 24.0);
            let patterned = crate::analyze::band_has_ink(&stats.col_ink, 0, len, crate::analyze::BAND_INK_MIN);
            if contrast && (patterned || lo0 <= 8) {
                lo0
            } else {
                0
            }
        } else {
            0
        };
        let hi = if hi0 > 0 && hi0 <= cap {
            let from = col_ink_n.saturating_sub(hi0 as usize);
            let len = col_ink_n - from;
            let contrast = crate::analyze::band_narrow_contrast(&col_mean_rev, 0, len, 8, 8, 24.0);
            let patterned = crate::analyze::band_has_ink(&stats.col_ink, from, len, crate::analyze::BAND_INK_MIN);
            if contrast && (patterned || hi0 <= 8) {
                hi0
            } else {
                0
            }
        } else {
            0
        };
        if std::env::var("V2L_DEBUG_BAND").is_ok() {
            eprintln!("[band] 竖版侧边 lo={lo0}->{lo} hi={hi0}->{hi} cap={cap}");
        }
        // v2.6：侧边也先按绝对静止前缀定长（与上下条同一口径），再吸附
        let act_n = stats.col_ink.len();
        let cap_cols = (act_n / 2).max(8);
        let p_lo = crate::analyze::still_prefix(&cols, cap_cols) as u32;
        let p_hi = crate::analyze::still_suffix(&cols, cap_cols) as u32;
        let mut lo = lo.max(p_lo);
        let mut hi = hi.max(p_hi);
        // 贴边容差 8 px（列版）
        lo = crate::analyze::swallow_sliver(&cols, &stats.col_ink, &stats.col_mean, lo as usize, 8) as u32;
        let cols_rev: Vec<f32> = cols.iter().rev().copied().collect();
        let col_ink_rev: Vec<f32> = stats.col_ink.iter().rev().copied().collect();
        hi = crate::analyze::swallow_sliver(&cols_rev, &col_ink_rev, &col_mean_rev, hi as usize, 8) as u32;
        // v2.2 实测反馈 ②：侧边同样吸附到分界上
        let sn = (stats.col_ink.len() as f32 * 0.06) as usize;
        let col_act = crate::analyze::activity_from_std(&cols);
        let lo = snap_from_edge(&stats.col_ink, &stats.col_mean, &col_act, lo, false, sn, 0.18).max(p_lo);
        let hi = snap_from_edge(&stats.col_ink, &stats.col_mean, &col_act, hi, true, sn, 0.18).max(p_hi);
        if (lo + hi) > 0 && base.width() as u32 > lo + hi + 40 {
            base = Rect::new(base.x0 + lo as i32, base.y0, base.x1 - hi as i32, base.y1);
            side_l = lo;
            side_r = hi;
            stats = if opts.auto_overlay {
                crate::analyze::analyze_maps(dec, &samples, base, rot, cancel)?
            } else {
                analyze(dec, &samples, base, rot, cancel)?
            };
            reasons_early.push(format!(
                "已从画面左右切掉 {lo} + {hi} 列固定元素（侧边工具栏/滚动条之类），拼接成品会在左右端各保留一次"
            ));
        }
    }
    // 裁区始终写「源图坐标」：frame_at 先按它裁、再旋转。
    // 旋转后的行 = 源图的列，所以旋转坐标里的上/下条要折回源图的左/右列。
    let rect = band_rect(base, rot, top, bottom);
    if rect.width() < 40 {
        return Err(StitchError::NoContent);
    }    // 拼接坐标系（= 旋转后）的宽高
    let (cw, ch) = match rot {
        Rotation::None => (rect.width() as u32, rect.height() as u32),
        _ => (rect.height() as u32, rect.width() as u32),
    };
    if ch < 40 {
        return Err(StitchError::NoContent);
    }

    // 「关掉自动去边缘固定元素 → 条保留一份贴回长图两端」（v2.1 实测反馈 ③）。
    // 竖版：上条贴最上方、下条贴最下方；横版：旋转后的上下条就是源图的首尾两端
    // （屏幕左右边缘那条固定覆盖物），逆旋转之后它们落在横版长图的左右两端，
    // 同样「保留一个完整范例」—— 这是 v2.2 补的，此前对横版直接丢弃。
    // v2.3：不再有「自动去除边缘固定元素」开关。边缘固定元素一律
    // 「不参与拼接 + 拼完在成品对应端原样保留一次」（用户手动框选负责排除）。
    let mut keep_bands: Option<KeepBands> = if top > 0
        || bottom > 0
        || side_top > 0
        || side_bot > 0
        || side_l > 0
        || side_r > 0
    {
        Some(KeepBands {
            top,
            bottom,
            top_frame: in_frame,
            bot_frame: in_frame,
            side_top,
            side_bot,
            side_top_frame: in_frame,
            side_bot_frame: in_frame,
            side_l,
            side_r,
            side_l_frame: in_frame,
            side_r_frame: in_frame,
            x_start: 0,
        })
    } else {
        None
    };

    // 权重直接用「这一行在动」的活动度：静止行不该投票，否则会把位移拉回 0。
    // 横版不能这么给（v2.2 实测）：旋转后的「行」是源图的**列**，而 `stats.act` 是按
    // 源图行统计的，长度等于源图高、跟 ch 不是一个坐标系 —— 以前横版凑巧被整列 UI
    // 裁切把两个尺寸压成相等才没炸。横版一律给等权 1.0（试过用相邻帧差分的列活动度，
    // 反而更差：实测把整幅切成 20 多像素宽的竖条、文字被刀切成片）。
    let weights: Vec<f32> = if rot == Rotation::None {
        let w: Vec<f32> = stats
            .act
            .iter()
            .skip(top as usize)
            .take(ch as usize)
            .copied()
            .collect();
        if w.len() == ch as usize {
            w
        } else {
            vec![1.0; ch as usize]
        }
    } else {
        vec![1.0; ch as usize]
    };

    if std::env::var("V2L_DEBUG_AXIS").is_ok() {
        eprintln!("[axis] rot={rot:?} base={base:?} rect={rect:?} cw={cw} ch={ch} top={top} bottom={bottom}");
    }
    if std::env::var("V2L_DEBUG_ROWS").is_ok() {
        let h = stats.act.len();
        let head: Vec<String> = (0..h.min(160)).map(|y| format!("{:.2}", stats.act[y])).collect();
        let tail: Vec<String> = (h.saturating_sub(160)..h)
            .map(|y| format!("{:.2}", stats.act[y]))
            .collect();
        let hd: Vec<String> = (0..h.min(160)).map(|y| format!("{:.1}", stats.row_std[y])).collect();
        let td: Vec<String> = (h.saturating_sub(160)..h)
            .map(|y| format!("{:.1}", stats.row_std[y]))
            .collect();
        eprintln!(
            "[rows] h={h} top={top} bottom={bottom}\n  act_head={}\n  act_tail={}\n  std_head={}\n  std_tail={}",
            head.join(" "),
            tail.join(" "),
            hd.join(" "),
            td.join(" ")
        );
    }
    let mut canvas = Canvas::new(cw);
    let mut prev = frame_at(dec, in_frame, rect, rot, cancel)?;
    // prev 的行剖面缓存：本轮算出来的 p_cur 直接给下一轮当 p_prev，
    // 省掉一次全幅行剖面（1080×1920 上约 3~4 ms/对）。
    let mut prev_profile: Option<Vec<f32>> = Some(row_profile(&prev.data, prev.width, prev.height));
    canvas.push_rows(&prev.data);
    canvas.assign_src_rows(0, ch);
    // 来源账：首帧整块
    let mut plan: Vec<Seg> = vec![Seg {
        frame: in_frame,
        dst_row: 0,
        rows: ch,
        src_row0: 0,
    }];

    let limit_h = canvas.limit_h();
    if canvas.height() > limit_h {
        return Err(StitchError::OverBudget {
            need_h: canvas.height(),
            limit_h,
        });
    }

    let est_total = (((out_frame - in_frame) / step).max(1)) as usize;
    let mut steps: Vec<StepLog> = Vec::with_capacity(est_total + 8);
    steps.push(StepLog {
        frame: in_frame,
        s: 0.0,
        conf: 1.0,
        rows: ch,
        accepted: true,
    });

    let mut low_conf = 0u32;
    let mut reverse_ok = 0u32;
    let mut reverse = 0u32;
    // 上长模式与「已向下追加的行数」：决定反向运动该补行还是按回滚跳过
    let mut up_mode = false;
    let mut appended: u32 = 0;
    let mut clipped = 0u32;
    let mut via_block = 0u32;
    let mut breakdowns = 0u32;
    let mut gap = 0u32;
    let mut anchor_frame = in_frame;
    // 最近一次被接受的有效运动方向（±1，0 表示还没动过），用于拆镜像双胞胎
    let mut last_dir: i32 = 0;
    let mut over_budget = false;
    let mut decode_fail = 0u32;
    let mut accepted_pairs: Vec<(u32, u32, i32)> = Vec::new();
    // 倾角探针：整段均匀取 ≤9 张小图（1/2 面积降采样），步末统一比角度
    let tilt_every = ((est_total / 8).max(1)) as usize;
    let mut tilt_small: Vec<Vec<u8>> = Vec::new();
    let mut tilt_w = 0usize;
    let mut tilt_h = 0usize;
    // 位移离群点：最近几步的位移（只收正向被接受的步）
    let mut recent_moves: Vec<f32> = Vec::new();
    let mut outlier_fixed = 0u32;

    // W3.5 自适应步长：
    // 目标是让每一步的位移落在 0.25×内容高 附近（下限 8px）。位移 = 速度 × 跨度，
    // 所以静止段步长放粗（最多 12 帧，省解码与匹配）、快段步长收细（最少 1 帧）。
    // 一步跨太大（位移 > 0.75×内容高，几乎没有重叠区）时退回锚点与当前帧的中点重试，
    // 这就是「静止帧之间缺重叠时抓滚动中间帧补衔接」的落点；
    // 每次折半，距离 1 即停，另有总预算兜底，不会发散。
    let mut stride: u32 = step.max(1);
    let mut densify = 0u32;
    let mut densify_left: u32 = 64;
    // 同一个锚点只回退一次：不限次数时会在「确实配不上」的段落里反复对半拆，
    // 一步变成十几步（test001 上 steps 从 76 涨到 552、长度反而掉到 2264）
    let mut retreated_at: u32 = u32::MAX;
    let mut k: usize = 0;
    let mut idx = in_frame.saturating_add(stride).min(out_frame);
    while idx > in_frame {
        k += 1;
        cancel.check().map_err(|_| StitchError::Cancelled)?;
        tick(
            &mut progress,
            2.0 + 96.0 * (idx - in_frame) as f32 / (out_frame - in_frame).max(1) as f32,
            "估计位移…",
        );

        let cur = match frame_at(dec, idx, rect, rot, cancel) {
            Ok(f) => f,
            Err(StitchError::Cancelled) => return Err(StitchError::Cancelled),
            Err(_) => {
                decode_fail += 1;
                if idx >= out_frame {
                    break;
                }
                idx = (idx + stride).min(out_frame);
                continue;
            }
        };

        let cur_profile = row_profile(&cur.data, cur.width, cur.height);
        if k % tilt_every == 0 && tilt_small.len() < 9 && ch >= 120 {
            // 面积降采样到 1/2 只为了测角度，几万像素就够
            let sw = (cur.width / 2).max(1);
            let sh = (cur.height / 2).max(1);
            if !tilt_small.is_empty() && (sw != tilt_w || sh != tilt_h) {
                // 尺寸变了（选区被夹过）：整批作废，避免错位比较
                tilt_small.clear();
            }
            tilt_w = sw;
            tilt_h = sh;
            tilt_small.push(crate::scene::downscale_mean(
                &cur.data,
                cur.width,
                cur.height,
                sw,
                sh,
            ));
        }
        let est = crate::profile::estimate_shift_pref(
            &GrayView {
                data: &prev.data,
                w: prev.width,
                h: prev.height,
            },
            &GrayView {
                data: &cur.data,
                w: cur.width,
                h: cur.height,
            },
            opts.max_shift,
            Some(&weights),
            prev_profile.as_deref(),
            Some(&cur_profile),
            last_dir,
        );

        // 位移离群点：本帧邻域「确实有一段稳定运动」时，才把明显跑偏的位移按中位修正。
        // 录屏常见「长时间不动 + 突然甩一屏」，邻域里全是 0 的时候把 380px 当成异常
        // 抹平，等于把整段运动抹掉 —— 所以邻域里必须有 ≥3 个大位移才敢判。
        let mut est_s = est.s;
        if est_s > 8.0 && recent_moves.len() >= 3 {
            let win = &recent_moves[recent_moves.len().saturating_sub(4)..];
            let mut big: Vec<f32> = win.iter().copied().filter(|&v| v > 8.0).collect();
            if big.len() >= 3 {
                let med = median_in_place(&mut big);
                let mut dev: Vec<f32> = win.iter().map(|v| (v - med).abs()).collect();
                let mad = median_in_place(&mut dev);
                if mad <= ch as f32 * 0.12
                    && (est_s - med).abs() > (mad * 4.0).max(ch as f32 * 0.25)
                {
                    outlier_fixed += 1;
                    est_s = med;
                }
            }
        }
        let mut est = crate::profile::ShiftEstimate {
            s: est_s,
            conf: est.conf,
            resid: est.resid,
            via_block: est.via_block,
        };

        // 人工指定：结果窗「偏移微调 → 应用并重拼」把这一帧的位移直接钉住。
        // 只认帧号完全相等的这一帧，所以不会像 v1.2 那样把偏移带到下一次任务里（F-03）。
        if let Some((f, s)) = opts.force {
            if f == idx {
                est.s = s as f32;
                est.conf = 1.0;
            }
        }

        // 跨度越长，允许的置信度越低（等价于按帧缩放门槛，v1.2 同款）
        let span = idx.saturating_sub(anchor_frame).max(1);
        let relax = (0.02 * (span / step).saturating_sub(1) as f32).min(0.15);
        let need = opts.conf_thr - relax;
        // 位移上限：超过内容高度 75% 就没多少重叠区，测出来多半是周期错锁
        let s_cap = (ch as f32 * 0.75).max(24.0) as i32;

        if est.via_block { via_block += 1; }
        let mut accepted = false;
        let mut rows = 0u32;
        let mut note_reject = false;
        if est.conf < need || est.s.abs() > s_cap as f32 {
            if est.s.abs() > s_cap as f32 {
                clipped += 1;
            } else {
                low_conf += 1;
            }
            // 跨太远（位移超重叠上限）或配上但不像（快段运动模糊）：退回锚点与当前帧的
            // 中点重测。关键是「往锚点方向退」—— 原来我让它继续往前推进，等于越走越远，
            // 锚点一直停在旧帧上，后面每一步都在跟几十帧前的内容比。
            let dist = idx.saturating_sub(anchor_frame);
            if dist >= 2 && densify_left > 0 && retreated_at != anchor_frame {
                let mid = anchor_frame + dist / 2;
                if mid > anchor_frame && mid < idx {
                    densify_left -= 1;
                    densify += 1;
                    retreated_at = anchor_frame;
                    steps.push(StepLog {
                        frame: idx,
                        s: est.s,
                        conf: est.conf,
                        rows: 0,
                        accepted: false,
                    });
                    stride = dist / 2;
                    idx = mid;
                    continue;
                }
            }
            note_reject = true;
        } else if est.s < -0.5 {
            // 反向运动（内容向下走，画面上方出现新内容）：`s=-m` 表示
            // `cur[y] ≈ prev[y-m]`，所以 cur 的最上 m 行在画布顶部之外，
            // 要**插到画布顶部**而不是追加到底部（v1.2 的 F-06：当时只会往后
            // 追加，反向段落被整段丢弃，画面上方那块内容永远进不了长图）。
            //
            // 只有「一开始就向下滚」才是真新内容；先向上滚过再反向是回滚到已拍
            // 区域，再写一次就是重复。判据刻意保守：
            // - 已经向下追加过行（`appended > 0`）→ 一律按回滚跳过；
            // - 还没追加过，且置信度要额外达到 0.62（比正向门限更严），才进入
            //   「向上长」模式。放宽这一步会让一次误判把整段视频带偏。
            let n0 = (-est.s).round() as i32;
            // v2.6.2：向上追加这条路同样要按像素钉准（这段素材全程走的就是它）
            let n = if n0 >= 0 {
                refine_rows(&canvas, cur.data.as_slice(), n0, canvas.width() as usize, idx, true)
            } else {
                n0
            };
            if std::env::var("V2L_DEBUG_MAD").is_ok() {
                let mad = overlap_mad(&canvas, &cur.data, cur.width, cur.height, n, true);
                eprintln!("[madH] f{idx} n={n} mad={mad:.2} conf={:.2}", est.conf);
            }
            let up_ok = up_mode || (appended == 0 && est.conf >= need.max(0.62));
            if n <= 0 {
                accepted = true;
            } else if !up_ok {
                reverse += 1;
            } else if canvas.height() + n as u32 > limit_h {
                over_budget = true;
                steps.push(StepLog {
                    frame: idx,
                    s: est.s,
                    conf: est.conf,
                    rows: 0,
                    accepted: false,
                });
                break;
            } else {
                canvas.push_head(&cur.data, n as u32);
                if std::env::var("V2L_DEBUG_REFINE").is_ok() {
                    eprintln!("[pushH] f{idx} n={n} H={}", canvas.height());
                }
                // 向上插入：所有已有段整体下移 n 行
                for sg in plan.iter_mut() {
                    sg.dst_row += n as u32;
                }
                plan.push(Seg { frame: idx, dst_row: 0, rows: n as u32, src_row0: 0 });
                rows = n as u32;
                accepted = true;
                up_mode = true;
                reverse_ok += 1;
            }
        } else {
            let n0 = est.s.round() as i32;
            if std::env::var("V2L_DEBUG_REFINE").is_ok() {
                eprintln!(
                    "[n0] f{idx} est={:.2} n0={} H={} ch={}",
                    est.s,
                    n0,
                    canvas.height(),
                    ch
                );
            }
            // v2.6.2：按像素把「这几行」钉准，消除接缝处的 1~4 行重复/错位
            let n = if n0 >= 0 {
                refine_rows(&canvas, cur.data.as_slice(), n0, canvas.width() as usize, idx, false)
            } else {
                n0
            };
            if std::env::var("V2L_DEBUG_MAD").is_ok() {
                let mad = overlap_mad(&canvas, &cur.data, cur.width, cur.height, n, false);
                eprintln!("[madT] f{idx} n={n} mad={mad:.2} conf={:.2}", est.conf);
            }
            if n <= 0 {
                // 画面没动：不写行，但更新锚点（等价于跳过重复帧）
                accepted = true;
            } else if canvas.height() + n as u32 > limit_h {
                over_budget = true;
                steps.push(StepLog {
                    frame: idx,
                    s: est.s,
                    conf: est.conf,
                    rows: 0,
                    accepted: false,
                });
                break;
            } else {
                canvas.push_tail(&cur.data, n as u32);
                if std::env::var("V2L_DEBUG_REFINE").is_ok() {
                    eprintln!("[pushT] f{idx} n={n} H={}", canvas.height());
                }
                plan.push(Seg {
                    frame: idx,
                    dst_row: canvas.height() - n as u32,
                    rows: n as u32,
                    src_row0: ch - n as u32,
                });
                rows = n as u32;
                accepted = true;
                appended += n as u32;
            }
        }

        let mut new_prev: Option<Frame> = None;
        if accepted {
            if est.s > 8.0 {
                last_dir = 1;
            } else if est.s < -8.0 {
                last_dir = -1;
            }
            if est.s.abs() >= 6.0 {
                // 给固定元素掩膜留样本：(前一锚帧, 本帧, 已知位移)
                accepted_pairs.push((anchor_frame, idx, est.s.round() as i32));
            }
            if est.s > 8.0 {
                recent_moves.push(est.s);
                if recent_moves.len() > 8 {
                    recent_moves.remove(0);
                }
            }
            new_prev = Some(cur);
            anchor_frame = idx;
            if gap > 0 {
                reasons_early
                    .push(format!("帧 {idx} 前有 {gap} 步无法定位，已跳过（该段内容可能缺失）"));
                gap = 0;
            }
        } else {
            if note_reject {
                gap += 1;
            }
            // 连续定位失败就断段重锚：不重锚的话锚点会永远停在旧帧上，
            // 后面每一帧都在跟几十帧前的内容比，位移变成纯噪声（实测手机录屏
            // 一次低置信度之后 200 多步全部崩掉）。
            if gap >= 6 {
                reasons_early.push(format!("帧 {idx} 起连续 {gap} 步定位失败，画面在此断开"));
                breakdowns += 1;
                new_prev = Some(cur);
                anchor_frame = idx;
                gap = 0;
            }
        }
        steps.push(StepLog {
            frame: idx,
            s: est.s,
            conf: est.conf,
            rows,
            accepted,
        });
        if let Some(p) = new_prev {
            prev = p;
            prev_profile = Some(cur_profile);
        }

        // ---- 步长自适应（W3.5）----
        // 只收不放：上限就是初始跨度（默认 3），只在「按当前跨度算出来每步位移太大」
        // 时收细。放粗试过（静止时涨到 12）：手机录屏一下子从 15749 掉到 12818 ——
        // 静止段末尾那几帧正是动作起点，跨度放粗就把动作整段跳过去了。
        let dist_now = idx.saturating_sub(anchor_frame).max(1) as f32;
        let v = est.s.abs() / dist_now;
        let target_d = ((0.25 * ch as f32).max(24.0)).min(0.35 * ch as f32);
        let want = if accepted {
            if v > 0.03 {
                (target_d / v).round().clamp(1.0, step as f32) as u32
            } else {
                step
            }
        } else {
            // 定位失败：收细一档再试，别在同一个跨度上反复撞墙
            (stride / 2).max(1)
        };
        stride = want.clamp(1, step.max(1));
        if idx >= out_frame {
            break;
        }
        idx = (idx + stride).min(out_frame);
    }
    tick(&mut progress, 99.0, "收尾…");
    if let Some(kb) = &mut keep_bands {
        // 底条取「最后一个被接受的帧」：那才是画面停住时的样子
        kb.bot_frame = anchor_frame;
    }
    if std::env::var("V2L_DEBUG_GRID").is_ok() {
        eprintln!(
            "[grid] step={step} steps={} densify={densify} clipped={clipped}",
            steps.len()
        );
    }

    // 倾角：相邻两张探针小图之间最像的角度。只报警、不补偿 —— 真斜到 2° 以上时
    // 任何平移模型都拼不直，偷偷旋转补偿会把内容整体拧一下，不如让用户重拍。
    let mut max_tilt = 0.0f32;
    let mut tilt_over = 0u32;
    if tilt_small.len() >= 2 && tilt_w >= 16 && tilt_h >= 16 {
        for pair in tilt_small.windows(2) {
            let t = crate::tilt::tilt_deg(&pair[0], &pair[1], tilt_w, tilt_h, 3.0, 0.5, 120);
            if t.abs() > max_tilt {
                max_tilt = t.abs();
            }
            if t.abs() > 2.0 {
                tilt_over += 1;
            }
        }
    }

    // ---- 压在内容上的固定元素（W2）----
    // 两条独立判据（v1.2 同名函数，代码注释原话「两者独立」）：
    // ① 运动一致性：屏幕位置没变、又不跟着内容滚走的像素；
    // ② 时间方差：整段几乎没变过、但内部有纹理的连通块。
    // 命中像素不写入，最后按同列最近有效像素回填。
    let mut fixed_mask: Option<Mask> = None;
    if opts.auto_overlay {
        tick(&mut progress, 99.0, "识别固定元素…");
        let mut parts: Vec<Mask> = Vec::new();
        if let Some(m) = motion_mask_pass(dec, &accepted_pairs, rect, rot, cw, ch, cancel)? {
            parts.push(m);
        }
        if let Some(m) = static_mask_pass(&stats, top, cw, ch) {
            parts.push(m);
        }
        if !parts.is_empty() {
            let mut u = parts.remove(0);
            for p in parts {
                for i in 0..u.w * u.h {
                    if p.raw()[i] != 0 {
                        let x = i % u.w;
                        let y = i / u.w;
                        u.set(x, y, true);
                    }
                }
            }
            if u.any() {
                // 膨胀 7 px：悬浮按钮的圆边、半透明底、抗锯齿一圈都得包进来，
                // 否则成品里会剩下一圈蓝边。v2.1 实测这条「胶囊按钮」在录屏里
                // 有轻微呼吸/位移，±3px 不够，残留成一道道细蓝弧，所以放到 ±7px
                // （掩膜本来只占内容区 2% 量级，多扩几像素代价可以忽略）。
                fixed_mask = Some(crate::mask::morph(&u, 15, 15, true));
            }
        }
        if let Some(mut m) = fixed_mask.take() {
            cancel.check().map_err(|_| StitchError::Cancelled)?;
            // 可恢复闸：补不出真像素的块整块放弃（原样保留，见 `prune_unfixable`）
            let dropped = prune_unfixable(&mut m, &plan, canvas.height(), ch);
            if dropped > 0 {
                reasons_early.push(format!(
                    "有 {dropped} 块固定元素在长图里找不到可替换的真像素，已原样保留"
                ));
            }
            if m.any() {
                canvas.fill_holes(&m);
                // 开发期金手指：把掩膜写成 PGM，方便对着长图核对「哪块被判成固定元素」。
                // core 不引 PNG 编码（零依赖），PGM 用 ffmpeg 一行就能转。
                if let Ok(path) = std::env::var("V2L_DUMP_MASK") {
                    let mut out = format!("P5\n{} {}\n255\n", m.w, m.h).into_bytes();
                    out.extend(m.raw().iter().map(|&b| if b != 0 { 255u8 } else { 0 }));
                    let _ = std::fs::write(path, out);
                }
                fixed_mask = Some(m);
            }
        }
    }

    // ---- 关掉开关时：把边缘固定条原样贴回长图两端（v2.1 实测反馈 ③）----
    // 关键点：条**不参与拼接**（参与就会被上一步的内容反复"拉毛"），
    // 而是拼完之后把一帧里的那条整块贴上去：顶条贴最上方、底条贴最下方。
    // 底条取**最后一个被接受的帧**的像素：半透明导航条透出的内容必须和它在长图
    // 最下方那一块的真实内容对齐（起点帧的内容早就滚走了）。
    let last_frame = plan.iter().map(|s| s.frame).max().unwrap_or(in_frame);
    let mut prepend_rows = 0u32;
    if let Some(kb) = keep_bands.as_mut() {
        kb.bot_frame = last_frame;
        kb.side_bot_frame = last_frame;
        kb.side_top_frame = in_frame;
    }
    if let Some(kb) = keep_bands {
        if kb.top > 0 {
            let rows = band_rows(dec, kb.top_frame, base, rot, true, kb.top, cancel)?;
            let n = (rows.len() / cw.max(1) as usize) as u32;
            if n > 0 {
                canvas.push_head(&rows, n);
                prepend_rows = n;
                for sg in plan.iter_mut() {
                    sg.dst_row += n;
                }
                // `push_head` 会自己给新行记 `src_rows = MAX`，掩膜不会作用到条上
            }
        }
        if kb.bottom > 0 {
            let rows = band_rows(dec, kb.bot_frame, base, rot, false, kb.bottom, cancel)?;
            if !rows.is_empty() {
                canvas.push_rows(&rows);
            }
        }
    }

    if let Some(kb) = keep_bands.as_mut() {
        kb.x_start = prepend_rows;
    }

    // 横版：拼接期间每一帧都转成了竖的，成品在这里转回横版（逆时针 90°）。
    // 长边仍是「拼接方向」，只是从竖直画布变成了横向长图。
    let mut out_w = cw;
    if rot != Rotation::None {
        tick(&mut progress, 99.5, "转回横版…");
        let (data, nw, nh) = crate::geom::rotate(
            canvas.data(),
            cw as usize,
            canvas.height() as usize,
            1,
            inverse_rot(rot),
        );
        let mut portrait = Canvas::new(nw as u32);
        portrait.push_rows(&data);
        debug_assert_eq!(portrait.height(), nh as u32);
        canvas = portrait;
        out_w = nw as u32;
    }

    // 两类记录分开：`reasons` 只装「内容可能缺失 / 可能错位」的真告警，
    // 正常动作（转向、保条、补像素、反补行、投票改写）走 `actions`，界面上是灰字。
    let mut reasons: Vec<String> = Vec::new();
    let mut actions: Vec<String> = Vec::new();
    if rot != Rotation::None {
        actions.push("横版：每帧先转 90° 参与拼接，成品已转回横版".to_string());
    }
    if skipped > 0 {
        actions.push(format!(
            "开头有 {:.1} 秒画面在别的页面（检测到镜头切换），已从切换处开始拼接",
            skipped as f64 / fps
        ));
    }
    if tilt_over >= 2 {
        reasons.push(format!(
            "倾角超限 {tilt_over} 处（最大 {max_tilt:.1}°），长图可能会越来越斜"
        ));
    }
    if outlier_fixed > 0 {
        actions.push(format!("{outlier_fixed} 步位移明显偏离前后文，已按邻域中位修正"));
    }
    if let Some(kb) = keep_bands {
        // 横版：旋转坐标里的上下条落在滚动轴两端，逆旋转之后就是横版长图的左右两端。
        let (a, b) = if rot == Rotation::None {
            ("上", "下")
        } else {
            ("左", "右")
        };
        let mut parts: Vec<String> = Vec::new();
        if kb.top > 0 {
            parts.push(format!("{a}端 {} 行", kb.top));
        }
        if kb.bottom > 0 {
            parts.push(format!("{b}端 {} 行", kb.bottom));
        }
        if kb.side_top > 0 || kb.side_bot > 0 {
            parts.push(format!(
                "成品上端 {} 行 / 下端 {} 行整条固定元素（保留一次，其后以该行背景色延展）",
                kb.side_top, kb.side_bot
            ));
        }
        actions.push(format!(
            "边缘固定元素不参与拼接：{}；成品里各保留一次（顶取第一帧、底取最后一帧）",
            parts.join("、")
        ));
    }
    if reverse_ok > 0 {
        actions.push(format!("{reverse_ok} 步为反向运动，已向画布顶部补行"));
    }
    if via_block > 0 {
        actions.push(format!("{via_block} 步经小块投票改写位移（周期宫格）"));
    }
    if reverse > 0 {
        actions.push(format!("{reverse} 步方向反转（回滚到已拍区域），已跳过以免重复"));
    }
    if low_conf > 0 {
        reasons.push(format!("{low_conf} 步位移置信度不足 {:.2}，已跳过", opts.conf_thr));
    }
    if clipped > 0 {
        reasons.push(format!("{clipped} 步位移超过内容高度 75%，按不可信跳过"));
    }
    if breakdowns > 0 {
        reasons.push(format!("{breakdowns} 处画面无法连续定位，已断开重锚（该段内容可能缺失）"));
    }
    if decode_fail > 0 {
        reasons.push(format!("{decode_fail} 帧解码失败，已跳过"));
    }
    if let Some(m) = &fixed_mask {
        actions.push(format!(
            "识别出压在画面上的固定元素（占内容区 {:.1}%）：不写入该处像素，改用同一内容行在别处的真像素补齐",
            100.0 * m.mean()
        ));
    }
    if over_budget {
        reasons.push(format!("达到画布高度上限 {limit_h} 行，结果被截断"));
    }
    reasons.extend(reasons_early);

    // 横版转回之后，长边落在画布的宽上；判「拼得太短」要取长边而不是同一条边
    let stitched_len = if rot == Rotation::None {
        canvas.height()
    } else {
        canvas.width()
    };
    let report = if stitched_len < ch / 2 || steps.iter().filter(|s| s.accepted).count() < 2 {
        QualityReport::Failed("有效帧过少，未能拼出可用长图".into())
    } else if over_budget {
        QualityReport::Incomplete(reasons)
    } else if !reasons.is_empty() {
        QualityReport::Warn(reasons)
    } else {
        QualityReport::Ok
    };

    tick(&mut progress, 100.0, "完成");
    Ok(StitchOutcome {
        canvas,
        report,
        actions,
        steps,
        width: out_w,
        top_cut: top,
        plan,
        rect,
        base,
        keep_bands,
        rot,
        mask: fixed_mask,
        bottom_cut: bottom,
    })
}

/// 半透明固定条的贴边扫描（v2.1 重做）。
///
/// 判据：**时间方差远低于内容区** 且 **有墨迹**（这一行里存在边缘像素）。
/// 纯留白满足第一条但没有墨迹，被第二条挡住（画卷留白不再被裁，W7 ③）；
/// 手机系统导航条是灰底 + 三个细线图标，方差远低于内容、墨迹也有（v2.1 ⑤）。
///
/// 返回 (顶, 底) 各多少行像固定条。上限各占半幅。
fn edge_band_scan(row_std: &[f32], row_ink: &[f32]) -> (u32, u32) {
    let h = row_std.len().min(row_ink.len());
    if h < 16 {
        return (0, 0);
    }
    // 内容区参考：取中间一半的方差中位（两端可能被固定条污染，不参与）
    let mut mid: Vec<f32> = row_std[h / 4..(h * 3 / 4).max(h / 4 + 1)].to_vec();
    let content = median_in_place(&mut mid);
    if content < 3.0 {
        return (0, 0); // 整幅都不动：没有滚动，谈不上「固定条」
    }
    let thr = content * 0.35 + 0.5;
    let limit = (h / 2).max(4);

    let walk = |from_end: bool| -> u32 {
        let mut count = 0u32;
        let mut miss = 0u32;
        let mut stop_at = None;
        for k in 0..limit {
            let y = if from_end { h - 1 - k } else { k };
            // v2.6：逐行不再要求「本行有墨迹」。用户口径里的「有内容」是**整条**的属性
            // （条内有字或图案），不是每一行的属性：磨砂底条两行图标之间是纯磨砂，
            // 逐行查墨迹会在 y=2297 就断（实测条长 134 只认到 101）。整条墨迹由
            // 后面的 `band_has_ink` 统一校验。
            let ok = row_std[y] < thr;
            if ok {
                count = k as u32 + 1;
                miss = 0;
            } else {
                miss += 1;
                // v2.6：容差由 6% 收到 1%（用户口径）。允许零星几行不合格（图标之间的
                // 纯色、采样噪声），成片不合格就停。
                if miss as f32 > crate::analyze::STILL_TOL * (k as f32 + 1.0) {
                    stop_at = Some((k, y, row_std[y], row_ink[y]));
                    break;
                }
            }
        }
        if std::env::var("V2L_DEBUG_BAND").is_ok() {
            match stop_at {
                Some((k, y, sd, ik)) => eprintln!(
                    "[edge] from_end={from_end} stop at k={k} y={y} std={sd:.1} ink={ik:.3} count={count}"
                ),
                None => eprintln!("[edge] from_end={from_end} finished limit count={count}"),
            }
        }
        if count < 4 {
            0
        } else {
            count
        }
    };
    let (top, bottom) = (walk(false), walk(true));
    if std::env::var("V2L_DEBUG_BAND").is_ok() {
        eprintln!("[edge] content_std={content:.1} thr={thr:.1} top={top} bottom={bottom}");
    }
    (top, bottom)
}

/// 中位数（原地排序，调用方自己给副本）。
fn median_in_place(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[v.len() / 2]
}

/// 镜头切换扫描：均匀取 ≤40 帧，缩到 64×64 灰度比相邻差，再挑最长一段的起点。
///
/// 只在 `auto_band` 时跑（与 v1.2 同款门限）：用户明确关掉自动处理时，
/// 不该悄悄改他的起止点。
fn scene_scan(
    dec: &mut dyn VideoDecoder,
    in_frame: u32,
    out_frame: u32,
    rect: Rect,
    rot: Rotation,
    cancel: &CancelToken,
) -> Result<Option<u32>, StitchError> {
    let span = out_frame.saturating_sub(in_frame);
    if span < 8 {
        return Ok(None);
    }
    let n = 40usize.min(span as usize + 1).max(8);
    let mut idxs: Vec<u32> = Vec::with_capacity(n);
    for i in 0..n {
        let f = in_frame + (span as u64 * i as u64 / (n as u64 - 1)) as u32;
        if idxs.last().copied() != Some(f) {
            idxs.push(f);
        }
    }
    if idxs.len() < 4 {
        return Ok(None);
    }
    let mut small: Vec<u8> = Vec::with_capacity(idxs.len() * 64 * 64);
    for &i in &idxs {
        let c = match frame_at(dec, i, rect, rot, cancel) {
            Ok(f) => f,
            Err(StitchError::Cancelled) => return Err(StitchError::Cancelled),
            Err(_) => return Ok(None),
        };
        small.extend_from_slice(&crate::scene::downscale_mean(
            &c.data,
            c.width,
            c.height,
            64,
            64,
        ));
    }
    Ok(crate::scene::prefix_cut(&small, &idxs, 64, 64, 0.45))
}

/// 运动一致性掩膜（W2）：取最多 16 对（相邻锚帧对）按已知位移投票。
///
/// 只解码这几十帧的灰度图，不为了几十处控件把整段视频重解码一遍（v1.2 同款配额）。
fn motion_mask_pass(
    dec: &mut dyn VideoDecoder,
    pairs: &[(u32, u32, i32)],
    rect: Rect,
    rot: Rotation,
    w: u32,
    ch: u32,
    cancel: &CancelToken,
) -> Result<Option<Mask>, StitchError> {
    if pairs.len() < 3 || ch < 40 || w < 40 {
        return Ok(None);
    }
    let max_pairs = 16usize;
    let sel: Vec<(u32, u32, i32)> = if pairs.len() > max_pairs {
        (0..max_pairs)
            .map(|i| pairs[i * pairs.len() / max_pairs])
            .collect()
    } else {
        pairs.to_vec()
    };
    let ww = w as usize;
    let hh = ch as usize;
    let mut votes = vec![0u16; ww * hh];
    let mut total = vec![0u16; ww * hh];
    let mut used = 0u32;
    for (ia, ib, s) in sel {
        cancel.check().map_err(|_| StitchError::Cancelled)?;
        let a = match frame_at(dec, ia, rect, rot, cancel) {
            Ok(f) => f,
            Err(StitchError::Cancelled) => return Err(StitchError::Cancelled),
            Err(_) => continue,
        };
        let b = match frame_at(dec, ib, rect, rot, cancel) {
            Ok(f) => f,
            Err(StitchError::Cancelled) => return Err(StitchError::Cancelled),
            Err(_) => continue,
        };
        if a.width as usize != ww || b.width as usize != ww {
            continue;
        }
        if a.data.len() < ww * hh || b.data.len() < ww * hh {
            continue;
        }
        motion_vote(&mut votes, &mut total, &a.data, &b.data, ww, hh, s);
        used += 1;
    }
    if used < 3 {
        return Ok(None);
    }
    Ok(crate::mask::motion_mask(&votes, &total, ww, hh))
}

/// 时间方差掩膜（W2）：整幅坐标 → 内容区坐标（去掉已判掉的上下固定条）。
fn static_mask_pass(stats: &RowStats, top: u32, w: u32, ch: u32) -> Option<Mask> {
    if stats.std_map.is_empty() || stats.mean_map.is_empty() {
        return None;
    }
    let fw = stats.width as usize;
    let fh = stats.height as usize;
    if fw != w as usize || fh == 0 {
        return None;
    }
    let m = crate::mask::overlay_mask(
        &stats.std_map,
        &stats.mean_map,
        fw,
        fh,
        top as usize,
        stats.bottom as usize,
    )?;
    let mut out = Mask::new(fw, ch as usize);
    let mut any = false;
    for y in 0..ch as usize {
        let sy = y + top as usize;
        if sy >= fh {
            break;
        }
        for x in 0..fw {
            if m.get(x, sy) {
                out.set(x, y, true);
                any = true;
            }
        }
    }
    if any {
        Some(out)
    } else {
        None
    }
}

/// 重叠区像素 MAD（灰度，抽样 3×3）：本步按估计位移贴上后，与画布已有内容在
/// 重叠行上的平均绝对差。对应 Python v1.2 `snap` 贴齐后比剖面失配那道闸。
///
/// `head`=向上长（反向）：cur 后 `ov` 行对画布开头；否则 cur 前 `ov` 行对画布末尾。
/// `n`=本步新增行数，`ov = ch - n`。
fn overlap_mad(canvas: &Canvas, cur: &[u8], w: usize, ch: usize, n: i32, head: bool) -> f32 {
    let n = n.max(0) as usize;
    let ov = ch.saturating_sub(n);
    let hgt = canvas.height() as usize;
    if ov < 4 || w == 0 || hgt < ov {
        return f32::INFINITY;
    }
    let mut acc: u64 = 0;
    let mut cnt: u64 = 0;
    let mut i = 0usize;
    while i < ov {
        let cy = if head { n + i } else { i };
        let ay = if head { i } else { hgt - ov + i };
        let coff = cy * w;
        let arow = canvas.row(ay as u32);
        let mut x = 0usize;
        while x < w {
            acc += (cur[coff + x] as i32 - arow[x] as i32).unsigned_abs() as u64;
            cnt += 1;
            x += 3;
        }
        i += 3;
    }
    if cnt == 0 {
        f32::INFINITY
    } else {
        acc as f32 / cnt as f32
    }
}

// ---------------------------------------------------------------------------
// v2.6.2：接缝行数的**像素级精修**
// ---------------------------------------------------------------------------
//
// 实测根因：位移估计 `est.s` 是浮点，取整后就带 1~4 行误差；每段的误差会让相邻
// 两段把同一段内容铺两遍（重复 2~8 行）。重复行在成图上是一条横贯整幅的浅色带：
// 落在纯白/浅灰区只差 1~2 级，肉眼几乎看不见；落在彩色图标或文字上就把内容切断、
// 透出别处的像素（紫图标上见到绿、绿图标上见到洋红），也正是「自动去除开/关都
// 一样」的原因 —— 它根本不经过掩膜，而发生在段规划阶段。
//
// 做法：不重估方向，只在估计值附近 ±REFINE_WIN 行拿**画布末尾的真实像素**当模板
// 逐行搜索，选出让接缝真正连续的整数行数。改善不明显的就一律不改（保守）。
const REFINE_ON: bool = true;
const REFINE_T: usize = 16; // 模板行数
const REFINE_COLS: usize = 64; // 抽样列数（够用且几乎不耗时）
const REFINE_WIN: i32 = 4; // ±搜索范围（v2.6.3：只修 1~4 行，窗口放宽会被周期纹理带偏）
const REFINE_GIVEUP: f32 = 12.0; // 最佳 SAD 超过它说明没有可信对齐，放弃
const REFINE_GAIN: f32 = 0.015; // 相对原估计至少改善 1.5% 才改（v2.6.3：1 行错位改善量本来就小）
// v2.6.7：接缝落缝优先选低信息行（空白 / 卡片间隙）。候选行成本 = 对齐 SAD +
// λ×缝衔接两行的墨迹度（边缘像素占比 0~1）。λ 单位灰度：满墨迹行最多罚这么多级，
// 避免信息项喧宾夺主、把缝从对齐最好的位置硬拽走。
const REFINE_INFO_LAMBDA: f32 = 4.0;
const REFINE_INK_EDGE: i32 = 2;

/// `head = true` 走反向/向上追加的路径（新内容从顶部插进画布），对齐关系是
/// `cur[m + oi] ≈ canvas[oi]`；`head = false` 是常规向下追加，关系是
/// `cur[ch-1-m-oi] ≈ canvas[h-1-oi]`。两条路都必须精修 —— 实测这段素材全程走
/// 了 head 这条路，只修 tail 等于没修。
fn refine_rows(canvas: &Canvas, cur: &[u8], n_est: i32, w: usize, idx: u32, head: bool) -> i32 {
    let dbg = std::env::var("V2L_DEBUG_REFINE").is_ok();
    // 归因实验用开关：V2L_NO_REFINE=1 时完全跳过精修，走原始估计值。
    if std::env::var("V2L_NO_REFINE").is_ok() {
        return n_est;
    }
    if !REFINE_ON || w == 0 || n_est < 0 {
        return n_est;
    }
    let ch = cur.len() / w;
    let h = canvas.height() as usize;
    let t = REFINE_T;
    if h < t + 2 || ch < t + 2 {
        return n_est;
    }
    // 模板行不能只看画布最靠边的那 16 行：接缝常常正好落在卡片之间的浅色带里，
    // 那几行到处都一样（方差≈0），对 k 完全不敏感，精修就会「看起来已经最优」
    // 而放过真正的 4 行重复。所以在最靠边 96 行里挑**方差最大的 16 行**当模板。
    let span = h.min(96);
    let stride = (w / REFINE_COLS).max(1);
    let cols: Vec<usize> = (0..w).step_by(stride).collect();
    if cols.is_empty() {
        return n_est;
    }
    let var_of = |y: usize| -> f32 {
        let r = canvas.row(y as u32);
        let n = cols.len() as f32;
        let m: f32 = cols.iter().map(|&x| r[x] as f32).sum::<f32>() / n;
        cols.iter()
            .map(|&x| {
                let d = r[x] as f32 - m;
                d * d
            })
            .sum::<f32>()
            / n
    };
    let crow = |oi: usize| -> usize {
        if head {
            oi
        } else {
            h - 1 - oi
        }
    };
    // v2.6.3：模板只取**接缝正上/正下这 4 行**。这是刻意的取舍：接缝错 1~2 行时，
    // 只有紧贴接缝的行会整行错开；而在 96 行里挑「方差最大 / 梯度最大」的行，
    // 选出来的常常与接缝无关，且卡片列表这类重复布局里到处都能配上，SAD 曲线
    // 平得像镜面 —— 实测 22-39 素材 344 次调用全部「批准原值」，就是这个原因。
    // 接缝落在白区时这 4 行同样没有区分度，但那种情况错 1 行本来也看不出来（无害）。
    let cand: Vec<(usize, f32)> = (0..4.min(span)).map(|oi| (oi, var_of(crow(oi)))).collect();
    let mean_var = cand.iter().map(|c| c.1).sum::<f32>() / cand.len().max(1) as f32;
    if mean_var < 4.0 {
        if dbg {
            eprintln!("[refine] f{idx} 模板方差 {mean_var:.1} 太低，放弃");
        }
        return n_est;
    }
    let picks: Vec<usize> = cand.iter().map(|c| c.0).collect();
    let t = picks.len();
    let tmax = *picks.iter().max().unwrap_or(&0);
    if ch < tmax + 2 {
        return n_est;
    }
    // k 越大，模板离 cur 的另一端越近，必须留够 tmax 行
    let kmax = (ch - 1 - tmax) as i32;
    if kmax < 0 {
        return n_est;
    }
    let lo = (n_est - REFINE_WIN).max(0).min(kmax);
    let hi = (n_est + REFINE_WIN).max(lo).min(kmax);
    let sad = |k: i32| -> f32 {
        let mut acc: u64 = 0;
        for &oi in &picks {
            let cy = if head {
                &cur[(k as usize + oi) * w..][..w]
            } else {
                &cur[((ch - 1) - k as usize - oi) * w..][..w]
            };
            let ay = canvas.row(crow(oi) as u32);
            for &x in &cols {
                acc += (cy[x] as i32 - ay[x] as i32).unsigned_abs() as u64;
            }
        }
        acc as f32 / (t * cols.len()) as f32
    };
    // 单行墨迹度：相邻像素差达阈值的占比（0~1）。缝衔接两行都越稀（空白 / 纯色卡片）越优先。
    let row_ink = |data: &[u8], y: usize, w: usize, hgt: usize| -> f32 {
        if y >= hgt {
            return 0.0;
        }
        let row = &data[y * w..][..w];
        let mut edge = 0u32;
        for x in 1..w {
            if (row[x] as i32 - row[x - 1] as i32).abs() >= REFINE_INK_EDGE {
                edge += 1;
            }
        }
        edge as f32 / (w - 1).max(1) as f32
    };
    let info = |k: i32| -> f32 {
        let cy = if head { k as usize } else { ch - 1 - k as usize };
        let ay = crow(0);
        let ci = row_ink(cur, cy, w, ch);
        let ai = row_ink(canvas.data(), ay, w, h);
        (ci + ai) * 0.5
    };
    let cost = |k: i32| sad(k) + REFINE_INFO_LAMBDA * info(k);
    if dbg && std::env::var("V2L_DEBUG_REFINE_FULL").is_ok() {
        let mut s = String::new();
        for k in lo..=hi {
            s.push_str(&format!(" {k}:sad{:.2}/ink{:.2}/c{:.2}", sad(k), info(k), cost(k)));
        }
        eprintln!("[curve] f{idx} head={head} n={n_est} |{s}");
    }
    let base = cost(n_est);
    let mut best_k = n_est;
    let mut best = base;
    for k in lo..=hi {
        if k == n_est {
            continue;
        }
        let v = cost(k);
        if v < best - 0.001 {
            best = v;
            best_k = k;
        }
    }
    if best > REFINE_GIVEUP || best > base * (1.0 - REFINE_GAIN) {
        if dbg {
            eprintln!("[refine] f{idx} n={n_est}(base {base:.2}) best {best_k}={best:.2} 放弃");
        }
        return n_est;
    }
    if dbg {
        eprintln!("[refine] f{idx} n={n_est}(base {base:.2}) -> {best_k}({best:.2})");
    }
    best_k
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 固定条换算：竖版切上下边，横版要折到左右列上
    #[test]
    fn band_rect_maps_to_source_columns_for_horizontal() {
        let base = Rect::new(0, 0, 100, 200);
        // 竖版：上条切上边、下条切下边
        let v = band_rect(base, Rotation::None, 10, 20);
        assert_eq!((v.x0, v.y0, v.x1, v.y1), (0, 10, 100, 180));
        // CW90：上条在左列（x0 右移），下条在右列（x1 左移）
        let cw = band_rect(base, Rotation::Cw90, 10, 20);
        assert_eq!((cw.x0, cw.y0, cw.x1, cw.y1), (10, 0, 80, 200));
        // CCW90：反过来，上条在右列、下条在左列
        let ccw = band_rect(base, Rotation::Ccw90, 10, 20);
        assert_eq!((ccw.x0, ccw.y0, ccw.x1, ccw.y1), (20, 0, 90, 200));
        // 裁完之后「拼接方向的长度」：竖版看 rect 的高（200-10-20），
        // 横版看 rect 的宽（100-10-20），两者对应源图不同的轴
        assert_eq!(v.height(), 170);
        assert_eq!(cw.width(), 70);
        assert_eq!(ccw.width(), 70);
        // 横版还要满足：旋转后的内容宽度 = rect 的高，拼接高度 = rect 的宽
        assert_eq!(cw.height(), 200);
        assert_eq!(ccw.height(), 200);
    }
    use crate::cancel::CancelToken;
    use crate::types::{Rational, VideoInfo};

    /// 合成素材：一张确定性的长图，按已知偏移切窗口当作「视频帧」。
    struct MockDecoder {
        img: Vec<u8>,
        img_w: usize,
        frame_h: usize,
        offsets: Vec<i32>,
        info: VideoInfo,
    }

    impl VideoDecoder for MockDecoder {
        fn info(&self) -> &VideoInfo {
            &self.info
        }
        fn read_frame(
            &mut self,
            index: u32,
            format: PixelFormat,
            _cancel: &CancelToken,
        ) -> Result<Frame, DecodeError> {
            let off = *self
                .offsets
                .get(index as usize)
                .ok_or(DecodeError::Eof { requested: index })?;
            let y0 = off.max(0) as usize;
            let w = self.img_w;
            let h = self.frame_h;
            let data = if y0 + h <= self.img.len() / w {
                self.img[y0 * w..(y0 + h) * w].to_vec()
            } else {
                vec![0u8; w * h]
            };
            Ok(Frame {
                width: w,
                height: h,
                format,
                data,
                index,
            })
        }
    }

    fn tall_image(w: usize, h: usize) -> Vec<u8> {
        let mut img = vec![0u8; w * h];
        let mut seed: u32 = 0x2468_ace1;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let mut v = 233u8;
                if y % 29 < 3 {
                    v = 46;
                }
                if (y / 29) % 4 == 1 && (x / 23) % 2 == 0 {
                    v = v.saturating_sub(70);
                }
                v = v.saturating_sub((seed >> 20) as u8 % 14);
                img[y * w + x] = v;
            }
        }
        img
    }

    fn make_decoder(offsets: Vec<i32>, w: usize, fh: usize, total_h: usize) -> MockDecoder {
        MockDecoder {
            img: tall_image(w, total_h),
            img_w: w,
            frame_h: fh,
            offsets,
            info: VideoInfo {
                width: w as u32,
                height: fh as u32,
                fps: Rational::new(10, 1),
                frames: 0,
                frames_estimated: false,
                duration_ms: 0,
                codec: "mock".into(),
                rotation: Rotation::None,
                full_range: false,
            },
        }
    }

    #[test]
    fn synthetic_scroll_reproduces_source_rows() {
        // 6 帧，每帧之间内容上移 6 行；期望画布高 = fh + 5*6
        let (w, fh) = (180usize, 300usize);
        let offsets: Vec<i32> = vec![0, 6, 12, 18, 24, 30];
        let src = tall_image(w, 330);
        let mut dec = make_decoder(offsets.clone(), w, fh, 340);
        dec.info.frames = 6;

        let opts = StitchOptions {
            rect: Rect::new(0, 0, w as i32, fh as i32),
            in_frame: 0,
            out_frame: 5,
            step: 1,
            max_shift: 120,
            conf_thr: 0.35,
            // 这条测的是纯数学（逐行必须与源图一致），关掉自动裁条与条检测
            auto_band: false,
            detect_bands: false,
            ..Default::default()
        };
        let cancel = CancelToken::new();
        let out = stitch(&mut dec, &opts, &cancel, None).expect("stitch");
        assert_eq!(out.canvas.width(), w as u32);
        assert_eq!(
            out.canvas.height(),
            (fh + 30) as u32,
            "高度必须等于 fh + 最后一帧位移；steps={:?}",
            out.steps
        );

        // 画布内容必须逐行等于源图（这是数学正确性的硬证据）
        for y in 0..out.canvas.height() as usize {
            assert_eq!(
                out.canvas.row(y as u32),
                &src[y * w..(y + 1) * w],
                "第 {y} 行与源图不一致"
            );
        }
        assert!(matches!(out.report, QualityReport::Ok), "{:?}", out.report);
    }

    #[test]
    fn reverse_scroll_grows_canvas_upward() {
        // 一开始就向下滚（内容向下走 6 行/步）：画布要**向上**长，
        // 且逐行等于源图对应行。这是 v1.2 的 F-06：旧实现把这段整块丢弃。
        let (w, fh) = (180usize, 300usize);
        let offsets: Vec<i32> = vec![80, 74, 68, 62, 56, 50];
        let src = tall_image(w, 460);
        let mut dec = make_decoder(offsets, w, fh, 470);
        dec.info.frames = 6;

        let opts = StitchOptions {
            rect: Rect::new(0, 0, w as i32, fh as i32),
            in_frame: 0,
            out_frame: 5,
            step: 1,
            max_shift: 120,
            conf_thr: 0.35,
            auto_band: false,
            detect_bands: false,
            ..Default::default()
        };
        let out = stitch(&mut dec, &opts, &CancelToken::new(), None).expect("stitch");
        assert_eq!(out.canvas.height(), (fh + 30) as u32, "steps={:?}", out.steps);
        // 画布第 0 行应是源图第 50 行（最后一帧的顶边）
        for y in 0..out.canvas.height() as usize {
            let sy = 50 + y;
            assert_eq!(
                out.canvas.row(y as u32),
                &src[sy * w..(sy + 1) * w],
                "画布第 {y} 行应等于源图第 {sy} 行"
            );
        }
        assert!(matches!(out.report, QualityReport::Ok), "{:?}", out.report);
        // 反向补行属于「预期处理动作」，报告不再把它算作提示（报告分级：actions / warnings）
        assert!(
            out.actions.iter().any(|a| a.contains("反向运动")),
            "actions={:?}",
            out.actions
        );
    }

    #[test]
    fn direction_reversal_is_skipped_not_duplicated() {
        // 先向上滚 2 步，再回滚 2 步：回滚段是已拍区域，跳过而不是重复写入。
        let (w, fh) = (180usize, 300usize);
        let offsets: Vec<i32> = vec![0, 6, 12, 6, 0];
        let mut dec = make_decoder(offsets, w, fh, 340);
        dec.info.frames = 5;

        let opts = StitchOptions {
            rect: Rect::new(0, 0, w as i32, fh as i32),
            in_frame: 0,
            out_frame: 4,
            step: 1,
            max_shift: 120,
            conf_thr: 0.35,
            auto_band: false,
            detect_bands: false,
            ..Default::default()
        };
        let out = stitch(&mut dec, &opts, &CancelToken::new(), None).expect("stitch");
        assert_eq!(out.canvas.height(), (fh + 12) as u32, "回滚段不该再长画布；steps={:?}", out.steps);
        let skipped = out.steps.iter().filter(|s| !s.accepted).count();
        assert_eq!(skipped, 2, "回滚的两步应被跳过：{:?}", out.steps);
    }

    #[test]
    fn cancellation_stops_promptly() {
        let (w, fh) = (120usize, 200usize);
        let offsets: Vec<i32> = (0..40).map(|i| i * 4).collect();
        let mut dec = make_decoder(offsets, w, fh, 400);
        dec.info.frames = 40;
        let opts = StitchOptions {
            rect: Rect::new(0, 0, w as i32, fh as i32),
            in_frame: 0,
            out_frame: 39,
            step: 1,
            max_shift: 120,
            conf_thr: 0.3,
            ..Default::default()
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = stitch(&mut dec, &opts, &cancel, None).unwrap_err();
        assert!(matches!(err, StitchError::Cancelled));
    }

    #[test]
    fn too_short_is_rejected() {
        let mut dec = make_decoder(vec![0, 3, 6], 100, 150, 200);
        dec.info.frames = 3;
        let opts = StitchOptions {
            rect: Rect::new(0, 0, 100, 150),
            in_frame: 0,
            out_frame: 2,
            ..Default::default()
        };
        let err = stitch(&mut dec, &opts, &CancelToken::new(), None).unwrap_err();
        assert!(matches!(err, StitchError::TooShort { .. }));
    }
}

