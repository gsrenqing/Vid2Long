//! 预览用的帧缓存。
//!
//! 拖动时间轴、按 ←/→ 逐帧步进时，同一帧会被反复请求（松手前每帧都要重画）。
//! FFmpeg 一次 seek+解码在 1080p 上是 15~40 ms，够用但拖起来会顿；
//! 这里把最近看过的彩色帧留在内存里，预算按字节算，超了就丢最久没用的。

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::types::VideoInfo;
use v2l_core::stitch::{read_oriented, StitchError};
use v2l_core::types::PixelFormat;

/// 一帧彩色图（已旋转到正向观看方向），BGR 交错。
pub struct CachedFrame {
    pub w: u32,
    pub h: u32,
    pub bgr: Vec<u8>,
}

impl CachedFrame {
    /// 转成 RGB（界面纹理要 RGB 顺序）。
    pub fn bgr_rgb(&self) -> Vec<u8> {
        let mut v = self.bgr.clone();
        for c in v.chunks_exact_mut(3) {
            c.swap(0, 2);
        }
        v
    }
}

pub struct FrameCache {
    dec: Box<dyn VideoDecoder>,
    budget: usize,
    used: usize,
    /// 最近使用的帧号，队首最旧
    order: VecDeque<u32>,
    map: HashMap<u32, Arc<CachedFrame>>,
}

impl FrameCache {
    pub fn new(dec: Box<dyn VideoDecoder>, budget_mb: usize) -> Self {
        Self {
            dec,
            budget: budget_mb * 1024 * 1024,
            used: 0,
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    pub fn info(&self) -> &VideoInfo {
        self.dec.info()
    }

    pub fn decoder_mut(&mut self) -> &mut dyn VideoDecoder {
        self.dec.as_mut()
    }

    pub fn cached(&self) -> usize {
        self.map.len()
    }

    /// 取一帧彩色（命中缓存就直接返回；未命中则解码并记入缓存）。
    pub fn frame(&mut self, index: u32, cancel: &CancelToken) -> Result<Arc<CachedFrame>, StitchError> {
        if let Some(f) = self.map.get(&index) {
            let f = f.clone();
            self.touch(index);
            return Ok(f);
        }
        let f = read_oriented(self.dec.as_mut(), index, PixelFormat::Bgr24, cancel)?;
        let cf = Arc::new(CachedFrame {
            w: f.width as u32,
            h: f.height as u32,
            bgr: f.data,
        });
        let bytes = cf.bgr.len();
        // 单帧就超预算的极端情况：不缓存，直接返回（否则会把缓存清空还装不下）
        if bytes <= self.budget {
            self.map.insert(index, cf.clone());
            self.order.push_back(index);
            self.used += bytes;
            self.evict();
        }
        Ok(cf)
    }

    fn touch(&mut self, index: u32) {
        if let Some(p) = self.order.iter().position(|&i| i == index) {
            self.order.remove(p);
            self.order.push_back(index);
        }
    }

    fn evict(&mut self) {
        while self.used > self.budget {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(f) = self.map.remove(&old) {
                self.used -= f.bgr.len();
            }
        }
    }

    /// 换视频时清空（同尺寸换视频也要清，否则会显示上一支片子的帧）。
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used = 0;
    }
}
