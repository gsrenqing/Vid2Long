//! 固定元素掩膜（W2）：压在滚动内容上、钉在屏幕里的 UI 元素。
//!
//! 两条独立判据（v1.2 `core.py` 同名函数，两者代码注释原话「两者独立」）：
//! - `overlay_mask`：**时间方差**。整段几乎没变过（std<1.6）但内部有纹理、
//!   尺寸像「控件」的连通块 → 悬浮按钮、Banner、水印。兜住动得很慢的小控件。
//! - `motion_mask`：**运动一致性**。已知全局位移 s 时，`d0=|a-b|` 小（屏幕位置
//!   没变）而 `ds=|a 平移 s - b|` 大（不跟着内容走）的像素投票过半 → 菜单栏、
//!   购物车图标、加减号。形态任意，只认运动。
//!
//! 两者都要求「有纹理」：纯色底（黑边、白留白、分隔栏）在时间维同样不变，
//! 只看「不变」会把它整片当成悬浮元素；那些像素一旦永不写入，长图回填只能
//! 上下拉伸，就会出现「视频里没有的竖条杂色」。

use std::collections::VecDeque;

/// 0/1 掩膜（1 = 该像素是固定元素，不写入）。
#[derive(Clone)]
pub struct Mask {
    pub w: usize,
    pub h: usize,
    bits: Vec<u8>,
}

impl std::fmt::Debug for Mask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mask({}x{}, {:.1}%)", self.w, self.h, 100.0 * self.mean())
    }
}

