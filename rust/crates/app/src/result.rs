//! 结果窗：分段 / 长图预览 / 接缝检查 / 偏移微调 / 局部修正 / 导出。
//!
//! 预览的适配规则照 v1.0：横版长图铺满高度、竖版长图铺满宽度；
//! 缩小后一律居中（横版垂直居中、竖版水平居中），放大则正常滚动。

use std::sync::Arc;

use eframe::egui;
use egui::{Color32, Margin, Rounding, Stroke, Vec2};
use v2l_core::stitch::StepLog;
use v2l_core::types::QualityReport;

use crate::jobs::ColorImage;
use crate::theme::*;
use crate::tiles::Tiles;

/// 局部修正的撤销记录
enum Op {
    /// 抹除：记下原像素，撤销时贴回
    Erase { x0: i32, y0: i32, w: i32, h: i32, patch: Vec<u8> },
    /// 剪切：记下被切掉的行
    Cut { y0: i32, rows: Vec<u8> },
}

pub enum Action {
    None,
    Close,
    /// 带人工偏移重拼（帧号, 偏移）
    ReStitch(u32, i32),
    /// 导出完成，通知主窗
    Exported(String),
}

pub struct ResultView {
    w: u32,
    h: u32,
    rgb: Arc<Vec<u8>>,
    tiles: Tiles,
    report: QualityReport,
    /// 正常处理动作（灰字列在质量面板里，不算「提示」）
    actions: Vec<String>,
    steps: Vec<StepLog>,
    elapsed: f32,
    total_frames: u32,
    name: String,
    /// 导出对话框的起始目录（空则用系统默认）
    out_dir: Option<std::path::PathBuf>,
    // 视图
    zoom: f32,
    fit: bool,
    seg: usize,
    frame: i32,
    delta: i32,
    force_used: Option<(u32, i32)>,
    // 框选
    rect: Option<[f32; 4]>,
    tmp: Option<[f32; 4]>,
    dragging: bool,
    undo: Vec<Op>,
    status: String,
    /// 用户点了「应用并重拼」：主窗读走后立刻带偏移重跑
    pub restart_at: Option<(u32, i32)>,
}

impl ResultView {
    pub fn new(
        w: u32,
        h: u32,
        img: ColorImage,
        report: QualityReport,
        actions: Vec<String>,
        steps: Vec<StepLog>,
        elapsed: f32,
        total_frames: u32,
        name: String,
        force_used: Option<(u32, i32)>,
        out_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let rgb = Arc::new(img.rgb);
        let tiles = Tiles::new(w, h, rgb.clone());
        let frame = steps
            .iter()
            .find(|s| !s.accepted)
            .map(|s| s.frame as i32)
            .unwrap_or(0);
        Self {
            w,
            h,
            rgb,
            tiles,
            report,
            actions,
            steps,
            elapsed,
            total_frames,
            name,
            out_dir,
            zoom: 0.0,
            fit: true,
            seg: 0,
            frame,
            delta: 0,
            force_used,
            rect: None,
            tmp: None,
            dragging: false,
            undo: Vec::new(),
            restart_at: None,
            status: "在长图上拖框可做局部修正；横版按高度铺满，左右滚动看全貌".into(),
        }
    }

    fn set_data(&mut self, rgb: Vec<u8>, w: u32, h: u32) {
        self.w = w;
        self.h = h;
        self.rgb = Arc::new(rgb);
        self.tiles.invalidate(self.rgb.clone(), w, h);
    }

