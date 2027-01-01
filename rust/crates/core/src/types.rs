//! 全模块共用的基础类型。口径写死在这里，别处不许各自发明。
//!
//! 坐标与符号约定（计划 §4.3）：
//! ```text
//! s > 0  =>  cur[y] ≈ prev[y + s]   画面内容沿屏幕向上走（竖版向下滚动）
//! s < 0  =>  cur[y] ≈ prev[y + s]   s 为负，内容向下走（反向/回摇）
//! 横版旋转 90° 后沿用同一约定
//! ```

use std::fmt;

// ─────────────────────────────────────────────────────────── 作业身份

/// 一次「载入视频 + 冻结分析参数」的稳定身份。换视频或重新开始新任务即变更。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(pub u64);

impl fmt::Debug for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SourceId({})", self.0)
    }
}

/// 每次后台执行的唯一递增编号。Start 与 Restitch 都是新 RunId。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId(pub u64);

impl fmt::Debug for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RunId({})", self.0)
    }
}

/// 手工偏移表的版本号。应用 / 归零 / 清除各递增一次。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u32);

impl fmt::Debug for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Revision({})", self.0)
    }
}

// ─────────────────────────────────────────────────────────── 几何

/// 图像矩形，半开区间 `[x0, x1) × [y0, y1)`，单位是源像素。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub const fn full(w: i32, h: i32) -> Self {
        Self::new(0, 0, w, h)
    }

    pub fn width(&self) -> i32 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> i32 {
        self.y1 - self.y0
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// 夹到 `[0,w)×[0,h)` 内。
    pub fn clamp_to(&self, w: i32, h: i32) -> Self {
        Self {
            x0: self.x0.clamp(0, w),
            y0: self.y0.clamp(0, h),
            x1: self.x1.clamp(0, w),
            y1: self.y1.clamp(0, h),
        }
    }

    pub fn is_full_of(&self, w: i32, h: i32) -> bool {
        self.x0 <= 1 && self.y0 <= 1 && self.x1 >= w - 1 && self.y1 >= h - 1
    }
}

/// 拼接方向。`Auto` 是启动默认值（v1.2 的 BUG ②：预钉死纵向会把横版素材判错一整轮）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Axis {
    #[default]
    Auto,
    Vertical,
    Horizontal,
}

impl Axis {
    pub fn label(self) -> &'static str {
        match self {
            Axis::Auto => "自动判断",
            Axis::Vertical => "垂直滚动",
            Axis::Horizontal => "水平滚动",
        }
    }
}

/// 旋转。只在 `decode → oriented ROI` 边界应用一次（计划 §4.6）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Rotation {
    #[default]
    None,
    Cw90,
    Ccw90,
    R180,
}

impl Rotation {
    pub fn oriented_size(self, w: usize, h: usize) -> (usize, usize) {
        match self {
            Rotation::Cw90 | Rotation::Ccw90 => (h, w),
            _ => (w, h),
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Rotation::Cw90 | Rotation::Ccw90)
    }
}

// ─────────────────────────────────────────────────────────── 视频信息

/// 帧率用有理数存（计划 §4.6：不要先 round 成两位小数再拿它算 in/out 帧号）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rational {
    pub num: u32,
    pub den: u32,
}

impl Rational {
    pub const fn new(num: u32, den: u32) -> Self {
        Self { num, den }
    }

    pub fn as_f64(self) -> f64 {
        if self.den == 0 {
            0.0
        } else {
            self.num as f64 / self.den as f64
        }
    }

    pub fn is_valid(self) -> bool {
        self.num > 0 && self.den > 0
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{} ({:.3})", self.num, self.den, self.as_f64())
        }
    }
}

/// 容器/编码器的元数据，不是"内核参数"。
#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    /// 实际解出帧数；容器 `nb_frames` 不可靠时为 0 并置 `frames_estimated`
    pub frames: u32,
    pub frames_estimated: bool,
    pub duration_ms: u64,
    pub codec: String,
    /// 手机竖拍常见的 rotate 元数据
    pub rotation: Rotation,
    /// YUV 全范围还是有限范围（MJPEG 常见全范围，见 Gate 0 发现 N-6）
    pub full_range: bool,
}

impl VideoInfo {
    pub fn oriented_size(&self) -> (u32, u32) {
        let (w, h) = self.rotation.oriented_size(self.width as usize, self.height as usize);
        (w as u32, h as u32)
    }
}

// ─────────────────────────────────────────────────────────── 帧

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelFormat {
    Gray8,
    Bgr24,
}

/// 一帧解码结果，尺寸为**源方向**（未旋转）。
#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
    /// 该帧对应的显示序号；seek 后可能与请求值不同（记录用）
    pub index: u32,
}

impl Frame {
    pub fn stride(&self) -> usize {
        match self.format {
            PixelFormat::Gray8 => self.width,
            PixelFormat::Bgr24 => self.width * 3,
        }
    }

    pub fn pixel_bytes(&self) -> usize {
        match self.format {
            PixelFormat::Gray8 => 1,
            PixelFormat::Bgr24 => 3,
        }
    }