impl Mask {
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            bits: vec![0; w * h],
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.bits[y * self.w + x] != 0
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: bool) {
        self.bits[y * self.w + x] = v as u8;
    }

    pub fn raw(&self) -> &[u8] {
        &self.bits
    }

    pub fn any(&self) -> bool {
        self.bits.iter().any(|&b| b != 0)
    }

    /// 掩膜占比（v1.2 用它判「判得太多，说明这段根本没在滚」）。
    pub fn mean(&self) -> f32 {
        if self.bits.is_empty() {
            return 0.0;
        }
        self.bits.iter().filter(|&&b| b != 0).count() as f32 / self.bits.len() as f32
    }

    /// 每列被掩的像素占比。
    pub fn col_ratio(&self) -> Vec<f32> {
        let mut out = vec![0f32; self.w];
        if self.h == 0 {
            return out;
        }
        for y in 0..self.h {
            let row = &self.bits[y * self.w..(y + 1) * self.w];
            for (x, &v) in row.iter().enumerate() {
                if v != 0 {
                    out[x] += 1.0;
                }
            }
        }
        for v in out.iter_mut() {
            *v /= self.h as f32;
        }
        out
    }

    /// 按列清零（v1.2 的「列保护」：整列大半是固定元素时，抹掉等于抹掉整列内容）。
    pub fn clear_cols(&mut self, bad: &[bool]) {
        for y in 0..self.h {
            for x in 0..self.w {
                if bad[x] {
                    self.bits[y * self.w + x] = 0;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- 形态学
// 矩形核（v1.2 用的是 `np.ones((k,k))`，即矩形不是圆盘）。可分离：
// 先横后纵，每一步都是 1D 滑窗 max/min，用单调队列做到 O(1) 摊销。

// 单调队列滑窗极值：`n` 个采样点，`stride` 步长，`offset` 起始下标。
// 窗口 `[i-r, i+r]`，r = k/2（与 numpy 的 odd-kernel 对齐方式一致）。
fn ext_1d(src: &[u8], dst: &mut [u8], n: usize, stride: usize, offset: usize, k: usize, want_max: bool) {
    if k <= 1 || n == 0 {
        for i in 0..n {
            dst[offset + i * stride] = src[offset + i * stride];
        }
        return;
    }
    let r = k / 2;
    let mut dq: VecDeque<usize> = VecDeque::with_capacity(k + 2);
    for i in 0..n {
        let hi = (i + r).min(n - 1);
        let start = if i == 0 { 0 } else { hi };
        if i == 0 {
            for j in 0..=hi {
                let v = src[offset + j * stride];
                while let Some(&b) = dq.back() {
                    let bv = src[offset + b * stride];
                    if (want_max && bv <= v) || (!want_max && bv >= v) {
                        dq.pop_back();
                    } else {
                        break;
                    }
                }
                dq.push_back(j);
            }
        } else {
            // 只补右端新进窗口的那个点
            let j = start;
            if j == hi && (dq.back().map(|&b| b < j).unwrap_or(true)) {
                let v = src[offset + j * stride];
                while let Some(&b) = dq.back() {
                    let bv = src[offset + b * stride];
                    if (want_max && bv <= v) || (!want_max && bv >= v) {
                        dq.pop_back();
                    } else {
                        break;
                    }
                }
                dq.push_back(j);
            }
        }
        while let Some(&f) = dq.front() {
            if f + r < i {
                dq.pop_front();
            } else {
                break;
            }
        }
        let pick = dq.front().copied().unwrap_or(i);
        dst[offset + i * stride] = src[offset + pick * stride];
    }
}

fn max_1d(src: &[u8], dst: &mut [u8], n: usize, stride: usize, offset: usize, k: usize) {
    ext_1d(src, dst, n, stride, offset, k, true);
}

fn min_1d(src: &[u8], dst: &mut [u8], n: usize, stride: usize, offset: usize, k: usize) {
    ext_1d(src, dst, n, stride, offset, k, false);
}
/// 矩形核形态学：`dilate=true` 取窗口 max，否则取 min。`kw`×`kh`，中心对齐。
pub fn morph(m: &Mask, kw: usize, kh: usize, dilate: bool) -> Mask {
    let (w, h) = (m.w, m.h);
    let mut out = vec![0u8; w * h];
    // 横向
    let mut tmp = vec![0u8; w * h];
    for y in 0..h {
        let off = y * w;
        if dilate {
            max_1d(&m.bits, &mut tmp, w, 1, off, kw);
        } else {
            min_1d(&m.bits, &mut tmp, w, 1, off, kw);
        }
    }
    // 纵向
    for x in 0..w {
        if dilate {
            max_1d(&tmp, &mut out, h, w, x, kh);
        } else {
            min_1d(&tmp, &mut out, h, w, x, kh);
        }
    }
    Mask { w, h, bits: out }
}

/// 开运算：先腐蚀后膨胀（去掉孤立噪点）。
pub fn open(m: &Mask, k: usize) -> Mask {
    morph(&morph(m, k, k, false), k, k, true)
}

/// 闭运算：先膨胀后腐蚀（补洞，比如开关图标中间的白色符号）。
pub fn close(m: &Mask, kw: usize, kh: usize) -> Mask {
    morph(&morph(m, kw, kh, true), kw, kh, false)
}

/// 8 连通块。
pub struct Comp {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub area: usize,
}

/// 8 连通的连通块统计（按第一次出现的顺序返回）。内含 `label` 图，
/// 供 `overlay_mask` 取「块内 mean 的标准差」。
pub fn components(m: &Mask) -> (Vec<i32>, Vec<Comp>) {
    let (w, h) = (m.w, m.h);
    let mut lab = vec![-1i32; w * h];
    let mut comps: Vec<Comp> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if m.bits[i] == 0 || lab[i] >= 0 {
                continue;
            }
            let id = comps.len() as i32;
            let mut c = Comp {
                x,
                y,
                w: 0,
                h: 0,
                area: 0,
            };
            let (mut x0, mut x1, mut y0, mut y1) = (x, x, y, y);
            stack.clear();
            stack.push(i);
            lab[i] = id;
            while let Some(p) = stack.pop() {
                let py = p / w;
                let px = p % w;
                c.area += 1;
                x0 = x0.min(px);
                x1 = x1.max(px);
                y0 = y0.min(py);
                y1 = y1.max(py);
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = px as i32 + dx;
                        let ny = py as i32 + dy;
                        if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                            continue;
                        }
                        let j = ny as usize * w + nx as usize;
                        if m.bits[j] != 0 && lab[j] < 0 {
                            lab[j] = id;
                            stack.push(j);
                        }
                    }
                }
            }
            c.x = x0;
            c.y = y0;
            c.w = x1 - x0 + 1;
            c.h = y1 - y0 + 1;
            comps.push(c);
        }
    }
    (lab, comps)
}

