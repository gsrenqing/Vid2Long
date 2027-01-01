//! 彩色成品合成。
//!
//! 拼接全程用灰度（比彩色快一倍，NCC 剖面也更稳），所以画布是单通道的。
//! 成品必须是彩色，就靠 `StitchOutcome.plan` 这张「来源账」重放一遍：
//! 每个被接受的步当时写了「第几帧的第几行到画布的哪几行」，这里按帧号升序
//! 依次解码彩色帧（顺序解码最省时间，反向插入的那几步会退回去 seek 一次），
//! 裁区、转成拼接方向，再把对应行拷进彩色缓冲。
//!
//! 为什么不在拼接时直接存彩色：16 万行的彩色缓冲是灰度画布的三倍
//! （1080 宽要 500 MB 以上），拼接阶段没必要付这个代价。
//!
//! v2.1 的两处大改（实测反馈 ②）：
//! 1. **掩膜不再"同列邻位回填"**：压在画面上的悬浮元素，它遮掉的那部分内容
//!    在别的帧里是露着的（内容在滚、它不动），所以按来源账找到「同一内容行
//!    出现在没被遮住的位置」的那一帧，直接把真像素搬过来。回填只在真像素
//!    找不到时才用（整行都被盖住这种）。
//! 2. 关掉「自动去除边缘固定元素」时，边缘条整块贴回长图两端（见 `KeepBands`）。

use std::collections::BTreeMap;

use v2l_core::cancel::CancelToken;
use v2l_core::canvas::fill_holes_strided;
use v2l_core::decode::VideoDecoder;
use v2l_core::mask::Mask;
use v2l_core::stitch::{read_oriented, KeepBands, Seg, StitchError};
use v2l_core::types::Rect as CoreRect;

/// v2.6.4 的「1 行亮度条带抑制」总开关。
///
/// **已关**（2026-12-31 用户实测判定：修反了）。原因记在这里，防止以后再走一遍：
/// 它的判据是「按 10 段各自比上下行、段内 ≥75% 列同号才抹」。问题在于——
/// 低码率 H.264 的行内列差噪声达 σ≈14 级，而条带本身只有 2~6 级；逐列比符号
/// 时噪声完全盖住信号，符号是随机的，判据必然测不准（实测 22-38 成图 124 处
/// 孤立行里，「整行 85% 同号」只有 1 处，就是这么来的）。按这个错误判据去抹，
/// 抹掉的是**真实内容段**，反而在彩色图标内部造出新的断层 —— 用户看到
/// 「v2.6.3 只是浅淡无色杂纹，v2.6.4 重新出现带色彩的干扰」正是这个。
///
/// 正确的度量是**行均值**（列噪声在平均里被摊掉）：成品上「行均值偏离邻域中值
/// >2 级」的横向带有 1110 段、中位幅度 3.1 级、1~6 行高 —— 用户说的「贯穿全宽」
/// 成立。要在这一层做文章，不能用逐列符号。
const ROW_BAND_ON: bool = false;
use v2l_core::types::{Frame, PixelFormat, Rect, Rotation};

/// v2.6.2：接缝羽化开关（见 `compose_bgr` 里的说明）。留常量便于回滚。
/// 诊断：V2L_NO_SOFT=1 可临时关闭做 A/B 对照。
const SEAM_SOFT_ON: bool = true;

