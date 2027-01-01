//! 长图预览：把大图切成瓦片纹理。
//!
//! 单张纹理放不下：GPU 上限常见 16384，而长图动辄 18000×673（千里江山）甚至
//! 160000 行。Gate 0 的探针已经验证过「按 2048 切块 + 只上传看得见的那几块」能跑
//! 1000×160000（2496 张瓦片、峰值 139 MB），这里沿用同一套做法。
//!
//! 超大图（像素数超预算）在**预览**上降采样，导出仍走原图 —— 用户看的是构图和接缝，
//! 导出要的是像素。

use eframe::egui;

const TILE: usize = 1024;
/// 预览纹理最多用这么多像素（RGB 源图）。超过就做一份降采样显示版。
const MAX_PREVIEW_PX: u64 = 24_000_000;

pub struct Tiles {
    /// 显示用的宽高（可能已降采样）
    pub w: u32,
    pub h: u32,
    /// 原图宽高
    pub src_w: u32,
    pub src_h: u32,
    dim: usize,
    cols: usize,
    rows: usize,
    tex: Vec<Option<egui::TextureHandle>>,
    /// 显示用的 RGB 缓冲（降采样后的，或直接借用原图）
    rgb: std::sync::Arc<Vec<u8>>,
    pub degraded: bool,
}

impl Tiles {
    pub fn new(src_w: u32, src_h: u32, rgb: std::sync::Arc<Vec<u8>>) -> Self {
        let px = src_w as u64 * src_h as u64;
        let (w, h, data, degraded) = if px > MAX_PREVIEW_PX {
            let k = (MAX_PREVIEW_PX as f64 / px as f64).sqrt() as f32;
            let nw = ((src_w as f32 * k).round() as u32).max(1);
            let nh = ((src_h as f32 * k).round() as u32).max(1);
            (nw, nh, std::sync::Arc::new(downscale(&rgb, src_w, src_h, nw, nh)), true)
        } else {
            (src_w, src_h, rgb, false)
        };
        let cols = ((w as usize) + TILE - 1) / TILE;
        let rows = ((h as usize) + TILE - 1) / TILE;
        let n = cols * rows;
        Self {
            w,
            h,
            src_w,
            src_h,
            dim: TILE,
            cols,
            rows,
            tex: vec![None; n],
            rgb: data,
            degraded,
        }
    }

    /// 显示坐标 → 源图坐标的比例
    pub fn ratio(&self) -> f32 {
        self.src_w as f32 / self.w as f32
    }

    /// 在 `rect` 里画出整张图（自动跳过看不见的瓦片）
    pub fn paint(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: egui::Rect) {
        let clip = painter.clip_rect();
        let sx = rect.width() / self.w as f32;
        let sy = rect.height() / self.h as f32;
        for ty in 0..self.rows {
            for tx in 0..self.cols {
                let x0 = tx * self.dim;
                let y0 = ty * self.dim;
                let tw = (self.w as usize - x0).min(self.dim);
                let th = (self.h as usize - y0).min(self.dim);
                if tw == 0 || th == 0 {
                    continue;
                }
                let r = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + x0 as f32 * sx, rect.top() + y0 as f32 * sy),
                    egui::vec2(tw as f32 * sx, th as f32 * sy),
                );
                if !clip.intersects(r) {
                    continue;
                }
                let idx = ty * self.cols + tx;
                if self.tex[idx].is_none() {
                    let color = self.tile_image(x0, y0, tw, th);
                    self.tex[idx] =
                        Some(ctx.load_texture(format!("t{idx}"), color, egui::TextureOptions::LINEAR));
                }
                if let Some(t) = &self.tex[idx] {
                    painter.image(
                        t.id(),
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            }
        }
    }

    fn tile_image(&self, x0: usize, y0: usize, tw: usize, th: usize) -> egui::ColorImage {
        let mut buf = Vec::with_capacity(tw * th * 3);
        for y in 0..th {
            let row = ((y0 + y) * self.w as usize + x0) * 3;
            buf.extend_from_slice(&self.rgb[row..row + tw * 3]);
        }
        egui::ColorImage::from_rgb([tw, th], &buf)
    }

    /// 数据被改过（局部修正）后重建纹理
    pub fn invalidate(&mut self, rgb: std::sync::Arc<Vec<u8>>, w: u32, h: u32) {
        *self = Tiles::new(w, h, rgb);
    }
}

fn downscale(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    // 面积平均：长图缩得很小，最近邻会丢笔画
    let mut out = vec![0u8; dw as usize * dh as usize * 3];
    let xr = sw as f32 / dw as f32;
    let yr = sh as f32 / dh as f32;
    for y in 0..dh as usize {
        let sy0 = (y as f32 * yr).floor() as usize;
        let sy1 = (((y + 1) as f32 * yr).ceil() as usize).min(sh as usize).max(sy0 + 1);
        for x in 0..dw as usize {
            let sx0 = (x as f32 * xr).floor() as usize;
            let sx1 = (((x + 1) as f32 * xr).ceil() as usize).min(sw as usize).max(sx0 + 1);
            let mut acc = [0u32; 3];
            let mut n = 0u32;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let p = (sy * sw as usize + sx) * 3;
                    acc[0] += src[p] as u32;
                    acc[1] += src[p + 1] as u32;
                    acc[2] += src[p + 2] as u32;
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = (y * dw as usize + x) * 3;
            out[o] = (acc[0] / n) as u8;
            out[o + 1] = (acc[1] / n) as u8;
            out[o + 2] = (acc[2] / n) as u8;
        }
    }
    out
}