fn std_of(vals: &[f32]) -> f32 {
    if vals.len() < 2 {
        return 0.0;
    }
    let n = vals.len() as f64;
    let s: f64 = vals.iter().map(|&v| v as f64).sum();
    let s2: f64 = vals.iter().map(|&v| v as f64 * v as f64).sum();
    let var = s2 / n - (s / n) * (s / n);
    var.max(0.0).sqrt() as f32
}

/// 时间方差掩膜（v1.2 `_overlay_mask`）。
///
/// `std` / `mean` 是整幅（未裁固定条）的逐像素时间标准差与均值，`top`/`bottom`
/// 是已判掉的整宽固定条行数。返回**整幅坐标**的掩膜（调用方自己裁到内容区）。
pub fn overlay_mask(
    std: &[f32],
    mean: &[f32],
    w: usize,
    h: usize,
    top: usize,
    bottom: usize,
) -> Option<Mask> {
    if w == 0 || h == 0 || std.len() < w * h || mean.len() < w * h {
        return None;
    }
    let mut m = Mask::new(w, h);
    let mut n_on = 0usize;
    for y in 0..h {
        let in_band = y < top || y + bottom >= h;
        for x in 0..w {
            let i = y * w + x;
            if !in_band {
                // 静态即候选。v2.6 起不再要求「暗」（原来加了 `mean<235`），
                // 那条门是为了排除纯白背景，但它同时把**浅色但有图案**的悬浮件
                // （白胶囊按钮压在浅底地图上）整片漏掉。按用户口径，排除纯色
                // 该由下面的「块内均值标准差」来做，而不是看亮度。
                if std[i] < 1.6 {
                    m.bits[i] = 1;
                    n_on += 1;
                }
            }
        }
    }
    if n_on == 0 {
        return None;
    }
    let m = close(&open(&m, 5), 9, 9);
    let (lab, comps) = components(&m);
    let mut keep = Mask::new(w, h);
    let area_min = (60).max((h * w / 20000) as usize);
    // v2.2 实测反馈 ③：结构闸 —— 只认「控件级」的小块。压在内容上的悬浮按钮、
    // 浮动球、小角标都在这个量级；整幅宽的横带（数据表行、标题栏）是内容或
    // 「边缘固定条」该管的事，交给掩膜去抹只会抹掉一整条内容。
    let area_max = (h * w) / 10;
    let mut any = false;
    // v2.6.1（用户实测反馈「仍存在细条干扰，掩膜还是要改」）：
    // 原来这里有两道闸，把「横贯整幅的极窄横条」挡在门外：
    //   `c.w > 0.8w` → 整幅宽的横带一律不认；
    //   `c.w > 0.9w && c.h < 2%h` → 细横线（分隔线）不认；
    //   `块内 mean 标准差 < 6` → 纯色块不认。
    // 半透明横条（1~4 行高、横贯幅宽、填充透出滚动内容）正好三个条件全中，永远进不了掩膜。
    // 但「内容里的分隔线」会随内容滚走，在源坐标里时间 std 是高的，本来就进不了候选集；
    // 这里的宽/细闸对「时间上不动」的条只有副作用。于是给极窄横贯条开一条专用通路：
    // 仍要求面积够、且与上下相邻行有≥12 级的亮度差（用户口径的硬前置：与周边活动像素明显差异）。
    let thin_max = (6).max((h as f32 * 0.02) as usize);
    for (id, c) in comps.iter().enumerate() {
        let thin_full = c.h <= thin_max && (c.w as f32) >= w as f32 * 0.8;
        if !thin_full {
            if c.area < area_min || c.area > area_max {
                continue;
            }
            if c.w as f32 > w as f32 * 0.95 && c.h as f32 > h as f32 * 0.9 {
                continue; // 整屏不动，多半是纯色底
            }
            if c.h as f32 > h as f32 * 0.55 {
                continue; // 高过半屏：是没滚动的内容，不是控件
            }
            if c.w as f32 > w as f32 * 0.8 {
                continue; // 整幅宽的横带：条带/表行，不是控件
            }
            if c.h as f32 > h as f32 * 0.35 {
                continue; // 高过三分之一屏：成块的卡片/段落，不按控件抹
            }
            if c.w < (8).max((w as f32 * 0.015) as usize) && c.h as f32 > h as f32 * 0.15 {
                continue; // 细长竖条（边缘 / 滚动条）
            }
            if c.w as f32 > w as f32 * 0.9 && c.h < (6).max((h as f32 * 0.02) as usize) {
                continue; // 细横线（分隔线）
            }
            // 块内 mean 的标准差：纯色块不是按钮 / Banner
            let mut vals: Vec<f32> = Vec::with_capacity(c.area);
            for y in c.y..c.y + c.h {
                for x in c.x..c.x + c.w {
                    if lab[y * w + x] == id as i32 {
                        vals.push(mean[y * w + x]);
                    }
                }
            }
            if !vals.is_empty() && std_of(&vals) < 6.0 {
                continue;
            }
        } else {
            if c.area < area_min || c.area > area_max {
                continue;
            }
            // 条自身平均亮度 vs 紧邻上下两行（不在条内的像素）
            let mut sum = 0f32;
            let mut n = 0usize;
            for y in c.y..c.y + c.h {
                for x in c.x..c.x + c.w {
                    if lab[y * w + x] == id as i32 {
                        sum += mean[y * w + x];
                        n += 1;
                    }
                }
            }
            if n == 0 {
                continue;
            }
            let band_mean = sum / n as f32;
            let mut out = 0f32;
            let mut no = 0usize;
            for yy in [c.y.saturating_sub(2), (c.y + c.h + 1).min(h - 1)] {
                for x in c.x..c.x + c.w {
                    if lab[yy * w + x] != id as i32 {
                        out += mean[yy * w + x];
                        no += 1;
                    }
                }
            }
            if no == 0 {
                continue;
            }
            let out_mean = out / no as f32;
            // 硬前置：跟周边活动像素必须有明显亮度差，否则就是内容的一部分
            if (band_mean - out_mean).abs() < 12.0 {
                continue;
            }
            if std::env::var("V2L_DEBUG_OVERLAY").is_ok() {
                eprintln!(
                    "[mask] thin_full y={} h={} w={} band={band_mean:.1} out={out_mean:.1}",
                    c.y, c.h, c.w
                );
            }
        }
        for y in c.y..c.y + c.h {
            for x in c.x..c.x + c.w {
                if lab[y * w + x] == id as i32 {
                    keep.bits[y * w + x] = 1;
                    any = true;
                }
            }
        }
    }
    if !any || keep.mean() > 0.45 {
        return None;
    }
    let keep = morph(&keep, 7, 7, true);
    // 列保护：某一列大半高度都被判成固定元素，等于把整列内容抹掉
    let col = keep.col_ratio();
    let bad: Vec<bool> = col.iter().map(|&r| r > 0.35).collect();
    if bad.iter().any(|&b| b) {
        let mut keep = keep;
        keep.clear_cols(&bad);
        return if keep.any() { Some(keep) } else { None };
    }
    Some(keep)
}