/// 按来源账合成彩色图（BGR 交错），**仍在拼接坐标系里**（横版素材出来是竖的，
/// 调用方要自己再逆旋转一次，与内核收尾同序）。
///
/// `rect` 是拼接用的裁区，`base` 是未裁条的选区（关掉自动去条时贴回条要用），
/// `h` 是**成品总行数**（= 内容行 + 贴回的条行数）。
#[allow(clippy::too_many_arguments)]
pub fn compose_bgr(
    dec: &mut dyn VideoDecoder,
    plan: &[Seg],
    rect: Rect,
    base: Rect,
    keep: Option<&KeepBands>,
    rot: Rotation,
    cw: u32,
    h: u32,
    mask: Option<&Mask>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f32),
) -> Result<Vec<u8>, StitchError> {
    let w = cw as usize;
    let h = h as usize;
    // 彩色缓冲是灰度的三倍。160000×1080 这种极端档要 500 MB 以上，
    // 与其赌分配成功（OOM 会直接 abort，用户只看到闪退），不如按预算提前拒绝。
    const MAX_COLOR_BYTES: usize = 768 * 1024 * 1024;
    let need = w.saturating_mul(h).saturating_mul(3);
    if need > MAX_COLOR_BYTES {
        // 复用超预算错误：调用方本来就要为「太大」给出提示
        return Err(StitchError::OverBudget {
            need_h: (MAX_COLOR_BYTES / (w.max(1) * 3)) as u32,
            limit_h: h as u32,
        });
    }
    let mut out = vec![0u8; need];
    // 每行来源的源帧行号：判「这一行的这几个像素有没有被悬浮元素盖住」用
    let mut src_rows: Vec<u16> = vec![u16::MAX; h];
    // 每行来自哪一帧（仅取证用，按需分配）
    let mut src_frames: Vec<u16> = if std::env::var("V2L_DUMP_SRCROWS").is_ok() {
        vec![u16::MAX; h]
    } else {
        Vec::new()
    };

    // 贴回的边缘条**先画**（v2.2 实测反馈 ④）：它们等回填跑完再画的话，缓冲里
    // 那一段还是全 0，回填会把它当「可靠来源」把 0 抄进洞里 —— 实测就是这么
    // 补出一块纯黑（长图015）。先画上去，回填即便误用也只会搬来条本身的像素。
    if let Some(kb) = keep {
        if kb.top > 0 {
            if let Some((rows, rw, rh)) = band_pixels(dec, kb.top_frame, base, rot, true, kb.top, cancel)? {
                let n = kb.top.min(rh) as usize;
                for r in 0..n {
                    let d = r * w * 3;
                    let s = r * rw as usize * 3;
                    let m = w.min(rw as usize) * 3;
                    out[d..d + m].copy_from_slice(&rows[s..s + m]);
                }
            }
        }
        if kb.bottom > 0 {
            if let Some((rows, rw, rh)) = band_pixels(dec, kb.bot_frame, base, rot, false, kb.bottom, cancel)? {
                let n = kb.bottom.min(rh) as usize;
                for r in 0..n {
                    let dy = h - n + r;
                    let d = dy * w * 3;
                    let s = r * rw as usize * 3;
                    let m = w.min(rw as usize) * 3;
                    out[d..d + m].copy_from_slice(&rows[s..s + m]);
                }
            }
        }
    }

    // 掩膜行的 x 区间（每行可能多段）。掩膜的判「被盖住」是按像素的，
    // 但悬浮按钮这类东西一行里的覆盖通常是一段连续区间，区间化之后
    // 「这一行还能不能从别的帧取到干净像素」就变成区间求交，便宜得多。
    let mask_spans: Vec<Vec<(u32, u32)>> = match mask {
        Some(m) => (0..m.h).map(|y| row_spans(m, y)).collect(),
        None => Vec::new(),
    };
    // 洞行 → 可用的替代来源（同一内容行在别的帧里的位置）。
    // 先把「每行来自源图哪一行」从来源账里铺一遍 —— 判洞和找替代都要用。
    for sg in plan {
        if sg.rows == 0 {
            continue;
        }
        let rows = sg.rows.min(h as u32 - sg.dst_row.min(h as u32));
        for r in 0..rows {
            let dy = sg.dst_row as usize + r as usize;
            if dy < h {
                src_rows[dy] = (sg.src_row0 + r).min(u16::MAX as u32) as u16;
            }
        }
    }
    let mut fixes: Vec<Fix> = Vec::new();
    if let Some(m) = mask {
        collect_fixes(plan, &src_rows, m, &mask_spans, &mut fixes);
    }
    let mut by_frame: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, f) in fixes.iter().enumerate() {
        by_frame.entry(f.frame).or_default().push(i);
    }
    // 抢到的真像素先存着，等兜底回填跑完再贴上去（否则会被回填覆盖）
    let mut pending: Vec<(u32, u32, Vec<u8>)> = Vec::new(); // (dst, x0, 像素)

    // 按帧号升序处理：解码器顺序前进最快；反向插入的那几步只会造成少量回退 seek
    let mut order: Vec<usize> = (0..plan.len()).collect();
    order.sort_by_key(|&i| plan[i].frame);

    let total = order.len().max(1);
    for (k, &pi) in order.iter().enumerate() {
        cancel.check().map_err(|_| StitchError::Cancelled)?;
        progress(100.0 * k as f32 / total as f32);

        let sg = &plan[pi];
        let has_fix = by_frame.contains_key(&sg.frame);
        if (sg.rows == 0 || sg.dst_row >= h as u32) && !has_fix {
            continue;
        }
        let f = read_oriented(dec, sg.frame, PixelFormat::Bgr24, cancel)?;
        let mut c = f.crop(rect);
        if ROW_BAND_ON {
            let (bw, bh) = (c.width as usize, c.height as usize);
            if bw > 0 && bh >= 4 && c.data.len() >= bw * bh * 3 {
                v2l_core::stitch::suppress_row_bands(&mut c.data, bw, bh, 3);
            }
        }
        let (data, fw, fh) = orient_bgr(c, rot);

        let rows = if sg.rows == 0 {
            0
        } else {
            sg.rows
                .min(h as u32 - sg.dst_row)
                .min((fh as u32).saturating_sub(sg.src_row0))
        };
        for r in 0..rows as usize {
            let sy = sg.src_row0 as usize + r;
            let dy = sg.dst_row as usize + r;
            let s = sy * fw as usize * 3;
            let d = dy * w * 3;
            let n = w.min(fw as usize) * 3;
            out[d..d + n].copy_from_slice(&data[s..s + n]);
            src_rows[dy] = sy.min(u16::MAX as usize) as u16;
            if !src_frames.is_empty() {
                src_frames[dy] = sg.frame.min(u16::MAX as u32) as u16;
            }
        }
        // 这一帧顺带把「抢来的干净像素」存下来（不多解一次码）
        if let Some(list) = by_frame.get(&sg.frame) {
            for &fi in list {
                let fx = &fixes[fi];
                let sy = fx.sy as usize;
                if sy >= fh as usize || fx.dst as usize >= h {
                    continue;
                }
                let s = sy * fw as usize * 3;
                for &(x0, x1) in &fx.spans {
                    let a = (x0 as usize).min(w);
                    let b = (x1 as usize).min(w);
                    if b <= a {
                        continue;
                    }
                    let n = (b - a) * 3;
                    pending.push((fx.dst, x0, data[s + a * 3..s + a * 3 + n].to_vec()));
                }
            }
        }
    }

    // ---- v2.6.2：接缝羽化 ----
    // 实测（12-30 素材，逐行对位）：每个段接缝那一行与上下邻居有 2~5 级亮度差、
    // 约 3 级偏色（B 比 G 高 3 级 → 偏蓝紫）。在白卡片上只是一条淡灰横纹，压在
    // 彩色图标上就成了一条"绿/洋红"横带，且与「自动去除」开关完全无关 —— 它发生
    // 在段规划/合成，不经过掩膜。这里把这一行的台阶摊到上下各一行（峰值剩 1/4），
    // 幅度超过 8 级就认为是真的内容跳变，一律不动，避免糊掉真实边界。
    let seam_soft = SEAM_SOFT_ON && std::env::var("V2L_NO_SOFT").is_err();
    if seam_soft {
        let mut marks: Vec<usize> = plan
            .iter()
            .filter(|s| s.rows > 0)
            .map(|s| s.dst_row as usize)
            .filter(|&y| y > 0 && y + 1 < h)
            .collect();
        marks.sort_unstable();
        marks.dedup();
        if std::env::var("V2L_DEBUG_SEAM").is_ok() {
            eprintln!("[seam] 接缝行数={} 前 40 个={:?}", marks.len(), &marks[..marks.len().min(40)]);
        }
        for y0 in marks {
            let (a, b) = (y0 - 1, y0 + 1);
            let mut m = [[0f32; 3]; 3];
            for (i, &y) in [a, y0, b].iter().enumerate() {
                for c in 0..3 {
                    let mut s: u64 = 0;
                    for x in 0..w {
                        s += out[(y * w + x) * 3 + c] as u64;
                    }
                    m[i][c] = s as f32 / w.max(1) as f32;
                }
            }
            let mut d = [0f32; 3];
            let mut ok = true;
            for c in 0..3 {
                d[c] = m[1][c] - (m[0][c] + m[2][c]) * 0.5;
                if d[c].abs() > 12.0 {
                    ok = false;
                }
            }
            if !ok {
                continue;
            }
            // 五权分配，权重和为 0：把台阶摊到上下各两行，峰值从 d 降到 0.2d
            let ws: [(usize, f32); 5] = [
                (y0.saturating_sub(2), 0.15),
                (a, 0.25),
                (y0, -0.8),
                (b, 0.25),
                ((y0 + 2).min(h - 1), 0.15),
            ];
            for (y, k) in ws {
                for c in 0..3 {
                    let off = d[c] * k;
                    if off.abs() < 0.05 {
                        continue;
                    }
                    for x in 0..w {
                        let idx = (y * w + x) * 3 + c;
                        let v = out[idx] as f32 + off;
                        out[idx] = v.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }

    // 掩膜兜底回填（彩色）：只有「整行都被盖住、任何一帧都没有干净像素」时才会用到
    if let Ok(path) = std::env::var("V2L_DUMP_SRCROWS") {
        let mut raw = Vec::with_capacity(h * 2);
        for y in 0..h {
            raw.extend_from_slice(&src_rows[y].to_le_bytes());
        }
        let _ = std::fs::write(path.clone(), &raw);
        // v2.6.2：顺带把「每行来自哪一帧」也存下来，接缝取证要 (帧, 源行) 两样
        let mut fr = Vec::with_capacity(h * 2);
        for y in 0..h {
            fr.extend_from_slice(&src_frames.get(y).copied().unwrap_or(u16::MAX).to_le_bytes());
        }
        let _ = std::fs::write(format!("{path}.frm"), &fr);
    }
    if let Some(m) = mask {
        fill_holes_strided(&mut out, w, h, 3, &src_rows, m);
        if std::env::var("V2L_DEBUG_OVERLAY").is_ok() {
            eprintln!(
                "[compose] mask={}x{} 抢到干净像素的行={} 片段={} 残洞像素={}",
                m.w,
                m.h,
                fixes.len(),
                pending.len(),
                count_holes(&src_rows, m)
            );
        }
    }
    // 真像素最后贴：这是"用同一内容行在别的帧里露出来的样子"补的，不是糊的
    for (dst, x0, px) in &pending {
        let d = *dst as usize * w * 3 + *x0 as usize * 3;
        if d + px.len() <= out.len() {
            out[d..d + px.len()].copy_from_slice(px);
        }
    }

    // v2.6.4 成图收尾抑制：已停用（见 ROW_BAND_ON 的注释），保留入口便于回滚。
    if ROW_BAND_ON {
        let (bw, bh) = (w, h);
        if bw > 0 && bh >= 4 && out.len() >= bw * bh * 3 {
            v2l_core::stitch::suppress_row_bands(&mut out, bw, bh, 3);
        }
    }

    progress(100.0);
    Ok(out)
}

/// 横版专用（v2.3）：把「源图 y 方向的整条固定元素」在成品上/下端各保留一次。
///
/// 用户口径（v2.3 规则变更）：边缘固定元素不再有「自动去除」开关，用户手动框选
/// 负责把它排除；只要它还在选框里，就说明是有效信息的一部分 —— 于是
/// **不参与拼接，但在成品原位保留一次**：上端取第一帧、下端取最后一帧。
///
/// v2.4 修正两处（实测反馈 ①）：
/// 1. 条的贴回起点必须是 **x=0**。成品是「逆旋转后的源图坐标系」，输出 x ≡ 源 x；
///    以前用 `x_start`（= 旋转后 prepend 的行数，本例 45）当起点，等于把源 x=0 的
///    像素挪到 x=45 —— 条整体右移 45 列，左侧留 45 列空洞（纯黑），条里的字头
///    与原字错开，看起来就是「字沿被吃掉 + 空白处几颗蓝点」。
/// 2. 一帧宽之后的延展**取该行的背景色**（条宽内的通道中位数），不再取「最后一列」：
///    末列常常正好压在字/描边/阴影上，拉长就是一条彩色横线拉满全图（实测蓝/灰
///    条纹一直到 x=8431）。用户口径本来就是「把空白像素拉长」。
pub fn add_side_strips(
    bgr: Vec<u8>,
    w: usize,
    h: usize,
    dec: &mut dyn VideoDecoder,
    base: CoreRect,
    kb: &KeepBands,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, usize, usize), StitchError> {
    let (top, bot) = (kb.side_top as usize, kb.side_bot as usize);
    if std::env::var("V2L_DEBUG_STRIP").is_ok() {
        eprintln!(
            "[strip] w={w} h={h} top={top} bot={bot} top_f={} bot_f={} (paste x=0)",
            kb.side_top_frame, kb.side_bot_frame
        );
    }
    if top == 0 && bot == 0 {
        return Ok((bgr, w, h));
    }
    let nh = h + top + bot;
    let mut out = vec![0u8; w * nh * 3];
    // 内容先搬到 [top, top+h)
    for r in 0..h {
        let d = (top + r) * w * 3;
        let src = r * w * 3;
        out[d..d + w * 3].copy_from_slice(&bgr[src..src + w * 3]);
    }
    for (is_top, rows, frame) in [
        (true, top, kb.side_top_frame),
        (false, bot, kb.side_bot_frame),
    ] {
        if rows == 0 {
            continue;
        }
        // 条的源行区间：就在（裁过条的）base 的上下外侧
        let rect = if is_top {
            CoreRect::new(base.x0, base.y0 - rows as i32, base.x1, base.y0)
        } else {
            CoreRect::new(base.x0, base.y1, base.x1, base.y1 + rows as i32)
        };
        if rect.height() <= 0 || rect.width() <= 0 {
            continue;
        }
        let f = read_oriented(dec, frame, PixelFormat::Bgr24, cancel)?;
        let c = f.crop(rect);
        let bw = (rect.width() as usize).min(w);
        let av = rows.min(rect.height() as usize);
        let dy0 = if is_top { 0 } else { top + h };
        for r in 0..av {
            let s = r * bw * 3;
            let dy = dy0 + r;
            let d = dy * w * 3;
            let n = bw * 3;
            out[d..d + n].copy_from_slice(&c.data[s..s + n]);
            // 一帧宽之后：铺该行的背景色（不是"末列"）
            if bw < w {
                let bg = row_bg(&c.data[s..s + n]);
                let mut x = d + n;
                let end = (dy + 1) * w * 3;
                while x + 3 <= end {
                    out[x..x + 3].copy_from_slice(&bg);
                    x += 3;
                }
            }
        }
    }
    Ok((out, w, nh))
}

/// 竖版左右两侧被切掉的固定列：在成品左/右端各**保留一次**（v2.6）。
///
/// 口径（用户）：压着长边的固定元素不参与拼接，只在它原本所在的边缘保留一次；
/// 其长边占位全程由「头/尾像素拉伸适配」。这里的条是整列，一次 = 一屏高，
/// 超出一屏的行一律用它自己最下面一行的像素延展（尾部拉伸），不会凭空造颜色。
pub fn add_side_cols(
    bgr: Vec<u8>,
    w: usize,
    h: usize,
    dec: &mut dyn VideoDecoder,
    base: CoreRect,
    kb: &KeepBands,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, usize, usize), StitchError> {
    let (l, r) = (kb.side_l as usize, kb.side_r as usize);
    if std::env::var("V2L_DEBUG_STRIP").is_ok() {
        eprintln!(
            "[cols] w={w} h={h} l={l} r={r} lf={} rf={}",
            kb.side_l_frame, kb.side_r_frame
        );
    }
    if (l == 0 && r == 0) || w == 0 || h == 0 {
        return Ok((bgr, w, h));
    }
    let ch = base.height().max(1) as usize;
    let mut out = vec![0u8; (w + l + r) * h * 3];
    // 内容整体右移 l 列
    for y in 0..h {
        let d = (y * (w + l + r) + l) * 3;
        let s = y * w * 3;
        out[d..d + w * 3].copy_from_slice(&bgr[s..s + w * 3]);
    }
    for (is_left, n, frame) in [(true, l, kb.side_l_frame), (false, r, kb.side_r_frame)] {
        if n == 0 {
            continue;
        }
        let rect = if is_left {
            CoreRect::new(base.x0 - n as i32, base.y0, base.x0, base.y1)
        } else {
            CoreRect::new(base.x1, base.y0, base.x1 + n as i32, base.y1)
        };
        if rect.width() <= 0 || rect.height() <= 0 {
            continue;
        }
        let f = read_oriented(dec, frame, PixelFormat::Bgr24, cancel)?;
        let c = f.crop(rect);
        let bw = (rect.width() as usize).min(n);
        let bh = (rect.height() as usize).min(ch);
        let x_off = if is_left { 0 } else { l + w };
        // 一屏之内用真实像素；超出一屏的用该条最下面一行的像素延展（尾部拉伸）
        for y in 0..h {
            let sy = y.min(bh.saturating_sub(1));
            let s = (sy * bw) * 3;
            let d = (y * (w + l + r) + x_off) * 3;
            let nb = bw * 3;
            if s + nb <= c.data.len() && d + nb <= out.len() {
                out[d..d + nb].copy_from_slice(&c.data[s..s + nb]);
            }
        }
    }
    Ok((out, w + l + r, h))
}

/// 一行的背景色：三个通道各取中位数（BGR 顺序）。///
/// 文字/图标在整行里总是少数，中位数自然落在底色上；对半透明条也能拿到它自己的混色。
fn row_bg(px: &[u8]) -> [u8; 3] {
    let n = px.len() / 3;
    if n == 0 {
        return [255, 255, 255];
    }
    let mut ch = [0u8; 3];
    let mut buf: Vec<u8> = Vec::with_capacity(n);
    for k in 0..3 {
        buf.clear();
        buf.extend(px.iter().skip(k).step_by(3).take(n).copied());
        let mid = n / 2;
        let (_, &mut v, _) = buf.select_nth_unstable(mid);
        ch[k] = v;
    }
    ch
}


/// 一处「从别的帧抢干净像素」的活。
struct Fix {
    dst: u32,
    frame: u32,
    sy: u32,
    /// 需要替换的 x 区间（就是这一行里被悬浮元素盖住的那几段）
    spans: Vec<(u32, u32)>,
}

fn count_holes(src_rows: &[u16], m: &Mask) -> usize {
    let mut n = 0usize;
    for (y, &fr) in src_rows.iter().enumerate() {
        if fr == u16::MAX {
            continue;
        }
        let fr = fr as usize;
        if fr >= m.h {
            continue;
        }
        for x in 0..m.w {
            if m.get(x, fr) {
                n += 1;
            }
        }
        let _ = y;
    }
    n
}

/// 一行掩膜里被覆盖的 x 区间（[x0, x1) 形式，已合并相邻段）。
fn row_spans(m: &Mask, y: usize) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut x = 0usize;
    while x < m.w {
        if !m.get(x, y) {
            x += 1;
            continue;
        }
        let start = x;
        while x < m.w && m.get(x, y) {
            x += 1;
        }
        out.push((start as u32, x as u32));
    }
    out
}

/// 逐行决定「这一行的这几个像素去哪个帧、哪一行取」。
///
/// 照用户口径（v2.1 ②）：悬浮元素压在屏幕上不动，内容在它底下滚 ——
/// 同一内容行总有机会出现在它的上/下方，那一帧里这几个像素是干净的。
///
/// 关键是把「同一内容行在不同帧里的位置」算出来：每一段 `Seg` 都隐含一个
/// **全局内容偏移** `o = dst_row - src_row0`，于是内容第 d 行在第 f 帧里
/// 就落在 `d - o_f` 行。想让 `d` 避开掩膜那几行（`[m0, m1]`），只要挑一个
/// 偏移量让 `d - o` 落在 `m0` 上方或 `m1` 下方即可，偏移量直接二分查。
fn collect_fixes(
    plan: &[Seg],
    src_rows: &[u16],
    m: &Mask,
    spans: &[Vec<(u32, u32)>],
    out: &mut Vec<Fix>,
) {
    // 掩膜占据的行范围（上界下界各放宽 2 行，防止抗锯齿边漏出来）
    let (mut m0, mut m1) = (usize::MAX, 0usize);
    for (y, sp) in spans.iter().enumerate() {
        if !sp.is_empty() {
            m0 = m0.min(y);
            m1 = m1.max(y);
        }
    }
    if m0 == usize::MAX {
        return;
    }
    m0 = m0.saturating_sub(2);
    m1 = (m1 + 2).min(m.h.saturating_sub(1));

    // 全局内容偏移表（按偏移升序），一个偏移对应一帧
    let mut offs: Vec<(i64, u32)> = plan
        .iter()
        .filter(|s| s.rows > 0)
        .map(|s| (s.dst_row as i64 - s.src_row0 as i64, s.frame))
        .collect();
    offs.sort_by_key(|&(o, _)| o);
    offs.dedup_by_key(|&mut (o, _)| o);
    if offs.is_empty() {
        return;
    }

    for d in 0..src_rows.len() {
        let fr = src_rows[d];
        if fr == u16::MAX || (fr as usize) >= m.h {
            continue;
        }
        let holes = &spans[fr as usize];
        if holes.is_empty() {
            continue;
        }
        // 目标行：掩膜上方最近的一行 / 下方最近的一行（都要求自己不被掩膜盖住）
        let mut cand: Vec<usize> = Vec::new();
        for k in 0..6usize {
            if m0 > k {
                cand.push(m0 - 1 - k);
            }
            if m1 + 1 + k < m.h {
                cand.push(m1 + 1 + k);
            }
        }
        let mut best: Option<(i64, u32, u32)> = None; // (帧差, frame, sy)
        let o_own = d as i64 - fr as i64;
        for sy in cand {
            if !spans[sy].is_empty() {
                continue;
            }
            let want = d as i64 - sy as i64;
            // 二分找最接近 want 的偏移
            let pos = offs.partition_point(|&(o, _)| o < want);
            for idx in [pos.saturating_sub(1), pos.min(offs.len() - 1)] {
                let (o, f) = offs[idx];
                let got = d as i64 - o;
                if got < 0 || got as usize >= m.h {
                    continue;
                }
                if !spans[got as usize].is_empty() {
                    continue;
                }
                let dd = (o - o_own).abs();
                if best.map_or(true, |b| dd < b.0) {
                    best = Some((dd, f, got as u32));
                }
            }
        }
        if let Some((_, f, sy)) = best {
            out.push(Fix {
                dst: d as u32,
                frame: f,
                sy,
                spans: holes.clone(),
            });
        }
    }
}

fn orient_bgr(c: Frame, rot: Rotation) -> (Vec<u8>, u32, u32) {
    if rot == Rotation::None {
        (c.data, c.width as u32, c.height as u32)
    } else {
        crate::rotate_bgr(&c.data, c.width as u32, c.height as u32, rot)
    }
}

/// 取某帧「边缘固定条」的彩色像素（按 `base` 选区取，所以能取回被裁掉的那几行）。
fn band_pixels(
    dec: &mut dyn VideoDecoder,
    index: u32,
    base: Rect,
    rot: Rotation,
    from_head: bool,
    n: u32,
    cancel: &CancelToken,
) -> Result<Option<(Vec<u8>, u32, u32)>, StitchError> {
    if n == 0 {
        return Ok(None);
    }
    let f = read_oriented(dec, index, PixelFormat::Bgr24, cancel)?;
    let c = f.crop(base);
    let (data, rw, rh) = orient_bgr(c, rot);
    let rw = rw as usize;
    let rh = rh as usize;
    if rw == 0 || rh == 0 {
        return Ok(None);
    }
    let n = (n as usize).min(rh);
    let start = if from_head { 0 } else { rh - n };
    Ok(Some((
        data[start * rw * 3..(start + n) * rw * 3].to_vec(),
        rw as u32,
        n as u32,
    )))
}

