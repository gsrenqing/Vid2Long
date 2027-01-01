//! 视频转长图 v2.6.8（英文名 Vid2Long）—— 把滚动/摇拍录屏拼成一张长图。
//!
//! 界面照 Gate 0 验收过的样机（`gate0ui`）1:1 搬过来，逻辑全部接真实内核：
//! 主窗预览是视频单帧（整帧可见，复刻 v1.0 的手感），结果窗预览是长图
//! （横版铺满高度、竖版铺满宽度）。

// 发布版是纯 GUI 程序：不加这一行，Windows 会给进程配一个控制台窗口，
// 用户一关那个黑窗，程序就跟着退了（实测反馈 ①）。
// debug 版保留控制台，方便看 println 与 backtrace。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod dialog;
mod jobs;
mod result;
mod sha256;
mod theme;
mod tiles;
mod updater;

use std::path::PathBuf;
use std::time::Instant;

use eframe::egui;
use egui::{Color32, Margin, Rounding, Stroke, Vec2};
use theme::*;
use v2l_core::types::{Rect, StitchOptions, VideoInfo};

/// 预览缩放范围：1.0 = 整帧适应（100%）
const ZOOM_MIN: f32 = 0.5;
const ZOOM_MAX: f32 = 8.0;

#[derive(Clone, Copy, PartialEq)]
enum View {
    Main,
    Result,
}

pub struct Video {
    pub path: PathBuf,
    pub name: String,
    pub info: VideoInfo,
    pub worker: jobs::VideoWorker,
    pub bytes: u64,
}