/// 一对帧的运动一致性累积（`fh`×`w` 的内容区，已裁固定条）。
///
/// 判据：`d0 = |a-b|` 小（屏幕位置没变）且 `ds = |a 平移 s - b|` 大（没跟着内容走）。
/// 平坦区 `d0` 也小，但 `ds` 同样小（看不出动没动），所以不计票。
pub fn motion_vote(
    votes: &mut [u16],
    total: &mut [u16],
    a: &[u8],
    b: &[u8],
    w: usize,
    fh: usize,
    s: i32,
) {
    if w == 0 || fh < 40 || a.len() < w * fh || b.len() < w * fh {
        return;
    }
    let s = s as i64;
    if s.unsigned_abs() < 6 || s.unsigned_abs() >= fh as u64 - 8 {
        return;
    }
    let span = fh - s.unsigned_abs() as usize;
    if span < 8 {
        return;
    }
    // s>0：cur[y] ≈ prev[y+s]，b 的第 r 行对应 a 的第 r+s 行
    // s<0：b 的第 r 行对应 a 的第 r-k 行（k=-s），票记在 r ∈ [k, fh)
    let r0 = if s > 0 { 0usize } else { (-s) as usize };
    let r1 = if s > 0 { span } else { fh };
    // 平移对齐在接缝处会引入虚假差异，两端各让两行
    for r in (r0 + 2)..(r1.saturating_sub(2)) {
        let sa = if s > 0 { r + s as usize } else { r - (-s) as usize };
        let ra = r * w;
        let rd0 = r * w;
        let rs = sa * w;
        for x in 0..w {
            let d0 = (a[rd0 + x] as i32 - b[ra + x] as i32).abs();
            let ds = (a[rs + x] as i32 - b[ra + x] as i32).abs();
            if d0 <= 7 && ds >= 22 {
                let i = r * w + x;
                votes[i] = votes[i].saturating_add(1);
            }
            let i = r * w + x;
            total[i] = total[i].saturating_add(1);
        }
    }
}