    /// 裁出 ROI（左上角对齐），返回同格式的新帧。
    pub fn crop(&self, r: Rect) -> Frame {
        let r = r.clamp_to(self.width as i32, self.height as i32);
        let w = r.width().max(0) as usize;
        let h = r.height().max(0) as usize;
        let pb = self.pixel_bytes();
        let mut data = Vec::with_capacity(w * h * pb);
        for y in 0..h {
            let sy = r.y0 as usize + y;
            let start = sy * self.stride() + r.x0 as usize * pb;
            data.extend_from_slice(&self.data[start..start + w * pb]);
        }
        Frame {
            width: w,
            height: h,
            format: self.format,
            data,
            index: self.index,
        }
    }
}

// ─────────────────────────────────────────────────────────── 内核参数

/// 冻结的分析参数 + 时间窗。提交后不可变（`RunSpec` 的一部分）。
#[derive(Clone, Debug)]
pub struct StitchOptions {
    pub rect: Rect,
    pub in_frame: u32,
    pub out_frame: u32,
    pub axis: Axis,
    pub step: u32,
    pub max_shift: i32,
    pub conf_thr: f32,
    /// 边缘固定元素：整条裁掉，画布变矮
    pub auto_band: bool,
    /// 做条检测本身（数学一致性测试会关掉；产品里恒为 true）。
    /// 关掉时 `rect` 保持原样，也不产生 keep-bands。
    pub detect_bands: bool,
    /// 画面内悬浮元素：不写入并回填，画布高度不变
    pub auto_overlay: bool,
    /// 人工指定某一帧的位移（结果窗「偏移微调 → 应用并重拼」用）。
    /// 只在这一帧上生效，重拼时按用户给的值走，避免 v1.2 那个「手工偏移跨任务污染」(F-03)。
    pub force: Option<(u32, i32)>,
}

impl Default for StitchOptions {
    fn default() -> Self {
        Self {
            rect: Rect::new(0, 0, 0, 0),
            in_frame: 0,
            out_frame: 0,
            axis: Axis::Auto,
            // 取帧跨度的初值。实测（真值已知的「静止 8 帧 + 2 帧跳 300px」合成素材）：
        // 跨度 1/2/3 都能精确还原 4600 行，跨度 6 只拼出 3700 行（少 20%）。
        // 真实手机录屏同样随密度上升（15749 @3 / 15082 @6 / 11586 @12）。
        step: 3,
            max_shift: 400,
            conf_thr: 0.55,
            auto_band: true,
            detect_bands: true,
            auto_overlay: true,
            force: None,
        }
    }
}

// ─────────────────────────────────────────────────────────── 质量报告

/// 报告是枚举而不是字符串拼接（计划 §4.3）。
/// **有 drop、断链、有效帧过少时不得输出 `Ok`。**
#[derive(Clone, Debug, PartialEq)]
pub enum QualityReport {
    Ok,
    Warn(Vec<String>),
    Incomplete(Vec<String>),
    Failed(String),
}

impl QualityReport {
    pub fn level(&self) -> &'static str {
        match self {
            QualityReport::Ok => "ok",
            QualityReport::Warn(_) => "warn",
            QualityReport::Incomplete(_) => "incomplete",
            QualityReport::Failed(_) => "failed",
        }
    }

    pub fn reasons(&self) -> &[String] {
        match self {
            QualityReport::Warn(v) | QualityReport::Incomplete(v) => v,
            _ => &[],
        }
    }
}

// ─────────────────────────────────────────────────────────── 预算常量

/// 单次处理的最大时长（秒）。真正的闸门是下面的像素预算。
pub const MAX_SECONDS: f64 = 300.0;
/// 画布最大高度（行）
pub const MAX_CANVAS_H: u32 = 160_000;
/// 画布最大像素总数
pub const MAX_CANVAS_PX: u64 = 160_000_000;

/// 给定宽度下允许的最大画布高度。
pub fn budget_h(width: u32) -> u32 {
    if width == 0 {
        return 0;
    }
    let by_px = (MAX_CANVAS_PX / width as u64).min(u32::MAX as u64) as u32;
    by_px.min(MAX_CANVAS_H)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_matches_v1_rule() {
        // v1.0: _budget_h(w) = min(160000, 160000000/w)
        assert_eq!(budget_h(1000), 160_000);
        assert_eq!(budget_h(1080), 148_148);
        assert_eq!(budget_h(1936), 82_644);
        assert_eq!(budget_h(0), 0);
    }

    #[test]
    fn rect_clamp_and_full() {
        let r = Rect::new(-5, -5, 50, 200).clamp_to(40, 100);
        assert_eq!(r, Rect::new(0, 0, 40, 100));
        assert!(r.is_full_of(40, 100));
    }

    #[test]
    fn rotation_swaps() {
        assert_eq!(Rotation::Cw90.oriented_size(1936, 776), (776, 1936));
        assert_eq!(Rotation::None.oriented_size(1936, 776), (1936, 776));
        assert!(Rotation::Ccw90.swaps_axes());
        assert!(!Rotation::R180.swaps_axes());
    }

    #[test]
    fn rational_display() {
        assert_eq!(Rational::new(30, 1).to_string(), "30");
        assert!((Rational::new(30000, 1001).as_f64() - 29.970).abs() < 0.001);
        assert!(!Rational::new(0, 1).is_valid());
        assert!(Rational::new(30, 1).is_valid());
    }
}
