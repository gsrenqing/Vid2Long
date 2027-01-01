//! 配色、字体、样式与公用小部件。
//!
//! 全部搬自 Gate 0 已验收的界面样机（`gate0ui`），只换了一处：
//! 字体从「读系统 simhei」改成「内嵌 Noto Sans SC 的 GB2312 子集」——
//! egui 没有系统字体回退，不内嵌的话中文全是豆腐块（Gate 0 有截图证据）。

pub use eframe::egui;
use egui::{Color32, CursorIcon, Margin, Rounding, Stroke, Vec2};

pub const PANEL_BG: Color32 = Color32::from_rgb(244, 245, 247);
pub const CARD_BG: Color32 = Color32::from_rgb(255, 255, 255);
pub const LINE: Color32 = Color32::from_rgb(226, 228, 232);
pub const TEXT: Color32 = Color32::from_rgb(38, 40, 44);
pub const TEXT_DIM: Color32 = Color32::from_rgb(120, 124, 132);
pub const TEXT_HINT: Color32 = Color32::from_rgb(150, 154, 162);
pub const ACCENT: Color32 = Color32::from_rgb(64, 110, 210);
pub const DANGER: Color32 = Color32::from_rgb(200, 74, 70);
pub const SEL_RED: Color32 = Color32::from_rgb(192, 57, 43);
pub const PREVIEW_BG: Color32 = Color32::from_rgb(43, 43, 43);
pub const TRACK_BG: Color32 = Color32::from_rgb(232, 234, 238);
pub const OK_GREEN: Color32 = Color32::from_rgb(60, 125, 74);
pub const WARN_ORANGE: Color32 = Color32::from_rgb(180, 120, 30);

/// Noto Sans SC 的 GB2312 常用字子集（含 ASCII / 标点 / 常用符号），约 2.3 MB。
/// 许可：SIL Open Font License 1.1（`assets/fonts/OFL.txt`）。
const CJK_FONT: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Regular.subset.ttf");

/// 只有 ༺ (U+0F3A) 与 ༻ (U+0F3B) 两个字形的极小字体（2.9 KB）。
///
/// 为什么要单独一份：GB2312 子集里没有藏文区（U+0F00–U+0FFF），egui 又不会自己去找
/// 系统字体，缺字就整块消失 —— 署名「༺格桑仁青༻」两边的「小翅膀」就是这么丢的。
/// 做法是把 Noto Serif Tibetan 裁到只剩这两个字形（SIL OFL 1.1，许可见
/// `assets/fonts/OFL-Tibetan.txt`），挂在回退链末尾，只有主字体没有的字才用到它。
const TIB_FONT: &[u8] = include_bytes!("../assets/fonts/TibetanWings.subset.ttf");

pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("cjk".to_owned(), egui::FontData::from_static(CJK_FONT));
    fonts
        .font_data
        .insert("tib".to_owned(), egui::FontData::from_static(TIB_FONT));
    if let Some(f) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        f.insert(0, "cjk".to_owned());
        // 回退链：cjk → egui 自带 → tib。顺序不能提前，否则拉丁字母会被藏文字体抢走。
        f.push("tib".to_owned());
    }
    if let Some(f) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        f.push("cjk".to_owned());
        f.push("tib".to_owned());
    }
    ctx.set_fonts(fonts);
}

pub fn setup_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::light();
    v.panel_fill = PANEL_BG;
    v.window_fill = CARD_BG;
    v.extreme_bg_color = CARD_BG;
    v.faint_bg_color = Color32::from_rgb(247, 248, 250);
    v.override_text_color = Some(TEXT);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.inactive.bg_fill = CARD_BG;
    v.widgets.inactive.weak_bg_fill = CARD_BG;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.inactive.rounding = Rounding::same(6.0);
    v.widgets.hovered.bg_fill = Color32::from_rgb(238, 241, 247);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(238, 241, 247);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(180, 195, 225));
    v.widgets.hovered.rounding = Rounding::same(6.0);
    v.widgets.active.bg_fill = Color32::from_rgb(228, 234, 246);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(228, 234, 246);
    v.widgets.active.rounding = Rounding::same(6.0);
    v.selection.bg_fill = ACCENT.linear_multiply(0.25);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.window_rounding = Rounding::same(10.0);
    v.window_stroke = Stroke::new(1.0, LINE);
    style.visuals = v;

    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = 26.0;

    use egui::{FontFamily::Proportional, FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(19.0, Proportional)),
        (TextStyle::Body, FontId::new(14.0, Proportional)),
        (TextStyle::Button, FontId::new(14.0, Proportional)),
        (TextStyle::Small, FontId::new(12.0, Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, egui::FontFamily::Monospace)),
    ]
    .into();
    ctx.set_style(style);
}

// ────────────────────────────────────────────────────────── 小部件

pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::none()
        .fill(CARD_BG)
        .rounding(Rounding::same(10.0))
        .stroke(Stroke::new(1.0, LINE))
        .inner_margin(Margin::same(10.0))
        .show(ui, add)
        .inner
}

