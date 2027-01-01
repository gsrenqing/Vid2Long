//! 解码器接口。trait 定义放 core（不依赖 FFmpeg），实现放 media。
//!
//! 错误类型手写 `Display`/`Error` 而不引 `thiserror`：core 保持零依赖，
//! 交叉编译到 aarch64-linux-android 时不必带 proc-macro 链（计划 §4.1）。

use std::fmt;

use crate::cancel::{CancelToken, Cancelled};
use crate::types::{Frame, PixelFormat, VideoInfo};

#[derive(Debug)]
pub enum DecodeError {
    Cancelled,
    Open(String),
    OutOfRange { index: u32, frames: u32 },
    Decode(String),
    Eof { requested: u32 },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Cancelled => f.write_str("已取消"),
            DecodeError::Open(m) => write!(f, "打不开：{m}"),
            DecodeError::OutOfRange { index, frames } => {
                write!(f, "帧 {index} 不存在（共 {frames} 帧）")
            }
            DecodeError::Decode(m) => write!(f, "解码失败：{m}"),
            DecodeError::Eof { requested } => write!(f, "已到文件末尾（请求帧 {requested}）"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<Cancelled> for DecodeError {
    fn from(_: Cancelled) -> Self {
        DecodeError::Cancelled
    }
}

pub type DecodeResult<T> = Result<T, DecodeError>;

/// 按索引取帧。实现必须做到：
/// - 顺序读命中时直接解码，不 seek（跨 GOP 跳读很慢）
/// - 需要定位时 seek 到关键帧后顺序扫描到目标，并用 PTS 校验
/// - 每帧 / 每次阻塞读都查取消令牌
pub trait VideoDecoder {
    fn info(&self) -> &VideoInfo;

    /// 读一帧到 `format` 指定格式，尺寸为**源方向**（未旋转）。
    fn read_frame(
        &mut self,
        index: u32,
        format: PixelFormat,
        cancel: &CancelToken,
    ) -> DecodeResult<Frame>;

    /// 便捷：灰度帧。算法主路径用它（帧缓存只存灰度 ROI，见计划 §4.2）。
    fn read_gray(&mut self, index: u32, cancel: &CancelToken) -> DecodeResult<Frame> {
        self.read_frame(index, PixelFormat::Gray8, cancel)
    }

    /// 便捷：彩色帧，导出与预览用。
    fn read_bgr(&mut self, index: u32, cancel: &CancelToken) -> DecodeResult<Frame> {
        self.read_frame(index, PixelFormat::Bgr24, cancel)
    }
}
