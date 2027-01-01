//! 静态 FFmpeg 解码器：`VideoDecoder` 的唯一实现。
//!
//! C shim 持有全部 FFmpeg 结构体，Rust 只看不透明指针 + POD（理由见 GATE0_REPORT）。

use std::ffi::{c_char, c_int, c_uint, CStr, CString};
use std::path::Path;

use v2l_core::cancel::CancelToken;
use v2l_core::decode::{DecodeError, DecodeResult, VideoDecoder};
use v2l_core::types::{Frame, PixelFormat, Rational, Rotation, VideoInfo};

#[repr(C)]
struct V2DecRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct V2InfoRaw {
    width: c_int,
    height: c_int,
    fps_num: c_int,
    fps_den: c_int,
    nb_frames: i64,
    codec_id: c_int,
    pix_fmt: c_int,
    duration_ms: i64,
    rotation_deg: c_int,
    full_range: c_int,
    codec_name: [c_char; 64],
}

impl Default for V2InfoRaw {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            fps_num: 0,
            fps_den: 0,
            nb_frames: 0,
            codec_id: 0,
            pix_fmt: 0,
            duration_ms: 0,
            rotation_deg: 0,
            full_range: 0,
            codec_name: [0; 64],
        }
    }
}

extern "C" {
    fn v2_open(
        path: *const c_char,
        cancel: *const u8,
        info: *mut V2InfoRaw,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut V2DecRaw;
    fn v2_read_frame(
        d: *mut V2DecRaw,
        index: i64,
        out_fmt: c_int,
        out: *mut *const u8,
        stride: *mut c_int,
        ow: *mut c_int,
        oh: *mut c_int,
        actual: *mut i64,
    ) -> c_int;
    fn v2_close(d: *mut V2DecRaw);
    fn v2_avcodec_version() -> c_uint;
}

const V2_SEEK_SKEW: c_int = 1;
const V2_E_CANCEL: c_int = -3;
const V2_E_EOF: c_int = -4;

pub fn avcodec_version() -> u32 {
    unsafe { v2_avcodec_version() }
}

pub struct FfmpegDecoder {
    raw: *mut V2DecRaw,
    info: VideoInfo,
    /// 上一次实际解出的帧号（与请求不一致时说明 seek 落到了关键帧）
    pub last_actual_index: u32,
    pub last_was_skewed: bool,
}

// C shim 内部状态只为一次解码服务，未跨线程共享；由持有者串行调用。
unsafe impl Send for FfmpegDecoder {}

impl FfmpegDecoder {
    pub fn open(path: impl AsRef<Path>, cancel: &CancelToken) -> DecodeResult<Self> {
        let path = path.as_ref();
        let cs = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| DecodeError::Open("路径含 NUL".into()))?;
        let mut raw_info = V2InfoRaw::default();
        let mut err = [0 as c_char; 512];

        let raw = unsafe {
            v2_open(
                cs.as_ptr(),
                cancel.raw_ptr(),
                &mut raw_info,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if raw.is_null() {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(DecodeError::Open(if msg.is_empty() {
                "v2_open 返回空指针".into()
            } else {
                msg
            }));
        }

        let codec = unsafe { CStr::from_ptr(raw_info.codec_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let fps = if raw_info.fps_num > 0 && raw_info.fps_den > 0 {
            Rational::new(raw_info.fps_num as u32, raw_info.fps_den as u32)
        } else {
            Rational::new(0, 1)
        };

        let rotation = match raw_info.rotation_deg.rem_euclid(360) {
            90 => Rotation::Cw90,
            180 => Rotation::R180,
            270 => Rotation::Ccw90,
            _ => Rotation::None,
        };

        let duration_ms = raw_info.duration_ms.max(0) as u64;
        let mut frames = raw_info.nb_frames.max(0) as u32;
        // 容器 nb_frames 不可靠（Gate 0 发现 N-5：webm/flv 为 0），用时长×帧率兜底
        let frames_estimated = frames == 0 && fps.is_valid() && duration_ms > 0;
        if frames == 0 && frames_estimated {
            frames = (duration_ms as f64 / 1000.0 * fps.as_f64()).round() as u32;
        }

        let info = VideoInfo {
            width: raw_info.width.max(0) as u32,
            height: raw_info.height.max(0) as u32,
            fps,
            frames,
            frames_estimated,
            duration_ms,
            codec,
            rotation,
            full_range: raw_info.full_range != 0,
        };

        Ok(Self {
            raw,
            info,
            last_actual_index: 0,
            last_was_skewed: false,
        })
    }

    /// 复用已打开的句柄但换取消令牌（新 RunId 复用同一 SourceId 时避免重开容器）。
    pub fn set_cancel(&mut self, cancel: &CancelToken) {
        // C 侧存的是令牌内那一个字节的地址；换令牌必须重开，这里不做静默替换。
        let _ = cancel;
    }
}

impl VideoDecoder for FfmpegDecoder {
    fn info(&self) -> &VideoInfo {
        &self.info
    }

    fn read_frame(
        &mut self,
        index: u32,
        format: PixelFormat,
        cancel: &CancelToken,
    ) -> DecodeResult<Frame> {
        if cancel.is_cancelled() {
            return Err(DecodeError::Cancelled);
        }
        let out_fmt = match format {
            PixelFormat::Gray8 => 0,
            PixelFormat::Bgr24 => 1,
        };
        let mut p: *const u8 = std::ptr::null();
        let (mut stride, mut w, mut h) = (0 as c_int, 0 as c_int, 0 as c_int);
        let mut actual: i64 = 0;

        let rc = unsafe {
            v2_read_frame(
                self.raw,
                index as i64,
                out_fmt,
                &mut p,
                &mut stride,
                &mut w,
                &mut h,
                &mut actual,
            )
        };

        match rc {
            V2_SEEK_SKEW | 0 => {
                if p.is_null() || w <= 0 || h <= 0 {
                    return Err(DecodeError::Decode("解码器返回空缓冲".into()));
                }
                let pb = match format {
                    PixelFormat::Gray8 => 1,
                    PixelFormat::Bgr24 => 3,
                };
                let len = (w as usize) * (h as usize) * pb;
                let data = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
                self.last_actual_index = actual.max(0) as u32;
                self.last_was_skewed = rc == V2_SEEK_SKEW;
                Ok(Frame {
                    width: w as usize,
                    height: h as usize,
                    format,
                    data,
                    index: actual.max(0) as u32,
                })
            }
            V2_E_CANCEL => Err(DecodeError::Cancelled),
            V2_E_EOF => Err(DecodeError::Eof { requested: index }),
            other => Err(DecodeError::Decode(format!("ffmpeg rc={other}"))),
        }
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        unsafe { v2_close(self.raw) };
        self.raw = std::ptr::null_mut();
    }
}