pub fn group_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(text).size(13.0).color(TEXT).strong());
    ui.add_space(1.0);
}

pub fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(11.0).color(TEXT_DIM));
}

/// 左减右加步进器
pub fn stepper(ui: &mut egui::Ui, value: &mut i32, step: i32, width: f32) -> bool {
    let mut changed = false;
    egui::Frame::none()
        .fill(CARD_BG)
        .rounding(Rounding::same(6.0))
        .stroke(Stroke::new(1.0, LINE))
        .inner_margin(Margin::symmetric(3.0, 2.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("−").size(15.0))
                            .frame(false)
                            .min_size(Vec2::new(22.0, 22.0)),
                    )
                    .clicked()
                {
                    *value -= step;
                    changed = true;
                }
                ui.add_sized(
                    [width, 22.0],
                    egui::Label::new(egui::RichText::new(value.to_string()).size(13.0)),
                );
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("+").size(15.0))
                            .frame(false)
                            .min_size(Vec2::new(22.0, 22.0)),
                    )
                    .clicked()
                {
                    *value += step;
                    changed = true;
                }
            });
        });
    changed
}

pub fn dashed_drop_zone(ui: &mut egui::Ui, height: f32, line1: &str, line2: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), egui::Sense::click());
    let hot = resp.hovered();
    let p = ui.painter();
    p.rect_filled(
        rect,
        Rounding::same(10.0),
        if hot {
            Color32::from_rgb(234, 241, 254)
        } else {
            CARD_BG
        },
    );
    let pts = vec![
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    p.extend(egui::Shape::dashed_line(
        &pts,
        Stroke::new(2.0, if hot { ACCENT } else { Color32::from_rgb(201, 205, 212) }),
        7.0,
        5.0,
    ));
    p.text(
        rect.center() - Vec2::new(0.0, 12.0),
        egui::Align2::CENTER_CENTER,
        line1,
        egui::FontId::proportional(14.0),
        TEXT,
    );
    p.text(
        rect.center() + Vec2::new(0.0, 10.0),
        egui::Align2::CENTER_CENTER,
        line2,
        egui::FontId::proportional(11.0),
        TEXT_DIM,
    );
    resp
}

pub fn dashed(painter: &egui::Painter, r: egui::Rect, stroke: Stroke) {
    let pts = vec![
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    painter.extend(egui::Shape::dashed_line(&pts, stroke, 6.0, 4.0));
}

// ────────────────────────────────────────────────────────── 选区命中

#[derive(Clone, Copy, PartialEq)]
pub enum Hit {
    New,
    Move,
    L,
    R,
    T,
    B,
    Tl,
    Tr,
    Bl,
    Br,
}

pub fn handle_points(wr: egui::Rect) -> [egui::Pos2; 8] {
    let (x0, y0, x1, y1) = (wr.left(), wr.top(), wr.right(), wr.bottom());
    let (mx, my) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    [
        egui::pos2(x0, y0),
        egui::pos2(mx, y0),
        egui::pos2(x1, y0),
        egui::pos2(x0, my),
        egui::pos2(x1, my),
        egui::pos2(x0, y1),
        egui::pos2(mx, y1),
        egui::pos2(x1, y1),
    ]
}

pub fn hit_test(sel: [f32; 4], to_screen: &impl Fn(Vec2) -> egui::Pos2, pos: egui::Pos2) -> Hit {
    const HIT: f32 = 10.0;
    let wr = egui::Rect::from_min_max(
        to_screen(Vec2::new(sel[0], sel[1])),
        to_screen(Vec2::new(sel[2], sel[3])),
    );
    let p = handle_points(wr);
    let near = |q: egui::Pos2| (pos.x - q.x).abs() <= HIT && (pos.y - q.y).abs() <= HIT;
    if near(p[0]) {
        return Hit::Tl;
    }
    if near(p[2]) {
        return Hit::Tr;
    }
    if near(p[5]) {
        return Hit::Bl;
    }
    if near(p[7]) {
        return Hit::Br;
    }
    if near(p[1]) {
        return Hit::T;
    }
    if near(p[6]) {
        return Hit::B;
    }
    if near(p[3]) {
        return Hit::L;
    }
    if near(p[4]) {
        return Hit::R;
    }
    if wr.contains(pos) {
        return Hit::Move;
    }
    Hit::New
}

pub fn cursor_for(h: Hit) -> CursorIcon {
    match h {
        Hit::Tl | Hit::Br => CursorIcon::ResizeNwSe,
        Hit::Tr | Hit::Bl => CursorIcon::ResizeNeSw,
        Hit::T | Hit::B => CursorIcon::ResizeVertical,
        Hit::L | Hit::R => CursorIcon::ResizeHorizontal,
        Hit::Move => CursorIcon::Move,
        Hit::New => CursorIcon::Crosshair,
    }
}

pub fn fmt_time(sec: f32) -> String {
    let sec = sec.max(0.0);
    format!("{}:{:05.2}", (sec / 60.0) as i32, sec % 60.0)
}

/// 字节数转「12.3 MB」
pub fn fmt_size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}