pub struct App {
    view: View,
    // ── 视频
    video: Option<Video>,
    tex: Option<egui::TextureHandle>,
    tex_idx: Option<u32>,
    shown_dims: (u32, u32),
    last_req: Option<u32>,
    // ── 选区与参数
    dir: u8, // 0 自动 1 垂直 2 水平
    auto_overlay: bool,
    sel: [f32; 4],
    sel0: [f32; 4],
    drag: Option<Hit>,
    anchor: Vec2,
    /// 预览缩放：1.0 = 整帧适应；>1 时 pcenter（图像坐标）决定可见中心
    pzoom: f32,
    pcenter: Vec2,
    /// 正在右键平移预览
    pan: bool,
    // ── 时间轴
    cur_frame: i32,
    in_frame: i32,
    out_frame: i32,
    total: i32,
    playing: bool,
    play_acc: f32,
    hold_l: f32,
    acc_l: f32,
    hold_r: f32,
    acc_r: f32,
    step: i32,
    max_shift: i32,
    conf: f32,
    fmt: usize,
    out_dir: String,
    show_adv: bool,
    // ── 任务
    job: Option<jobs::StitchJob>,
    progress: f32,
    progress_msg: String,
    pub force: Option<(u32, i32)>,
    // ── 结果
    result: Option<result::ResultView>,
    // ── 外壳
    status: String,
    about: bool,
    pub upd: updater::Updater,
    started: Instant,
    /// 启动窗是否已摆到屏幕正中（只做一次）
    placed: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, open: Option<PathBuf>) -> Self {
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let mut a = Self {
            view: View::Main,
            video: None,
            tex: None,
            tex_idx: None,
            shown_dims: (0, 0),
            last_req: None,
            dir: 0,
            auto_overlay: true,
            sel: [0.0, 0.0, 1.0, 1.0],
            sel0: [0.0, 0.0, 1.0, 1.0],
            drag: None,
            anchor: Vec2::ZERO,
            pzoom: 1.0,
            pcenter: Vec2::ZERO,
            pan: false,
            cur_frame: 0,
            in_frame: 0,
            out_frame: 1,
            total: 1,
            playing: false,
            play_acc: 0.0,
            hold_l: 0.0,
            acc_l: 0.0,
            hold_r: 0.0,
            acc_r: 0.0,
            step: 3,
            max_shift: 400,
            conf: 0.55,
            fmt: 0,
            out_dir: String::new(),
            show_adv: false,
            job: None,
            progress: 0.0,
            progress_msg: String::new(),
            force: None,
            result: None,
            status: updater::take_startup_note()
                .unwrap_or_else(|| "把视频拖进来，或点左上角虚线框选择文件。".into()),
            about: false,
            upd: updater::Updater::new(),
            started: Instant::now(),
            placed: false,
        };
        if let Some(p) = open {
            a.load_video(p);
        }
        a
    }

    fn load_video(&mut self, path: PathBuf) {
        match jobs::VideoWorker::open(&path) {
            Ok(w) => {
                let info = w.info().clone();
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let bytes = std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                let total = info.frames.max(1) as i32;
                self.total = total;
                self.in_frame = 0;
                self.out_frame = total - 1;
                self.cur_frame = 0;
                self.tex = None;
                self.tex_idx = None;
                self.last_req = None;
                self.sel = [0.0, 0.0, info.width as f32, info.height as f32];
                self.sel0 = self.sel;
                self.drag = None;
                self.force = None;
                if self.out_dir.is_empty() {
                    if let Some(d) = path.parent() {
                        self.out_dir = d.display().to_string();
                    }
                }
                self.status = format!(
                    "已载入 {name}：{}×{}，{:.2} fps，{} 帧（{:.1} 秒）",
                    info.width,
                    info.height,
                    info.fps.as_f64(),
                    info.frames,
                    info.duration_ms as f64 / 1000.0
                );
                self.video = Some(Video {
                    path,
                    name,
                    info,
                    worker: w,
                    bytes,
                });
            }
            Err(e) => {
                self.status = format!("打不开这个文件：{e}");
            }
        }
    }

    fn frame_size(&self) -> (f32, f32) {
        self.video
            .as_ref()
            .map(|v| (v.info.width as f32, v.info.height as f32))
            .unwrap_or((0.0, 0.0))
    }

    fn fps(&self) -> f32 {
        self.video
            .as_ref()
            .map(|v| v.info.fps.as_f64() as f32)
            .filter(|f| *f > 1.0)
            .unwrap_or(25.0)
    }

    /// 导出图片时对话框的起始目录：优先「输出目录」，否则视频所在目录
    fn output_dir(&self) -> Option<std::path::PathBuf> {
        let d = std::path::PathBuf::from(&self.out_dir);
        if d.is_dir() {
            Some(d)
        } else {
            self.video
                .as_ref()
                .and_then(|v| v.path.parent().map(|p| p.to_path_buf()))
        }
    }

    fn sel_rect(&self) -> [f32; 4] {
        let (iw, ih) = self.frame_size();
        let [mut x0, mut y0, mut x1, mut y1] = self.sel;
        x0 = x0.clamp(0.0, iw);
        x1 = x1.clamp(0.0, iw);
        y0 = y0.clamp(0.0, ih);
        y1 = y1.clamp(0.0, ih);
        [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
    }

    fn is_full_sel(&self) -> bool {
        let (iw, ih) = self.frame_size();
        let r = self.sel_rect();
        r[0] <= 1.0 && r[1] <= 1.0 && r[2] >= iw - 1.0 && r[3] >= ih - 1.0
    }

    fn step_frames(&mut self, n: i32) {
        let f = (self.cur_frame + n).clamp(0, self.out_frame.max(0));
        self.cur_frame = f;
    }

    /// 播放推进 + 键盘（复刻 v1.0：空格播放暂停，←/→ 短按一帧、长按一秒步进，到终点停住）
    fn tick_playback(&mut self, ctx: &egui::Context) {
        let dt = ctx.input(|i| i.stable_dt).min(0.10);
        let fps = self.fps();
        if self.playing {
            self.play_acc += dt * fps;
            let adv = self.play_acc.floor();
            if adv >= 1.0 {
                self.play_acc -= adv;
                let next = self.cur_frame + adv as i32;
                if next >= self.out_frame {
                    // D15：到终点停住，不回卷、不循环
                    self.cur_frame = self.out_frame;
                    self.playing = false;
                    self.play_acc = 0.0;
                } else {
                    self.cur_frame = next;
                }
            }
            ctx.request_repaint();
        }

        if ctx.wants_keyboard_input() {
            return;
        }
        let (l_down, r_down, l_press, r_press, space) = ctx.input(|i| {
            (
                i.key_down(egui::Key::ArrowLeft),
                i.key_down(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Space),
            )
        });
        if space {
            self.playing = !self.playing;
            self.play_acc = 0.0;
        }
        if l_press {
            self.step_frames(-1);
            self.hold_l = 0.0;
            self.acc_l = 0.0;
        }
        if r_press {
            self.step_frames(1);
            self.hold_r = 0.0;
            self.acc_r = 0.0;
        }
        let one_sec = fps.round() as i32;
        if l_down && !l_press {
            self.hold_l += dt;
            if self.hold_l > 0.30 {
                self.acc_l += dt;
                if self.acc_l >= 0.12 {
                    self.acc_l = 0.0;
                    self.step_frames(-one_sec);
                }
            }
        }
        if r_down && !r_press {
            self.hold_r += dt;
            if self.hold_r > 0.30 {
                self.acc_r += dt;
                if self.acc_r >= 0.12 {
                    self.acc_r = 0.0;
                    self.step_frames(one_sec);
                }
            }
        }
        if !l_down {
            self.hold_l = 0.0;
            self.acc_l = 0.0;
        }
        if !r_down {
            self.hold_r = 0.0;
            self.acc_r = 0.0;
        }
    }

    /// 取当前帧：请求 + 收新帧 + 上传纹理
    fn pump_frames(&mut self, ctx: &egui::Context) {
        let Some(v) = &self.video else { return };
        if self.last_req != Some(self.cur_frame as u32) {
            v.worker.request(self.cur_frame.max(0) as u32);
            self.last_req = Some(self.cur_frame as u32);
        }
        let got = v.worker.take();
        if let Some((idx, f)) = got {
            let color = egui::ColorImage::from_rgb([f.w as usize, f.h as usize], &f.bgr_rgb());
            self.tex = Some(ctx.load_texture("frame", color, egui::TextureOptions::LINEAR));
            self.tex_idx = Some(idx);
            self.shown_dims = (f.w, f.h);
            // 解到的不是我们要的那帧：下一轮再请求一次
            if idx != self.cur_frame.max(0) as u32 {
                self.last_req = None;
            }
            ctx.request_repaint();
        }
        if self.tex_idx != Some(self.cur_frame.max(0) as u32) {
            ctx.request_repaint();
        }
    }

    fn start_job(&mut self) {
        let Some(v) = &self.video else {
            self.status = "先拖入一个视频。".into();
            return;
        };
        if self.out_frame <= self.in_frame {
            self.status = "终点必须在起点之后。".into();
            return;
        }
        let r = self.sel_rect();
        let (iw, ih) = self.frame_size();
        let rect = if self.is_full_sel() {
            Rect::full(iw as i32, ih as i32)
        } else {
            jobs::rect_of(r)
        };
        let opts = StitchOptions {
            rect,
            in_frame: self.in_frame as u32,
            out_frame: self.out_frame as u32,
            axis: jobs::axis_of(self.dir),
            step: self.step.max(1) as u32,
            max_shift: self.max_shift,
            conf_thr: self.conf,
            auto_band: true,
            detect_bands: true,
            auto_overlay: self.auto_overlay,
            force: self.force,
        };
        self.progress = 0.0;
        self.progress_msg = "准备中…".into();
        self.job = Some(jobs::StitchJob::spawn(jobs::JobParams {
            path: v.path.clone(),
            info: v.info.clone(),
            opts,
        }));
        self.status = "开始拼接…".into();
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        let (pct, msg) = job.progress();
        self.progress = pct / 100.0;
        self.progress_msg = msg;
        ctx.request_repaint();
        match job.poll() {
            None => {}
            Some(jobs::JobEvent::Done(out, img)) => {
                let elapsed = job.started.elapsed().as_secs_f32();
                let name = self
                    .video
                    .as_ref()
                    .map(|v| v.name.clone())
                    .unwrap_or_default();
                let total = self.total.max(0) as u32;
                let out_dir = self.output_dir();
                let r = result::ResultView::new(
                    img.w,
                    img.h,
                    img,
                    out.report.clone(),
                    out.actions.clone(),
                    out.steps.clone(),
                    elapsed,
                    total,
                    name,
                    self.force,
                    out_dir,
                );
                self.result = Some(r);
                self.view = View::Result;
                self.job = None;
                self.status = "拼接完成".into();
            }
            Some(jobs::JobEvent::Failed(e)) => {
                self.status = format!("失败：{e}");
                self.job = None;
                self.progress = 0.0;
            }
            Some(jobs::JobEvent::Cancelled) => {
                self.status = "已取消".into();
                self.job = None;
                self.progress = 0.0;
            }
        }
    }

    // ──────────────────────────────────────────────── 主窗口

    fn main_view(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status")
            .exact_height(26.0)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(12.0, 5.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&self.status).size(12.0).color(TEXT_DIM));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                .size(12.0)
                                .color(TEXT_DIM),
                        );
                    });
                });
            });

        egui::SidePanel::left("left")
            .exact_width(300.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(14.0, 12.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.left_panel(ui));
            });

        egui::SidePanel::right("right")
            .exact_width(252.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(14.0, 12.0)),
            )
            .show(ctx, |ui| self.right_panel(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(PANEL_BG)
                    .inner_margin(Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| {
                let timeline_h = 176.0;
                let zoom_h = 26.0;
                let preview_h = (ui.available_height() - timeline_h - zoom_h - 12.0).max(120.0);
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), preview_h),
                    egui::Sense::click_and_drag(),
                );
                self.frame_preview(ui, ctx, rect, &resp);
                ui.add_space(6.0);
                self.preview_zoom_bar(ui);
                ui.add_space(6.0);
                self.timeline(ui);
            });
    }

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        // 左栏要保证 1024×660 默认窗口一屏放得下（用户要求右侧无需滑动、左栏也不出现滚动条）
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(egui::RichText::new("视频转长图").size(19.0).strong().color(TEXT));
        ui.add_space(2.0);

        // 虚线框高度按剩余空间自适应：内容多了就压到 56，够宽裕就 78
        let drop_h = (ui.available_height() - 392.0).clamp(46.0, 72.0);
        group_title(ui, "1  导入");
        if dashed_drop_zone(ui, drop_h, "拖入视频文件", "或点击选择 · mp4 / mov / mkv / avi").clicked() {
            if self.job.is_some() {
                self.status = "正在拼接，等它跑完或先点「取消」再换视频".into();
            } else if let Some(p) = dialog::open_video() {
                self.load_video(p);
            }
        }
        ui.add_space(4.0);

        card(ui, |ui| {
            if let Some(v) = &self.video {
                ui.label(egui::RichText::new(&v.name).size(12.5).strong());
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(format!(
                        "{} × {} · {:.2} fps · {:.1} 秒",
                        v.info.width,
                        v.info.height,
                        v.info.fps.as_f64(),
                        v.info.duration_ms as f64 / 1000.0
                    ))
                    .size(11.5)
                    .color(TEXT_DIM),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "{} 帧 · {}{}",
                        v.info.frames,
                        fmt_size(v.bytes),
                        if v.info.frames_estimated { "（帧数为估计值）" } else { "" }
                    ))
                    .size(11.5)
                    .color(TEXT_DIM),
                );
            } else {
                ui.label(egui::RichText::new("未选择文件").size(12.0).color(TEXT_DIM));
            }
        });

        // 「全屏 / 重置选区」并到小标题同一行，省一行高度
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("2  内容区").size(13.0).color(TEXT).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("全屏 / 重置选区").size(11.0))
                            .frame(false),
                    )
                    .on_hover_text("把截取区域恢复成整帧")
                    .clicked()
                {
                    let (iw, ih) = self.frame_size();
                    self.sel = [0.0, 0.0, iw, ih];
                    self.status = "选区已重置为整幅".into();
                }
            });
        });
        ui.add_space(1.0);

        hint(
            ui,
            "边缘固定元素（状态栏 / 标题栏 / 底部导航键条）请拖动选框排除在截取区域之外；未排除的，不参与拼接，只在成品对应端保留一次",
        );
        ui.add_space(2.0);
        ui.checkbox(&mut self.auto_overlay, "自动去除画面内无关悬浮元素（测试功能）");
        hint(ui, "画面里位置不动、却挡住滚动内容的小挂件（进度胶囊、浮动按钮、水印）");

        group_title(ui, "3  方向");
        // 三个方向做成一排（原三行单选框太占高度，1024×660 会挤掉高级参数）
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (i, label) in ["自动判断", "垂直滚动", "水平滚动"].iter().enumerate() {
                let sel = self.dir as usize == i;
                let b = egui::Button::new(
                    egui::RichText::new(*label)
                        .size(12.0)
                        .color(if sel { Color32::WHITE } else { TEXT }),
                )
                .fill(if sel { ACCENT } else { CARD_BG })
                .rounding(Rounding::same(6.0))
                .stroke(Stroke::new(1.0, if sel { ACCENT } else { LINE }))
                .min_size(Vec2::new(0.0, 27.0));
                if ui.add(b).clicked() {
                    self.dir = i as u8;
                }
            }
        });

        // 高级参数默认收起：1024×660 一屏放下才不出现滚动条（用户不接受左栏滚动）
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let tail = if self.show_adv { "（收起）" } else { "（展开）" };
            let r = ui.add(
                egui::Button::new(
                    egui::RichText::new(format!("4  高级参数{tail}"))
                        .size(13.0)
                        .color(TEXT)
                        .strong(),
                )
                .frame(false),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                hint(
                    ui,
                    &format!(
                        "步长 {} · 位移 {} · 阈值 {:.2}",
                        self.step, self.max_shift, self.conf
                    ),
                );
            });
            if r.clicked() {
                self.show_adv = !self.show_adv;
            }
        });
        if self.show_adv {
            egui::Grid::new("adv")
                .num_columns(2)
                .spacing([8.0, 5.0])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("抽帧步长").size(12.0).color(TEXT_DIM));
                    stepper(ui, &mut self.step, 1, 40.0);
                    ui.end_row();
                    ui.label(egui::RichText::new("最大单帧位移").size(12.0).color(TEXT_DIM));
                    stepper(ui, &mut self.max_shift, 10, 40.0);
                    ui.end_row();
                    ui.label(egui::RichText::new("置信度阈值").size(12.0).color(TEXT_DIM));
                    ui.add_sized(
                        [86.0, 26.0],
                        egui::DragValue::new(&mut self.conf)
                            .speed(0.01)
                            .clamp_range(0.30..=1.0)
                            .fixed_decimals(2),
                    );
                    ui.end_row();
                });
        }
    }

    fn right_panel(&mut self, ui: &mut egui::Ui) {
        group_title(ui, "5  输出");
        hint(ui, "格式");
        egui::ComboBox::from_id_source("fmt")
            .selected_text(["PNG（无损）", "JPEG（体积小）"][self.fmt.min(1)])
            .width(ui.available_width() - 4.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.fmt, 0, "PNG（无损）");
                ui.selectable_value(&mut self.fmt, 1, "JPEG（体积小）");
            });

        ui.add_space(8.0);
        hint(ui, "输出目录");
        ui.horizontal(|ui| {
            ui.add_sized(
                [ui.available_width() - 34.0, 26.0],
                egui::TextEdit::singleline(&mut self.out_dir).hint_text("与视频同目录"),
            );
            if ui.add_sized([30.0, 26.0], egui::Button::new("…")).clicked() {
                if let Some(d) = dialog::pick_dir() {
                    self.out_dir = d.display().to_string();
                }
            }
        });

        ui.add_space(18.0);
        let running = self.job.is_some();
        let start = egui::Button::new(
            egui::RichText::new("开始拼接")
                .size(17.0)
                .color(Color32::WHITE),
        )
        .fill(if running {
            Color32::from_rgb(214, 128, 124)
        } else {
            DANGER
        })
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(ui.available_width(), 46.0));
        if ui
            .add_enabled(!running && self.video.is_some(), start)
            .clicked()
        {
            self.force = None;
            self.start_job();
        }

        // 取消与进度只在真的有任务在跑时出现（空闲态不摆一个按不动的「取消」）
        if running {
            ui.add_space(8.0);
            let cancel = egui::Button::new(egui::RichText::new("取消").size(14.0))
                .fill(CARD_BG)
                .rounding(Rounding::same(8.0))
                .min_size(Vec2::new(ui.available_width(), 34.0));
            if ui.add(cancel).clicked() {
                if let Some(j) = &mut self.job {
                    j.cancel();
                    self.status = "正在取消…".into();
                }
            }

            ui.add_space(8.0);
            ui.add(
                egui::ProgressBar::new(self.progress)
                    .desired_width(ui.available_width())
                    .show_percentage(),
            );
            if !self.progress_msg.is_empty() {
                ui.add_space(2.0);
                hint(ui, &self.progress_msg);
            }
        }

        ui.add_space(8.0);
        if let Some(r) = &self.result {
            if ui
                .add_sized(
                    [ui.available_width(), 30.0],
                    egui::Button::new(egui::RichText::new("查看上一次结果").size(12.5)),
                )
                .clicked()
            {
                self.view = View::Result;
            }
            let _ = r;
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        egui::RichText::new("关于 · 检查升级")
                            .size(11.5)
                            .color(TEXT_DIM),
                    )
                    .frame(false),
                )
                .clicked()
            {
                self.about = true;
            }
        });
    }

    fn frame_preview(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rect: egui::Rect,
        resp: &egui::Response,
    ) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, Rounding::same(10.0), PREVIEW_BG);

        let (Some(_v), Some(tex)) = (&self.video, &self.tex) else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "把视频拖进左上角的虚线框，或点它选择文件\n\
                 画面滚动或摇拍的方向必须严格保持垂直或水平，\n\
                 倾角超出 ±2° 的素材难以拼成整齐的长图",
                egui::FontId::proportional(13.0),
                Color32::from_rgb(154, 160, 170),
            );
            if self.video.is_some() {
                ctx.request_repaint();
            }
            return;
        };
        let (iw, ih) = (self.shown_dims.0 as f32, self.shown_dims.1 as f32);
        if iw < 1.0 || ih < 1.0 {
            return;
        }

        // 整帧适应 = 100%；pzoom>1 时以 pcenter 为可见中心
        let fit = (rect.width() / iw).min(rect.height() / ih);
        if resp.hovered() {
            let sc = ctx.input(|i| i.raw_scroll_delta.y);
            if sc.abs() > 0.01 {
                self.pzoom = (self.pzoom * (1.0 + sc * 0.0025)).clamp(ZOOM_MIN, ZOOM_MAX);
            }
        }
        if resp.dragged_by(egui::PointerButton::Secondary) {
            let d = resp.drag_delta();
            self.pcenter -= d / (fit * self.pzoom).max(1e-3);
        }
        // 右键平移：egui 的 dragged 判定对副键不稳（实测右键拖拽进不来），
        // 这里直接用输入状态自己跟：右键在预览内按下 → 记 pan，松开 → 清。
        {
            let (rd, rel, delta) = ctx.input(|i| {
                (
                    i.pointer.secondary_pressed(),
                    i.pointer.secondary_released(),
                    i.pointer.delta(),
                )
            });
            if rd && resp.hovered() {
                self.pan = true;
            }
            if rel {
                self.pan = false;
            }
            if self.pan {
                self.pcenter -= delta / (fit * self.pzoom).max(1e-3);
            }
        }
        let s = fit * self.pzoom;
        let half = Vec2::new(
            rect.width() / (2.0 * s),
            rect.height() / (2.0 * s),
        );
        let c = Vec2::new(
            if iw <= half.x * 2.0 {
                iw * 0.5
            } else {
                self.pcenter.x.clamp(half.x, iw - half.x)
            },
            if ih <= half.y * 2.0 {
                ih * 0.5
            } else {
                self.pcenter.y.clamp(half.y, ih - half.y)
            },
        );
        self.pcenter = c;
        let view = egui::Rect::from_min_size(rect.center() - c * s, Vec2::new(iw * s, ih * s));
        painter.image(
            tex.id(),
            view,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        let to_screen = |p: Vec2| -> egui::Pos2 { view.min + p * s };
        let to_img = |p: egui::Pos2| -> Vec2 { (p - view.min) / s };

        if resp.hovered() {
            if let Some(pos) = resp.hover_pos() {
                let mode = hit_test(self.sel_rect(), &to_screen, pos);
                ctx.set_cursor_icon(cursor_for(mode));
            }
        }
        if resp.drag_started_by(egui::PointerButton::Primary) {
            if let Some(pos) = resp.interact_pointer_pos() {
                let mode = hit_test(self.sel_rect(), &to_screen, pos);
                self.drag = Some(mode);
                self.sel0 = self.sel_rect();
                self.anchor = to_img(pos);
                if mode == Hit::New {
                    self.sel = [self.anchor.x, self.anchor.y, self.anchor.x, self.anchor.y];
                }
            }
        }
        if resp.dragged_by(egui::PointerButton::Primary) {
            if let (Some(mode), Some(pos)) = (self.drag, resp.interact_pointer_pos()) {
                let cur = to_img(pos);
                let r = self.sel0;
                let mut nr = r;
                match mode {
                    Hit::New => {
                        self.sel = [
                            self.anchor.x.min(cur.x),
                            self.anchor.y.min(cur.y),
                            self.anchor.x.max(cur.x),
                            self.anchor.y.max(cur.y),
                        ];
                    }
                    Hit::Move => {
                        let dx = cur.x - self.anchor.x;
                        let dy = cur.y - self.anchor.y;
                        let (mut x0, mut y0, mut x1, mut y1) =
                            (r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy);
                        let w = x1 - x0;
                        let h = y1 - y0;
                        x0 = x0.clamp(0.0, (iw - w).max(0.0));
                        y0 = y0.clamp(0.0, (ih - h).max(0.0));
                        x1 = x0 + w;
                        y1 = y0 + h;
                        self.sel = [x0, y0, x1, y1];
                    }
                    _ => {
                        if matches!(mode, Hit::L | Hit::Tl | Hit::Bl) {
                            nr[0] = cur.x;
                        }
                        if matches!(mode, Hit::R | Hit::Tr | Hit::Br) {
                            nr[2] = cur.x;
                        }
                        if matches!(mode, Hit::T | Hit::Tl | Hit::Tr) {
                            nr[1] = cur.y;
                        }
                        if matches!(mode, Hit::B | Hit::Bl | Hit::Br) {
                            nr[3] = cur.y;
                        }
                        self.sel = [
                            nr[0].min(nr[2]),
                            nr[1].min(nr[3]),
                            nr[0].max(nr[2]),
                            nr[1].max(nr[3]),
                        ];
                    }
                }
            }
        }
        if resp.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag = None;
            let r = self.sel_rect();
            if r[2] - r[0] < 16.0 || r[3] - r[1] < 16.0 {
                self.sel = [0.0, 0.0, iw, ih];
            }
            let r = self.sel_rect();
            self.status = if self.is_full_sel() {
                format!(
                    "选区：整幅 {:.0}×{:.0}（仍会自动剔除固定元素）",
                    r[2] - r[0],
                    r[3] - r[1]
                )
            } else {
                format!(
                    "选区：{:.0}, {:.0} → {:.0}, {:.0}（{:.0}×{:.0}）",
                    r[0],
                    r[1],
                    r[2],
                    r[3],
                    r[2] - r[0],
                    r[3] - r[1]
                )
            };
        }

        // 框外压暗
        let sel = self.sel_rect();
        let wr = egui::Rect::from_min_max(
            to_screen(Vec2::new(sel[0], sel[1])),
            to_screen(Vec2::new(sel[2], sel[3])),
        );
        let dim = Color32::from_black_alpha(110);
        painter.rect_filled(
            egui::Rect::from_min_max(view.left_top(), egui::pos2(view.right(), wr.top())),
            Rounding::ZERO,
            dim,
        );
        painter.rect_filled(
            egui::Rect::from_min_max(egui::pos2(view.left(), wr.bottom()), view.right_bottom()),
            Rounding::ZERO,
            dim,
        );
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(view.left(), wr.top()),
                egui::pos2(wr.left(), wr.bottom()),
            ),
            Rounding::ZERO,
            dim,
        );
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(wr.right(), wr.top()),
                egui::pos2(view.right(), wr.bottom()),
            ),
            Rounding::ZERO,
            dim,
        );

        painter.rect_stroke(wr, Rounding::ZERO, Stroke::new(2.0, SEL_RED));
        for h in handle_points(wr).iter() {
            painter.rect_filled(
                egui::Rect::from_center_size(*h, Vec2::splat(9.0)),
                Rounding::ZERO,
                Color32::WHITE,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(*h, Vec2::splat(9.0)),
                Rounding::ZERO,
                Stroke::new(1.5, SEL_RED),
            );
        }

        // 提示文字可能压在很亮的画面上（白色界面截图），底衬一块半透明黑，保证可读
        let tip = "拖动预览框内边线以确定截取区域".to_string();
        let tip_pos = rect.left_top() + Vec2::new(14.0, 11.0);
        let galley = painter.layout_no_wrap(
            tip,
            egui::FontId::proportional(12.5),
            Color32::from_white_alpha(225),
        );
        painter.rect_filled(
            egui::Rect::from_min_size(
                tip_pos - Vec2::new(5.0, 4.0),
                galley.size() + Vec2::new(10.0, 8.0),
            ),
            Rounding::same(5.0),
            Color32::from_black_alpha(120),
        );
        painter.galley(tip_pos, galley, Color32::WHITE);
    }

    /// 预览窗下方的「缩小 / 百分比 / 放大」一行
    fn preview_zoom_bar(&mut self, ui: &mut egui::Ui) {
        let on = self.video.is_some();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui
                .add_enabled(
                    on,
                    egui::Button::new(egui::RichText::new("缩小").size(11.5)),
                )
                .on_hover_text("预览缩小一档（最小 50%）")
                .clicked()
            {
                self.pzoom = (self.pzoom / 1.25).clamp(ZOOM_MIN, ZOOM_MAX);
            }
            let pct = ui
                .add_enabled(
                    on,
                    egui::Button::new(
                        egui::RichText::new(format!("{:.0}%", self.pzoom * 100.0))
                            .size(11.5)
                            .color(TEXT),
                    )
                    .frame(false),
                )
                .on_hover_text("点击回到 100%（整帧适应）");
            if pct.clicked() {
                self.pzoom = 1.0;
                self.pcenter = Vec2::ZERO;
            }
            if ui
                .add_enabled(
                    on,
                    egui::Button::new(egui::RichText::new("放大").size(11.5)),
                )
                .on_hover_text("预览放大一档（最大 800%）")
                .clicked()
            {
                self.pzoom = (self.pzoom * 1.25).clamp(ZOOM_MIN, ZOOM_MAX);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new("滚轮缩放 · 右键拖动平移")
                        .size(11.0)
                        .color(TEXT_DIM),
                );
            });
        });
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            let (trect, tresp) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), 12.0),
                egui::Sense::click_and_drag(),
            );
            let p = ui.painter();
            p.rect_filled(trect, Rounding::same(6.0), TRACK_BG);
            if self.total > 0 {
                let t = self.total as f32;
                let x0 = trect.left() + trect.width() * (self.in_frame as f32 / t);
                let x1 = trect.left() + trect.width() * (self.out_frame as f32 / t);
                p.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x0, trect.top()),
                        egui::pos2(x1.max(x0 + 2.0), trect.bottom()),
                    ),
                    Rounding::same(6.0),
                    ACCENT,
                );
                let cx = trect.left() + trect.width() * (self.cur_frame as f32 / t);
                p.circle_filled(egui::pos2(cx, trect.center().y), 7.0, CARD_BG);
                p.circle_filled(egui::pos2(cx, trect.center().y), 4.5, ACCENT);
            }
            if tresp.dragged() || tresp.clicked() {
                if let Some(pos) = tresp.interact_pointer_pos() {
                    let r = ((pos.x - trect.left()) / trect.width()).clamp(0.0, 1.0);
                    self.cur_frame = (r * self.total as f32).round() as i32;
                    self.playing = false;
                }
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let one_sec = self.fps().round() as i32;
                if ui
                    .add_sized([60.0, 26.0], egui::Button::new(egui::RichText::new("−1 秒").size(12.0)))
                    .clicked()
                {
                    self.step_frames(-one_sec);
                }
                if ui
                    .add_sized([60.0, 26.0], egui::Button::new(egui::RichText::new("−1 帧").size(12.0)))
                    .clicked()
                {
                    self.step_frames(-1);
                }
                let playing = self.playing;
                let btn = egui::Button::new(
                    egui::RichText::new(if playing { "暂停" } else { "播放" })
                        .size(13.0)
                        .color(if playing { Color32::WHITE } else { ACCENT }),
                )
                .fill(if playing { ACCENT } else { CARD_BG })
                .rounding(Rounding::same(6.0))
                .min_size(Vec2::new(58.0, 26.0));
                if ui.add(btn).clicked() {
                    self.playing = !playing;
                    self.play_acc = 0.0;
                }
                if ui
                    .add_sized([60.0, 26.0], egui::Button::new(egui::RichText::new("+1 帧").size(12.0)))
                    .clicked()
                {
                    self.step_frames(1);
                }
                if ui
                    .add_sized([60.0, 26.0], egui::Button::new(egui::RichText::new("+1 秒").size(12.0)))
                    .clicked()
                {
                    self.step_frames(one_sec);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("当前 {}", self.cur_frame))
                            .size(11.0)
                            .color(TEXT_DIM),
                    );
                });
            });

            ui.add_space(6.0);
            let fps = self.fps();
            let span = (self.out_frame - self.in_frame) as f32 / fps;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    egui::RichText::new(format!("起点 {}", fmt_time(self.in_frame as f32 / fps)))
                        .size(11.5)
                        .color(TEXT),
                );
                ui.label(
                    egui::RichText::new(format!("终点 {}", fmt_time(self.out_frame as f32 / fps)))
                        .size(11.5)
                        .color(TEXT),
                );
                ui.label(
                    egui::RichText::new(format!("时长 {:.2} 秒", span))
                        .size(11.5)
                        .color(if span > 300.02 { DANGER } else { TEXT }),
                );
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui
                    .add(egui::Button::new(egui::RichText::new("设头帧 (F)").size(11.5)))
                    .clicked()
                {
                    self.in_frame = self.cur_frame;
                    if self.out_frame <= self.in_frame {
                        self.out_frame =
                            (self.in_frame + (300.0 * fps) as i32).min(self.total - 1);
                    }
                }
                if ui
                    .add(egui::Button::new(egui::RichText::new("设尾帧 (L)").size(11.5)))
                    .clicked()
                {
                    self.out_frame = self.cur_frame.max(self.in_frame + 1);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("共 {} 帧", self.total))
                            .size(11.5)
                            .color(TEXT_DIM),
                    );
                });
            });
        });
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        let mut open = self.about;
        egui::Window::new("关于 视频转长图")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(430.0)
            .max_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(410.0);
                ui.label(
                    egui::RichText::new(format!("Vid2Long v{}", env!("CARGO_PKG_VERSION")))
                        .size(15.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("把手机/电脑的滚动录屏、摇拍视频拼成一张长图")
                        .size(12.0)
                        .color(TEXT_DIM),
                );
                ui.add_space(8.0);
                ui.label(egui::RichText::new("作者：༺格桑仁青༻ & Old Newbie").size(12.0));
                // 落款：日期由构建期生成（build.rs 注入 V2L_BUILD_DATE），地点固定甘孜藏族自治州
                ui.label(
                    egui::RichText::new(format!("{}·甘孜藏族自治州", env!("V2L_BUILD_DATE")))
                        .size(12.0)
                        .color(TEXT_DIM),
                );
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("链接：").size(12.0));
                    if ui.link("gitee.com/oldnewbie/Vid2Long").clicked() {
                        updater::open_url(updater::GITEE_HOME);
                    }
                });
                // 第二行与上一行的链接左对齐（「链接：」三个汉字宽 ≈ 36 px）
                ui.horizontal(|ui| {
                    ui.add_space(36.0);
                    if ui.link(updater::GITHUB_SHOW).clicked() {
                        updater::open_url(updater::GITHUB_HOME_SHOW);
                    }
                });
                ui.add_space(10.0);

                // ── 在线升级
                let st = self.upd.state();
                // 辅助内容（更新说明 / 下载进度 / 失败对策）排在按钮行之上，
                // 这样「检查更新」那一行永远贴着窗口最下沿。
                match &st {
                    updater::State::Newer(_, _, notes, ..) if !notes.is_empty() => {
                        hint(ui, &format!("更新说明：{notes}"));
                    }
                    updater::State::Downloading(p) => {
                        ui.add(
                            egui::ProgressBar::new(*p)
                                .desired_width(380.0)
                                .show_percentage(),
                        );
                        hint(ui, "下载完成后可选择「立即安装并重启」");
                    }
                    updater::State::Failed(_) => {
                        if ui.button("打开主仓手动下载").clicked() {
                            updater::open_url(updater::GITEE_HOME);
                        }
                    }
                    _ => {}
                }
                ui.add_space(6.0);

                // 最下一行：按钮与状态文字同一行（文字过长时自动折行，不撑宽窗口）
                ui.horizontal_wrapped(|ui| {
                    let busy = matches!(
                        st,
                        updater::State::Checking | updater::State::Downloading(_)
                    );
                    if ui
                        .add_enabled(!busy, egui::Button::new("检查更新"))
                        .clicked()
                    {
                        self.upd.check();
                    }
                    if matches!(st, updater::State::Newer(..)) && ui.button("下载并安装").clicked() {
                        self.upd.download();
                    }
                    if matches!(st, updater::State::Downloaded(_))
                        && ui.button("立即安装并重启").clicked()
                    {
                        if let updater::State::Downloaded(p) = self.upd.state() {
                            match updater::install(&p) {
                                Ok(()) => {
                                    // 替换脚本会等本进程退出，这里直接走人
                                    std::process::exit(0);
                                }
                                Err(e) => {
                                    self.status = e;
                                }
                            }
                        }
                    }
                    if matches!(st, updater::State::Downloaded(_)) && ui.button("另存为…").clicked() {
                        if let updater::State::Downloaded(p) = self.upd.state() {
                            if let Some(dst) = dialog::save_exe("视频转长图-新版.exe") {
                                self.status = match updater::save_as(&p, &dst) {
                                    Ok(()) => format!("已另存到 {}", dst.display()),
                                    Err(e) => e,
                                };
                            }
                        }
                    }
                    if matches!(st, updater::State::Downloading(_))
                        && ui.button("取消下载").clicked()
                    {
                        self.upd.cancel_download();
                    }
                    let (txt, color) = self.upd.summary();
                    ui.label(egui::RichText::new(txt).size(11.5).color(color));
                });
            });
        self.about = open;
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 首帧拿到窗口外框与显示器尺寸后，把启动窗摆到所在显示器正中（v2.5：
        // 原来用系统默认位置，1024×660 的窗口在 1440p 上会压到任务栏）。
        if !self.placed {
            let mon = ctx.input(|i| i.viewport().monitor_size);
            let outer = ctx.input(|i| i.viewport().outer_rect);
            if let (Some(mon), Some(outer)) = (mon, outer) {
                let sz = outer.size();
                if mon.x > sz.x && mon.y > sz.y {
                    let pos = egui::pos2((mon.x - sz.x) * 0.5, (mon.y - sz.y) * 0.5);
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                    self.placed = true;
                }
            }
        }
        // 拖放（拼接中不许换视频：F-04，换了会跟正在跑的任务错配）
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(f) = dropped.into_iter().find(|f| f.path.is_some()) {
            if let Some(p) = f.path {
                if self.job.is_some() {
                    self.status = "正在拼接，等它跑完或先点「取消」再换视频".into();
                } else {
                    self.load_video(p);
                }
            }
        }

        self.pump_frames(ctx);
        self.tick_playback(ctx);
        self.poll_job(ctx);
        self.upd.poll();
        // 检查/下载在后台线程里跑，界面得自己持续重绘才能看到状态变化（否则会卡在「检查中…」）
        if matches!(
            self.upd.state(),
            updater::State::Checking | updater::State::Downloading(_)
        ) {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        match self.view {
            View::Main => self.main_view(ctx),
            View::Result => {
                let mut back = false;
                let mut restart = None;
                if let Some(r) = &mut self.result {
                    back = r.show(ctx, &mut self.fmt, &mut self.status);
                    restart = r.restart_at.take();
                }
                if let Some((f, d)) = restart {
                    self.view = View::Main;
                    self.force = Some((f, d));
                    self.start_job();
                } else if back {
                    self.view = View::Main;
                }
            }
        }
        if self.about {
            self.about_window(ctx);
        }
    }
}

/// 窗口图标：沿用 v1.0 的 icon.png（256×256）。exe 文件图标由 `build.rs` 用同一个
/// icon.ico 塞进资源段，两处一致，任务栏与资源管理器不会出现两套图标。
fn window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let bytes: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some(std::sync::Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    }))
}

fn main() -> eframe::Result<()> {
    // 清掉上次在线升级留下的 *.old-*.exe / *.new.exe（此时它们都不在运行，可以直接删）
    updater::cleanup_leftovers();
    let mut open = None;
    for a in std::env::args().skip(1) {
        if !a.starts_with('-') && std::path::Path::new(&a).exists() {
            open = Some(PathBuf::from(a));
            break;
        }
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1024.0, 660.0])
        .with_min_inner_size([980.0, 600.0])
        .with_title(format!("视频转长图 v{}", env!("CARGO_PKG_VERSION")));
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let opts = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        &format!("视频转长图 v{}", env!("CARGO_PKG_VERSION")),
        opts,
        Box::new(move |cc| Ok(Box::new(App::new(cc, open.clone())))),
    )
}