/// 运动一致性掩膜（v1.2 `_motion_static_mask`）：投票过半的像素连成块。
pub fn motion_mask(votes: &[u16], total: &[u16], w: usize, fh: usize) -> Option<Mask> {
    if w == 0 || fh == 0 || votes.len() < w * fh || total.len() < w * fh {
        return None;
    }
    let mut m = Mask::new(w, fh);
    let mut any = false;
    for i in 0..w * fh {
        let t = total[i];
        if t >= 3 && (votes[i] as f32) / (t as f32) >= 0.5 {
            m.bits[i] = 1;
            any = true;
        }
    }
    if !any {
        return None;
    }
    // 只做闭运算补洞（开关图标中间的白色符号会把连通块劈成两半），不做开运算：
    // 右下角那种两三像素宽的短杠，一开就没了。
    let m = close(&m, 7, 7);
    // 等间距的小符号（虚线框、标尺刻度、进度虚线）单看每一条都不到面积门限，
    // 先用横、竖两个方向的长核各自闭一次，把「一排虚线」连成「一条带」，再按尺寸过滤。
    let mh = close(&m, 31, 1);
    let mv = close(&m, 1, 31);
    let mut merged = Mask::new(w, fh);
    for i in 0..w * fh {
        merged.bits[i] = mh.bits[i].max(mv.bits[i]);
    }
    let (lab, comps) = components(&merged);
    let mut keep = Mask::new(w, fh);
    let area_min = 40usize;
    let area_max = (fh * w * 30) / 100;
    let mut any = false;
    for (id, c) in comps.iter().enumerate() {
        if c.area < area_min || c.area > area_max {
            continue;
        }
        if c.w as f32 > w as f32 * 0.92 {
            continue; // 整幅宽的横条属于「固定栏」，交给 auto_band 整条裁
        }
        if c.h as f32 > fh as f32 * 0.60 && c.w > (10).max((w as f32 * 0.05) as usize) {
            // 又高又宽：是没滚动的内容，不是控件。高而窄（<5% 宽）的整条竖带要放行。
            continue;
        }
        if c.h < 4 && c.w as f32 > w as f32 * 0.5 {
            continue; // 细长横线（分隔线 / 进度条底），抹了会缺一条内容
        }
        for y in c.y..c.y + c.h {
            for x in c.x..c.x + c.w {
                if lab[y * w + x] == id as i32 {
                    keep.bits[y * w + x] = 1;
                    any = true;
                }
            }
        }
    }
    if !any || keep.mean() > 0.40 {
        return None; // 判得太多说明这一段根本没在滚，宁可不抹
    }
    let mut keep = morph(&keep, 5, 5, true);
    // 整列几乎全被判固定（>0.85）：横贯全宽的固定带，它遮住的内容会随滚动在别处
    // 露出来，可以正常剔除；半固定（0.35~0.85）多半是内容被误判，按列放弃。
    let col = keep.col_ratio();
    let bad: Vec<bool> = col.iter().map(|&r| r > 0.35 && r <= 0.85).collect();
    if bad.iter().any(|&b| b) {
        keep.clear_cols(&bad);
    }
    if keep.any() {
        Some(keep)
    } else {
        None
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dilate_grows_by_kernel_radius() {
        let mut m = Mask::new(21, 21);
        m.set(10, 10, true);
        let d = morph(&m, 3, 3, true);
        for y in 9..=11 {
            for x in 9..=11 {
                assert!(d.get(x, y), "3x3 膨胀应覆盖 {x},{y}");
            }
        }
        assert!(!d.get(8, 10));
        // 腐蚀回原位
        let e = morph(&d, 3, 3, false);
        assert!(e.get(10, 10));
        assert!(!e.get(9, 9));
    }

    #[test]
    fn close_fills_single_gap() {
        let mut m = Mask::new(21, 21);
        for y in 8..=12 {
            for x in 8..=12 {
                if x != 10 {
                    m.set(x, y, true);
                }
            }
        }
        // 开运算会把这根空心方块拆散，闭运算能把中间 1px 竖缝补上
        let c = close(&m, 3, 3);
        assert!(c.get(10, 10), "闭运算应补上 1px 缝");
    }

    #[test]
    fn motion_vote_flags_pinned_block() {
        let (w, fh, s) = (160usize, 240usize, 40i32);
        let tall_h = fh + s as usize;
        let mut tall = vec![0u8; w * tall_h];
        for y in 0..tall_h {
            for x in 0..w {
                // 有纹理、每行都不同的确定性图案（跟着内容滚走的那种）
                tall[y * w + x] = ((y * 37 + x * 11) % 180) as u8;
            }
        }
        // 一帧对：a 是画面上半段，b 是 content 上移 s 后的同一窗口
        let mut a = tall[..w * fh].to_vec();
        let mut b = tall[s as usize * w..(s as usize + fh) * w].to_vec();
        // 钉在屏幕上的固定块：a、b 同位置同内容（d0≈0），而 a 平移 s 后
        // （块外那一行内容）与 b 差得很远（ds 大）
        for y in 50..90 {
            for x in 40..80 {
                let v = if (x + y) % 2 == 0 { 250u8 } else { 250u8 };
                a[y * w + x] = v;
                b[y * w + x] = v;
            }
        }
        let mut votes = vec![0u16; w * fh];
        let mut total = vec![0u16; w * fh];
        for _ in 0..4 {
            motion_vote(&mut votes, &mut total, &a, &b, w, fh, s);
        }
        let m = motion_mask(&votes, &total, w, fh).expect("应识别出被钉住的块");
        assert!(m.get(60, 70), "固定块中心应被掩");
        assert!(!m.get(10, 10), "跟着滚走的区域不该被掩：{m:?}");
    }

    #[test]
    fn overlay_mask_keeps_textured_static_patch() {
        let (w, h) = (200usize, 300usize);
        let mut std = vec![8.0f32; w * h];
        let mut mean = vec![128.0f32; w * h];
        for y in 80..120 {
            for x in 60..100 {
                let i = y * w + x;
                std[i] = 0.0;
                mean[i] = if (x + y) % 2 == 0 { 90.0 } else { 180.0 };
            }
        }
        let m = overlay_mask(&std, &mean, w, h, 0, 0).expect("应识别出静态纹理块");
        assert!(m.get(80, 100), "块中心应被掩");
        assert!(!m.get(20, 20), "动的区域不该被掩");
        assert!(m.mean() < 0.2, "占比应很小：{}", m.mean());
    }

    #[test]
    fn overlay_mask_rejects_flat_patch() {
        let (w, h) = (200usize, 300usize);
        let mut std = vec![8.0f32; w * h];
        let mut mean = vec![128.0f32; w * h];
        for y in 80..120 {
            for x in 60..100 {
                let i = y * w + x;
                std[i] = 0.0;
                mean[i] = 12.0; // 纯黑底：不变但没纹理
            }
        }
        assert!(overlay_mask(&std, &mean, w, h, 0, 0).is_none());
    }
}