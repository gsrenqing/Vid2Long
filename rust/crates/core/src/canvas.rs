//! 画布：向下追加为主，支持向上追加（反向运动 / W2）。
//!
//! 预算语义与 v1.2 一致：`budget_h(width) = min(160000, 160000000/width)`，
//! 超预算必须**提前拒绝**而不是跑到一半 OOM（计划 §5.2）。
//!
//! 为什么向上追加不是「整体 memmove」：反向段落可能连续几十步，每步都搬整块
//! 数据就是 O(n²)。这里在缓冲区前面预留空洞，向上追加只是把 `start` 往前挪
//! （摊销 O(1)），前端空洞不够时才重分配一次。

use crate::mask::Mask;
use crate::types::budget_h;

#[derive(Clone)]
pub struct Canvas {
    width: u32,
    height: u32,
    /// 行数据是 `buf[start..]`，长度恒为 `height * width`
    buf: Vec<u8>,
    start: usize,
    /// 每行来自源帧的哪一行（掩膜回填用）。`u16::MAX` = 该行无掩膜来源。
    src_rows: Vec<u16>,
}

impl std::fmt::Debug for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Canvas({}x{}, {:.1} MB)",
            self.width,
            self.height,
            self.data().len() as f64 / 1048576.0
        )
    }
}

impl Canvas {
    pub fn new(width: u32) -> Self {
        Self {
            width,
            height: 0,
            buf: Vec::new(),
            start: 0,
            src_rows: Vec::new(),
        }
    }

