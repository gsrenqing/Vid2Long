//! 真实解码层。`VideoDecoder` 契约在 `v2l-core`，这里只有一个实现：静态 FFmpeg。
//!
//! 之所以把真实解码器放 W1 而不是后来的工作包：YUV420 色度抽样会改变行剖面偏移，
//! limited/full range 会让灰度对比差一截，手机 rotate 元数据与压缩噪声会改变 NCC
//! 置信度分布。只用合成帧验数学会留下系统性偏差（见 RUST_REWRITE_PLAN_v2 §4.3）。

pub mod cache;
pub mod compose;
pub mod export;
pub mod ffmpeg;

pub use cache::{CachedFrame, FrameCache};
pub use compose::{add_side_cols, add_side_strips, compose_bgr};
pub use export::{
    save_jpeg, save_jpeg_meta, save_png, save_png_meta, APP_EN, APP_VER, SOFTWARE_ID,
};
pub use ffmpeg::{avcodec_version, FfmpegDecoder};

use v2l_core::types::Rotation;

/// BGR 交错的图像旋转（成品要转回横版时用）。
pub fn rotate_bgr(src: &[u8], w: u32, h: u32, rot: Rotation) -> (Vec<u8>, u32, u32) {
    let (d, nw, nh) = v2l_core::geom::rotate(src, w as usize, h as usize, 3, rot);
    (d, nw as u32, nh as u32)
}
