//! v2l-core —— 纯算法层：帧/ROI/位移/掩膜/画布/报告。不含 GUI、不含 WinAPI、不含 FFmpeg。
//!
//! 这一层的唯一目标是**能交叉编译到 aarch64-linux-android**，
//! 所以任何平台相关的东西都不许进来。

pub mod analyze;
pub mod blocks;
pub mod cancel;
pub mod canvas;
pub mod decode;
pub mod geom;
pub mod mask;
pub mod profile;
pub mod scene;
pub mod stitch;
pub mod tilt;
pub mod types;

pub use analyze::{analyze, activity_from_std, fixed_bands, sample_indices, RowStats};
pub use cancel::{CancelToken, Cancelled};
pub use canvas::Canvas;
pub use blocks::{block_offset, BlockVote};
pub use decode::{DecodeError, DecodeResult, VideoDecoder};
pub use profile::{estimate_shift, row_activity, row_profile, GrayView, ShiftEstimate};
pub use stitch::{read_oriented, stitch, StepLog, StitchError, StitchOutcome};
pub use types::{
    budget_h, Axis, Frame, PixelFormat, QualityReport, Rational, Rect, Revision, Rotation, RunId,
    SourceId, StitchOptions, VideoInfo, MAX_CANVAS_H, MAX_CANVAS_PX, MAX_SECONDS,
};
pub use mask::{motion_mask, motion_vote, overlay_mask, Mask};
pub use scene::{downscale_mean, prefix_cut};
pub use tilt::tilt_deg;