    fn w(&self) -> usize {
        self.width.max(1) as usize
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// 交出底层缓冲（导出用），不含前端空洞。
    pub fn into_data(self) -> Vec<u8> {
        let mut buf = self.buf;
        buf.drain(..self.start);
        buf
    }

    pub fn limit_h(&self) -> u32 {
        budget_h(self.width)
    }

    pub fn remaining_h(&self) -> u32 {
        self.limit_h().saturating_sub(self.height)
    }

    /// 追加若干整行到**底部**。`rows.len()` 必须是 `width × n`。
    pub fn push_rows(&mut self, rows: &[u8]) {
        let w = self.w();
        debug_assert_eq!(rows.len() % w, 0);
        let n = rows.len() / w;
        self.buf.extend_from_slice(rows);
        self.src_rows
            .extend(std::iter::repeat(u16::MAX).take(n));
        self.height += n as u32;
    }

    /// 从 `src` 取最后 `n` 行追加到底部，并记下每行来自源帧的哪一行。
    pub fn push_tail(&mut self, src: &[u8], n: u32) {
        let w = self.w();
        let total_rows = src.len() / w;
        let n = (n as usize).min(total_rows);
        if n == 0 {
            return;
        }
        let from = (total_rows - n) * w;
        self.buf.extend_from_slice(&src[from..]);
        self.src_rows
            .extend((total_rows - n..total_rows).map(|r| r.min(u16::MAX as usize) as u16));
        self.height += n as u32;
    }

    /// 从 `src` 取最前 `n` 行插到**顶部**（反向运动用）。
    pub fn push_head(&mut self, src: &[u8], n: u32) {
        let w = self.w();
        let total_rows = src.len() / w;
        let n = (n as usize).min(total_rows);
        if n == 0 {
            return;
        }
        let need = n * w;
        if self.start < need {
            // 前端空洞不够：重分配，并按「已用长度的 1/2」预留下次的空间
            let grow = (self.height as usize * w / 2).max(64 * 1024).max(need);
            let mut buf: Vec<u8> = Vec::with_capacity(grow + self.height as usize * w + need);
            buf.resize(grow, 0);
            buf.extend_from_slice(&self.buf[self.start..]);
            self.buf = buf;
            self.start = grow;
        }
        self.start -= need;
        self.buf[self.start..self.start + need].copy_from_slice(&src[..need]);
        let mut head: Vec<u16> = (0..n).map(|r| r.min(u16::MAX as usize) as u16).collect();
        head.append(&mut self.src_rows);
        self.src_rows = head;
        self.height += n as u32;
    }

    /// 给已写入的若干行补记「来自源帧的哪一行」。首帧走 `push_rows` 直写时用它
    /// 补账，否则首帧那几行的掩膜不生效（实测 test_overlay 的悬浮按钮只漏在首帧）。
    pub fn assign_src_rows(&mut self, first_row: u32, count: u32) {
        let from = first_row as usize;
        for i in 0..count as usize {
            if from + i < self.src_rows.len() {
                self.src_rows[from + i] = i.min(u16::MAX as usize) as u16;
            }
        }
    }

    /// 掩膜回填：把「因为被判成固定元素而没写进去」的像素，按**同列最近的有效
    /// 像素**补上（v1.2 的做法）。
    ///
    /// 为什么不能一律拿上一行或白色顶上：第一行就无效时留白，会在长图上留下
    /// 一根根白竖条 —— 用户看到的「视频里没有的列间杂色」就是这么来的。
    /// 整列都没有有效像素（极端情况）才填 255。
    pub fn fill_holes(&mut self, mask: &Mask) {
        let w = self.w();
        let n = self.height as usize;
        if n == 0 || w == 0 {
            return;
        }
        fill_holes_strided(
            &mut self.buf[self.start..],
            w,
            n,
            1,
            &self.src_rows,
            mask,
        );
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.w();
        let s = self.start + y as usize * w;
        &self.buf[s..s + w]
    }
}

/// 掩膜回填的通用实现（灰度/彩色共用）。
///
/// `w` 是**像素**宽度，`channels` 是每像素字节数（灰度 1、BGR 3），
/// `src_rows` 是每行来源的源帧行号（`u16::MAX` = 该行没有来源、不判为洞）。
pub fn fill_holes_strided(
    buf: &mut [u8],
    w: usize,
    h: usize,
    channels: usize,
    src_rows: &[u16],
    mask: &Mask,
) {
    let stride = w * channels;
    if w == 0 || h == 0 || mask.w == 0 || mask.h == 0 {
        return;
    }
    if buf.len() < stride * h || src_rows.len() < h {
        return;
    }
    let is_hole = |y: usize, x: usize| -> bool {
        let fr = src_rows[y];
        if fr == u16::MAX {
            return false;
        }
        let fr = fr as usize;
        fr < mask.h && mask.get(x.min(mask.w - 1), fr)
    };
    // 「这一行可以当来源」：既不是洞，也不是「没有来源」的行。
    //
    // v2.2 实测反馈 ④：没有来源的行（贴回的边缘条、尚未绘制的位置）在缓冲里可能
    // 还是初始的 0，拿它当来源就会把一整块洞涂成纯黑（长图015 的黑块就是这么来的）。
    let usable = |y: usize, x: usize| -> bool { src_rows[y] != u16::MAX && !is_hole(y, x) };
    // 整幅统一一个「向上偏多少行」的位移 S，再按列平移填充。
    //
    // 为什么不是「每行抄上一行」：那样一段几十行的洞会被同一行像素铺满，
    // 而洞的正上方常常正好是悬浮按钮自己的上沿（发蓝），于是整段洞被涂成
    // 一块蓝色色块 —— 看着完全没去掉（W7 实测反馈 ④/⑥ 的成因之一）。
    // 为什么不是「每列各算自己的位移」：各列洞长不同，填出来是一根根竖条纹。
    // 取全局 S（最长的洞段 + 1）：整块洞等于把上方 l 行的内容平移到洞上，
    // 横向结构不断，看着像「按那儿的内容顺手补了一下」。
    let mut longest = 0usize;
    for x in 0..w {
        let mut y = 0usize;
        while y < h {
            if !is_hole(y, x) {
                y += 1;
                continue;
            }
            let mut b = y;
            while b + 1 < h && is_hole(b + 1, x) {
                b += 1;
            }
            longest = longest.max(b - y + 1);
            y = b + 1;
        }
    }
    if longest == 0 {
        return;
    }
    let shift = (longest + 1).min(h / 2).max(1);
    let mut scratch = vec![0u8; channels];
    for y in 0..h {
        let base = y * stride;
        for x in 0..w {
            if !is_hole(y, x) {
                continue;
            }
            let mut src: Option<usize> = None;
            // 优先：向上平移 S 行（取到洞段之外的内容）
            let mut yy = y as isize - shift as isize;
            while yy >= 0 {
                if usable(yy as usize, x) {
                    src = Some(yy as usize);
                    break;
                }
                yy -= 1;
            }
            // 其次：向上紧邻
            if src.is_none() {
                let mut yy = y as isize - 1;
                while yy >= 0 {
                    if usable(yy as usize, x) {
                        src = Some(yy as usize);
                        break;
                    }
                    yy -= 1;
                }
            }
            // 再其次：向下紧邻
            if src.is_none() {
                let mut yy = y + 1;
                while yy < h {
                    if usable(yy, x) {
                        src = Some(yy);
                        break;
                    }
                    yy += 1;
                }
            }
            let px = base + x * channels;
            match src {
                Some(s) => {
                    let f = s * stride + x * channels;
                    scratch.copy_from_slice(&buf[f..f + channels]);
                    buf[px..px + channels].copy_from_slice(&scratch);
                }
                None => {
                    // 找不到替身：**原样保留**这一格，绝不写 0 / 255。
                    // 这一行本身有来源（src_rows != MAX），缓冲里存的就是被盖住
                    // 那个像素，留着比糊一块纯色近实情（v2.2 实测反馈④/015 黑块）。
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_tail() {
        let mut c = Canvas::new(4);
        c.push_rows(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(c.height(), 2);
        assert_eq!(c.row(1), &[5, 6, 7, 8]);
        c.push_tail(&[9, 9, 9, 9, 1, 1, 1, 1, 2, 2, 2, 2], 2);
        assert_eq!(c.height(), 4);
        assert_eq!(c.row(3), &[2, 2, 2, 2]);
        assert_eq!(c.limit_h(), 160_000);
    }

    #[test]
    fn push_head_goes_above_and_survives_regrow() {
        let mut c = Canvas::new(3);
        c.push_rows(&[10, 11, 12]);
        c.push_head(&[20, 21, 22, 30, 31, 32], 2);
        assert_eq!(c.height(), 3);
        assert_eq!(c.row(0), &[20, 21, 22]);
        assert_eq!(c.row(1), &[30, 31, 32]);
        assert_eq!(c.row(2), &[10, 11, 12]);

        // 反复向上追加，跨过多次重分配后仍然连续正确
        for k in 0..200u8 {
            let row = [k, k, k];
            c.push_head(&row, 1);
        }
        assert_eq!(c.height(), 203);
        assert_eq!(c.row(0), &[199, 199, 199]);
        assert_eq!(c.row(199), &[0, 0, 0]);
        assert_eq!(c.row(202), &[10, 11, 12]);
        assert_eq!(c.data().len(), 203 * 3);
        // 向下追加与向上追加混用后依然连续
        c.push_rows(&[7, 7, 7]);
        assert_eq!(c.row(203), &[7, 7, 7]);
    }

    #[test]
    fn into_data_drops_front_gap() {
        let mut c = Canvas::new(2);
        c.push_rows(&[1, 2]);
        c.push_head(&[3, 4], 1);
        assert_eq!(c.into_data(), vec![3, 4, 1, 2]);
    }
}