    /// 抹除：用框上方一行的颜色填（贴近「擦掉一块 UI」的实际需求）
    fn erase(&mut self, r: [f32; 4]) {
        let x0 = r[0].max(0.0) as i32;
        let y0 = r[1].max(0.0) as i32;
        let x1 = r[2].min(self.w as f32) as i32;
        let y1 = r[3].min(self.h as f32) as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let w = self.w as usize;
        let buf = Arc::make_mut(&mut self.rgb);
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let mut patch = Vec::with_capacity(bw * bh * 3);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = (y as usize * w + x as usize) * 3;
                patch.extend_from_slice(&buf[p..p + 3]);
            }
        }
        // 逐列取框上方那一行（框贴顶时取框内第一行）
        let src_y = (y0 - 1).max(0) as usize;
        for x in x0..x1 {
            let s = (src_y * w + x as usize) * 3;
            let c = [buf[s], buf[s + 1], buf[s + 2]];
            for y in y0..y1 {
                let p = (y as usize * w + x as usize) * 3;
                buf[p] = c[0];
                buf[p + 1] = c[1];
                buf[p + 2] = c[2];
            }
        }
        self.undo.push(Op::Erase {
            x0,
            y0,
            w: bw as i32,
            h: bh as i32,
            patch,
        });
        let (w, h) = (self.w, self.h);
        let rgb = (*self.rgb).clone();
        self.set_data(rgb, w, h);
        self.rect = None;
        self.status = "已抹除框内（可撤销）".into();
    }

    /// 剪切整段（框须接近整宽）：把这几行去掉，后面的行上移
    fn cut(&mut self, r: [f32; 4]) {
        if (r[2] - r[0]) < self.w as f32 * 0.9 {
            self.status = "剪切整段要求框接近整幅宽度".into();
            return;
        }
        let y0 = r[1].max(0.0) as usize;
        let y1 = (r[3].min(self.h as f32) as usize).max(y0 + 1);
        if y0 >= self.h as usize {
            return;
        }
        let w = self.w as usize;
        let mut rgb = (*self.rgb).clone();
        let start = y0 * w * 3;
        let end = (y1 * w * 3).min(rgb.len());
        let rows = rgb[start..end].to_vec();
        rgb.drain(start..end);
        let nh = self.h - (y1 - y0) as u32;
        self.undo.push(Op::Cut {
            y0: y0 as i32,
            rows,
        });
        self.set_data(rgb, self.w, nh);
        self.rect = None;
        self.status = "已剪切该段（可撤销）".into();
    }

    fn undo_last(&mut self) {
        let Some(op) = self.undo.pop() else { return };
        let w = self.w as usize;
        let mut rgb = (*self.rgb).clone();
        match op {
            Op::Erase { x0, y0, w: bw, h: bh, patch } => {
                let mut k = 0usize;
                for y in 0..bh as usize {
                    for x in 0..bw as usize {
                        let p = ((y0 as usize + y) * w + (x0 as usize + x)) * 3;
                        if p + 2 < rgb.len() {
                            rgb[p] = patch[k];
                            rgb[p + 1] = patch[k + 1];
                            rgb[p + 2] = patch[k + 2];
                        }
                        k += 3;
                    }
                }
            }
            Op::Cut { y0, rows } => {
                let at = (y0 as usize * w * 3).min(rgb.len());
                rgb.splice(at..at, rows);
            }
        }
        let nh = (rgb.len() / (w.max(1) * 3)) as u32;
        self.set_data(rgb, self.w, nh);
        self.status = "已撤销上一次修正".into();
    }

    fn quality_text(&self) -> (String, Color32) {
        match &self.report {
            QualityReport::Ok => ("质量：通过".into(), OK_GREEN),
            QualityReport::Warn(v) => (format!("质量：{} 项提示", v.len()), WARN_ORANGE),
            QualityReport::Incomplete(v) => (format!("质量：不完整（{} 项）", v.len()), WARN_ORANGE),
            QualityReport::Failed(_) => ("质量：失败".into(), DANGER),
        }
    }

    /// 接缝检查的行：报告条目 + 正常处理动作 + 跳过的帧
    fn seams(&self) -> Vec<(char, String, Color32)> {
        let mut out: Vec<(char, String, Color32)> = Vec::new();
        match &self.report {
            QualityReport::Ok => out.push(('√', "未发现倾角、速度、置信度异常".into(), OK_GREEN)),
            QualityReport::Warn(v) | QualityReport::Incomplete(v) => {
                for s in v {
                    out.push(('△', s.clone(), WARN_ORANGE));
                }
            }
            QualityReport::Failed(s) => out.push(('×', s.clone(), DANGER)),
        }
        // 正常处理动作走灰字「·」：它们不是问题，只是「程序替你做了什么」
        for a in &self.actions {
            out.push(('·', a.clone(), TEXT_DIM));
        }
        for st in self.steps.iter().filter(|s| !s.accepted).take(12) {
            out.push((
                '△',
                format!(
                    "帧 {}：位移 {:.1} 置信度 {:.2}，已跳过",
                    st.frame, st.s, st.conf
                ),
                WARN_ORANGE,
            ));
        }
        out
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        fmt: &mut usize,
        status_out: &mut String,
    ) -> bool {
        let mut action = Action::None;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && (self.rect.is_some() || self.tmp.is_some())
        {
            self.rect = None;
            self.tmp = None;
            self.dragging = false;
            self.status = "已取消框选（Esc）".into();
        }

        let (rw, rh) = (self.w, self.h);

        // ── 顶栏
        egui::TopBottomPanel::top("r_head")
            .exact_height(42.0)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(14.0, 0.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(egui::RichText::new(format!("{rw} × {rh}")).size(14.0).strong());
                    ui.label(
                        egui::RichText::new(format!("· 用时 {:.1} 秒 ·", self.elapsed))
                            .size(12.5)
                            .color(TEXT_DIM),
                    );
                    let (qt, qc) = self.quality_text();
                    ui.label(egui::RichText::new(qt).size(12.5).color(qc));
                    if self.tiles.degraded {
                        ui.label(
                            egui::RichText::new("· 预览已降采样，导出仍为原分辨率")
                                .size(11.5)
                                .color(WARN_ORANGE),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("关闭窗口").clicked() {
                            action = Action::Close;
                        }
                    });
                });
            });

        // ── 底栏
        egui::TopBottomPanel::bottom("r_bot")
            .exact_height(46.0)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(14.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(egui::RichText::new("导出格式").size(12.0).color(TEXT_DIM));
                    egui::ComboBox::from_id_source("r_fmt")
                        .selected_text(["PNG", "JPEG"][(*fmt).min(1)])
                        .width(84.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(fmt, 0, "PNG");
                            ui.selectable_value(fmt, 1, "JPEG");
                        });
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("导出图片").size(13.0).color(Color32::WHITE),
                            )
                            .fill(ACCENT)
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(96.0, 30.0)),
                        )
                        .clicked()
                    {
                        let stem = std::path::Path::new(&self.name)
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "长图".into());
                        // 默认文件名带版本号：PNG 的属性面板在 Windows 上读不到内嵌元数据
                        //（iTXt/eXIf/XMP 三种都试过，资源管理器一律只显示分辨率），
                        // 所以把版本也放到文件名里，肉眼一眼能倒查是哪个版本导出的。
                        let default = format!(
                            "{stem}_长图_v{}.{}",
                            env!("CARGO_PKG_VERSION"),
                            if *fmt == 0 { "png" } else { "jpg" }
                        );
                        if let Some(path) =
                            crate::dialog::save_image(&default, *fmt == 0, self.out_dir.as_deref())
                        {
                            let stamp = now_local();
                            let note = format!(
                                "源文件 {} · 尺寸 {}×{} · 帧数 {} · 用时 {:.1}s · 导出 {}",
                                self.name, self.w, self.h, self.total_frames, self.elapsed, stamp
                            );
                            let r = if *fmt == 0 {
                                v2l_media::save_png_meta(
                                    &path,
                                    self.w,
                                    self.h,
                                    &self.rgb,
                                    &[("Comment", note)],
                                )
                            } else {
                                // JPEG 的 COM 按惯例只放 ASCII，这里不带中文文件名。
                                let ascii = format!(
                                    "{}x{} {} frames {:.1}s {}",
                                    self.w, self.h, self.total_frames, self.elapsed, stamp
                                );
                                v2l_media::save_jpeg_meta(&path, self.w, self.h, &self.rgb, 92, &ascii)
                            };
                            match r {
                                Ok(bytes) => {
                                    self.status =
                                        format!("已导出 {}（{}）", path.display(), fmt_size(bytes));
                                    action = Action::Exported(self.status.clone());
                                }
                                Err(e) => self.status = format!("导出失败：{e}"),
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(&self.status).size(11.5).color(TEXT_DIM));
                    });
                });
            });

        // ── 左：分段
        egui::SidePanel::left("r_seg")
            .exact_width(158.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(10.0, 8.0)),
            )
            .show(ctx, |ui| {
                hint(ui, "分段");
                ui.add_space(4.0);
                let vertical = rw <= (rh as f32 * 1.15) as u32;
                let span = if vertical {
                    (rh / 8).max(600)
                } else {
                    (rw / 8).max(600)
                };
                let total = if vertical { rh } else { rw };
                let n = (total as f32 / span as f32).ceil().max(1.0) as usize;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for i in 0..n {
                            let a = i as u32 * span;
                            let b = ((i as u32 + 1) * span).min(total);
                            let label = if vertical {
                                format!("段 {}  y {}–{}", i + 1, a, b)
                            } else {
                                format!("段 {}  x {}–{}", i + 1, a, b)
                            };
                            if ui
                                .add_sized(
                                    [ui.available_width(), 26.0],
                                    egui::SelectableLabel::new(self.seg == i, label),
                                )
                                .clicked()
                            {
                                self.seg = i;
                            }
                        }
                    });
            });

        // ── 右：检查与微调
        egui::SidePanel::right("r_right")
            .exact_width(252.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 框选之后：「局部修正」置顶，否则用户得先滚过十几条接缝提示才找得到按钮
                        if self.rect.is_some() {
                            self.block_fix(ui);
                            ui.add_space(10.0);
                            self.block_offset(ui, &mut action);
                            ui.add_space(10.0);
                            self.block_seams(ui);
                        } else {
                            self.block_seams(ui);
                            ui.add_space(10.0);
                            self.block_offset(ui, &mut action);
                            ui.add_space(10.0);
                            self.block_fix(ui);
                        }
                        ui.add_space(10.0);
                    });
            });

        // ── 中：长图
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(10.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui
                        .add_sized([52.0, 24.0], egui::Button::new(egui::RichText::new("缩小").size(11.5)))
                        .clicked()
                    {
                        self.fit = false;
                        self.zoom = (self.zoom / 1.25).max(0.02);
                    }
                    ui.label(
                        egui::RichText::new(format!("{:.0}%", self.zoom * 100.0))
                            .size(11.5)
                            .color(TEXT),
                    );
                    if ui
                        .add_sized([52.0, 24.0], egui::Button::new(egui::RichText::new("放大").size(11.5)))
                        .clicked()
                    {
                        self.fit = false;
                        self.zoom = (self.zoom * 1.25).min(4.0);
                    }
                    if ui
                        .add_sized(
                            [78.0, 24.0],
                            egui::Button::new(egui::RichText::new("适应窗口").size(11.5)),
                        )
                        .clicked()
                    {
                        self.fit = true;
                    }
                    let mode = if rw > rh {
                        "横版：铺满高度，横向滚动看全貌"
                    } else {
                        "竖版：铺满宽度，纵向滚动看全貌"
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(mode).size(11.0).color(TEXT_DIM));
                    });
                });
                ui.add_space(4.0);

                let vw = (ui.available_width() - 26.0).max(80.0);
                let vh = (ui.available_height() - 18.0).max(80.0);
                if self.fit || self.zoom <= 0.0 {
                    self.zoom = if rw > rh {
                        vh / rh as f32
                    } else {
                        vw / rw as f32
                    };
                }
                let s = self.zoom.clamp(0.02, 4.0);
                let disp = Vec2::new(rw as f32 * s, rh as f32 * s);

                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    // 拖拽留给「框选局部修正」，不用来滚动画布（否则框选永远画不出来）
                    .drag_to_scroll(false)
                    .show(ui, |ui| {
                        // 内容区至少铺满视口，图在内容区里居中（缩小的时候居中，放大后照常滚动）。
                        // v2.1（实测反馈 ①）：竖幅长图**顶部对齐**、水平居中；横幅长图上下居中。
                        // 视口尺寸取 ScrollArea 内部的 `available_size()`，比外面减固定像素准，
                        // 否则内容区比视口宽一截，竖幅图会看着偏右。
                        let view = ui.available_size();
                        let content = Vec2::new(disp.x.max(view.x), disp.y.max(view.y));
                        let (outer, resp) =
                            ui.allocate_exact_size(content, egui::Sense::click_and_drag());
                        // v2.1（实测反馈 ①）：竖幅长图**顶部对齐**（宽度适配后从顶端看起，
                        // 与主窗预览一个口径）；横幅长图才上下居中。
                        let rect = if rh > rw {
                            let x = outer.left() + ((outer.width() - disp.x) * 0.5).max(0.0);
                            egui::Rect::from_min_size(egui::pos2(x, outer.top()), disp)
                        } else {
                            egui::Rect::from_center_size(outer.center(), disp)
                        };
                        let painter = ui.painter_at(outer);
                        self.tiles.paint(ctx, &painter, rect);

                        // 框选
                        if resp.drag_started() {
                            // 起点必须取「按下时的位置」：快速拖动时第一个 move 事件已经把
                            // 指针带远了，用当前指针位置当起点会得到 0 宽的框
                            let p0 = ctx
                                .input(|i| i.pointer.press_origin())
                                .or_else(|| resp.interact_pointer_pos());
                            if let Some(pos) = p0 {
                                self.tmp = Some([pos.x, pos.y, pos.x, pos.y]);
                                self.dragging = true;
                            }
                        }
                        if self.dragging && resp.dragged() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                if let Some(t) = &mut self.tmp {
                                    t[2] = pos.x;
                                    t[3] = pos.y;
                                }
                            }
                        }
                        if resp.clicked() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let inside = self
                                    .rect
                                    .map(|b| {
                                        egui::Rect::from_min_max(
                                            egui::pos2(
                                                rect.left() + b[0] * s,
                                                rect.top() + b[1] * s,
                                            ),
                                            egui::pos2(
                                                rect.left() + b[2] * s,
                                                rect.top() + b[3] * s,
                                            ),
                                        )
                                        .contains(pos)
                                    })
                                    .unwrap_or(false);
                                if !inside && self.rect.is_some() {
                                    self.rect = None;
                                    self.tmp = None;
                                    self.status = "已取消框选".into();
                                }
                            }
                        }
                        if resp.drag_stopped() {
                            self.dragging = false;
                            if let Some(mut t) = self.tmp.take() {
                                let (x0, x1) = (t[0].min(t[2]), t[0].max(t[2]));
                                let (y0, y1) = (t[1].min(t[3]), t[1].max(t[3]));
                                if x1 - x0 >= 6.0 && y1 - y0 >= 6.0 {
                                    let to_img = |v: f32, base: f32| (v - base) / s;
                                    self.rect = Some([
                                        to_img(x0, rect.left()).max(0.0),
                                        to_img(y0, rect.top()).max(0.0),
                                        to_img(x1, rect.left()).min(rw as f32),
                                        to_img(y1, rect.top()).min(rh as f32),
                                    ]);
                                    self.status = "已框选，可在右侧选择处理方式".into();
                                }
                            }
                        }
                        if let Some(t) = self.tmp {
                            let (x0, x1) = (t[0].min(t[2]), t[0].max(t[2]));
                            let (y0, y1) = (t[1].min(t[3]), t[1].max(t[3]));
                            let r =
                                egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
                            painter.rect_filled(
                                r,
                                Rounding::ZERO,
                                Color32::from_rgba_unmultiplied(226, 59, 46, 42),
                            );
                            dashed(&painter, r, Stroke::new(2.0, Color32::from_rgb(226, 59, 46)));
                        } else if let Some(b) = self.rect {
                            let r = egui::Rect::from_min_max(
                                egui::pos2(rect.left() + b[0] * s, rect.top() + b[1] * s),
                                egui::pos2(rect.left() + b[2] * s, rect.top() + b[3] * s),
                            );
                            painter.rect_filled(
                                r,
                                Rounding::ZERO,
                                Color32::from_rgba_unmultiplied(226, 59, 46, 42),
                            );
                            dashed(&painter, r, Stroke::new(2.0, Color32::from_rgb(226, 59, 46)));
                        }
                    });
            });

        match action {
            Action::Close => {
                *status_out = "已返回主窗".into();
                return true;
            }
            Action::ReStitch(f, d) => {
                self.restart_at = Some((f, d));
                *status_out = format!("按帧 {f} 偏移 {d} px 重拼…");
                return true;
            }
            Action::Exported(s) => {
                *status_out = s;
            }
            Action::None => {}
        }
        false
    }

    // ──────────────────────────────────────────── 右栏三块（顺序随是否框选切换）

    fn block_seams(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("接缝检查").size(12.5).strong());
        ui.add_space(3.0);
        egui::Frame::none()
            .fill(CARD_BG)
            .rounding(Rounding::same(8.0))
            .stroke(Stroke::new(1.0, LINE))
            .inner_margin(Margin::same(8.0))
            .show(ui, |ui| {
                for (mark, text, color) in self.seams() {
                    ui.label(
                        egui::RichText::new(format!("{mark} {text}"))
                            .size(11.5)
                            .color(color),
                    );
                }
            });
    }

    fn block_offset(&mut self, ui: &mut egui::Ui, action: &mut Action) {
        ui.label(egui::RichText::new("偏移微调").size(12.5).strong());
        ui.add_space(3.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("帧号").size(12.0).color(TEXT_DIM));
                ui.add(
                    egui::DragValue::new(&mut self.frame)
                        .clamp_range(0..=self.total_frames as i32)
                        .speed(1.0),
                );
                ui.label(
                    egui::RichText::new(format!("/ {}", self.total_frames))
                        .size(11.0)
                        .color(TEXT_HINT),
                );
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("偏移").size(12.0).color(TEXT_DIM));
                ui.add(
                    egui::DragValue::new(&mut self.delta)
                        .clamp_range(-200..=200)
                        .speed(0.5),
                );
                ui.label(egui::RichText::new("px").size(11.0).color(TEXT_HINT));
            });
            hint(ui, "正数＝这一帧与前一帧重叠更多（画面再往下走）");
            if let Some((f, d)) = self.force_used {
                hint(ui, &format!("本次结果已采用：帧 {f} 偏移 {d} px"));
            }
            if ui
                .add_sized([ui.available_width(), 28.0], egui::Button::new("应用并重拼"))
                .clicked()
            {
                *action = Action::ReStitch(self.frame.max(0) as u32, self.delta);
            }
        });
    }

    fn block_fix(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("局部修正").size(12.5).strong());
        ui.add_space(3.0);
        card(ui, |ui| {
            if let Some(r) = self.rect {
                ui.label(
                    egui::RichText::new(format!(
                        "已框选 x {:.0}~{:.0}, y {:.0}~{:.0}（{:.0}×{:.0}）",
                        r[0],
                        r[2],
                        r[1],
                        r[3],
                        r[2] - r[0],
                        r[3] - r[1]
                    ))
                    .size(11.5),
                );
                hint(ui, "空白处单击或按 Esc 可取消框选");
            } else {
                hint(ui, "在长图上拖框选中拼错的一块，再选下面一种处理。");
            }
            ui.add_space(3.0);
            let has = self.rect;
            if ui
                .add_enabled(
                    has.is_some(),
                    egui::Button::new(egui::RichText::new("抹除框内（填邻近底色）").size(12.0))
                        .min_size(Vec2::new(ui.available_width(), 26.0)),
                )
                .clicked()
            {
                if let Some(r) = has {
                    self.erase(r);
                }
            }
            ui.add_space(4.0);
            if ui
                .add_enabled(
                    has.is_some(),
                    egui::Button::new(egui::RichText::new("剪切整段（框须近整宽）").size(12.0))
                        .min_size(Vec2::new(ui.available_width(), 26.0)),
                )
                .clicked()
            {
                if let Some(r) = has {
                    self.cut(r);
                }
            }
            ui.add_space(4.0);
            if ui
                .add_enabled(
                    !self.undo.is_empty(),
                    egui::Button::new(egui::RichText::new("撤销修正").size(12.0))
                        .min_size(Vec2::new(ui.available_width(), 26.0)),
                )
                .clicked()
            {
                self.undo_last();
            }
        });
    }
}

/// 导出时间戳（本地时间，东八区）。只为在成图属性里留个「哪天导的」，
/// 不追求跨时区正确，所以不走 UTC 换算。
fn now_local() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = secs + 8 * 3600;
    let days = local.div_euclid(86400);
    let sod = local.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        (sod / 60) % 60,
        sod % 60
    )
}

/// Howard Hinnant 的 civil_from_days：把「1970-01-01 起的天数」折成年月日。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
