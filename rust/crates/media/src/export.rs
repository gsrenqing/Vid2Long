//! 长图导出。
//!
//! 只能走 `image` crate：我们的静态 FFmpeg 没有编进 zlib（`CONFIG_ZLIB 0`），
//! 所以 FFmpeg 那条 PNG 编码器不存在；`image` 在 Gate 0 里已经验证能存 16 万行的图。
//!
//! 写盘规矩（计划 §5.3）：先写同目录临时名，成功后改名覆盖。
//! 直接往目标文件写的话，中途出错会留下半张图，而用户很可能已经把旧图删了。
//!
//! 成品图属性（v2.6.5 起）：PNG 写 iTXt、JPEG 写 COM 段，都带「英文名 + 版本号」，
//! 便于日后拿着一张图倒查它出自哪一版、哪个选区。

use std::path::{Path, PathBuf};

/// 程序英文名。Gitee / GitHub 仓库名、英文版名称、图属性里的软件标识都取这一个。
///
/// 为什么是 `Vid2Long`：直译「视频（video）→ 长图（long image）」，8 个字符，
/// 四平台（GitHub / Gitee / Google Play / App Store）查无同名项目或 APP。
pub const APP_EN: &str = "Vid2Long";

/// 版本号。跟着 workspace 走，不在各处手写。
pub const APP_VER: &str = env!("CARGO_PKG_VERSION");

/// 写进成品图属性的软件标识，形如 `Vid2Long 2.6.5`。
pub const SOFTWARE_ID: &str = concat!("Vid2Long ", env!("CARGO_PKG_VERSION"));

/// 把 RGB 交错缓冲存成 PNG。返回实际写入的字节数。
pub fn save_png(path: &Path, w: u32, h: u32, rgb: &[u8]) -> Result<u64, String> {
    save_png_meta(path, w, h, rgb, &[])
}

/// 存 PNG，并额外写入若干条 iTXt 文本属性（UTF-8，可含中文）。
/// `Software` 一条总是由本函数写入，调用方不必重复给。
pub fn save_png_meta(
    path: &Path,
    w: u32,
    h: u32,
    rgb: &[u8],
    extra: &[(&str, String)],
) -> Result<u64, String> {
    let need = w as usize * h as usize * 3;
    if rgb.len() != need {
        return Err(format!(
            "图像缓冲长度不对：{} 字节，应为 {w}×{h}×3 = {need}",
            rgb.len()
        ));
    }
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
        }
    }
    let tmp = tmp_name(path);
    {
        let img = image::RgbImage::from_raw(w, h, rgb.to_vec())
            .ok_or_else(|| "图像缓冲和尺寸不匹配".to_string())?;
        img.save_with_format(&tmp, image::ImageFormat::Png)
            .map_err(|e| format!("写图片失败：{e}"))?;
    }
    // 属性写不进去不该让整张图作废：提示一句，图照常给。
    if let Err(e) = png_insert_text(&tmp, extra) {
        eprintln!("[export] 写 PNG 属性失败（不影响成图）：{e}");
    }
    // Windows 上 rename 不会覆盖已存在的文件
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| format!("覆盖旧文件失败：{e}"))?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("改名失败：{e}"));
    }
    Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
}

fn tmp_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(format!(".tmp{}", std::process::id()));
    match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(name),
        _ => PathBuf::from(name),
    }
}

// ───────────────────────── PNG 文本属性（iTXt）+ EXIF ─────────────────────────

/// 在 IHDR 之后、第一个 IDAT 之前插入 iTXt 块与 eXIf 块。
///
/// 不用 `png` crate 的 Info 字段：那要重跑一遍编码器，等于把整张图（可能
/// 16 万行 × 1080 列）再压一遍；这里只在字节流里插几段文本，成图数据一字不动。
///
/// 为什么要两份：
/// - iTXt 是 PNG 标准文本块，ExifTool / 各类看图与同步工具都会读；
/// - eXIf 是 PNG 1.5 起的 EXIF 容器，手机相册、图片管理软件、多数第三方属性面板认它。
/// Windows 资源管理器的「属性 → 详细信息」**两者都不显示**（2027-01-01 实测：同一个
/// 带 iTXt + eXIf 的 PNG，面板里只有分辨率），所以它没法作为验收手段，这属于系统限制。
fn png_insert_text(path: &Path, extra: &[(&str, String)]) -> std::io::Result<()> {
    let data = std::fs::read(path)?;
    if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return Ok(());
    }
    // 走一遍 chunk 头，找到第一个 IDAT 的起点（长度字段的位置）。
    let mut pos = 8usize;
    let mut insert_at = None;
    while pos + 8 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let ty = &data[pos + 4..pos + 8];
        if ty == b"IDAT" {
            insert_at = Some(pos);
            break;
        }
        pos += 12 + len;
    }
    let Some(at) = insert_at else { return Ok(()) };

    let mut chunks: Vec<u8> = Vec::new();
    chunks.extend(itxt("Software", SOFTWARE_ID));
    for (k, v) in extra {
        chunks.extend(itxt(k, v));
    }
    chunks.extend(chunk(b"eXIf", &exif_tiff()));
    let mut out = Vec::with_capacity(data.len() + chunks.len());
    out.extend_from_slice(&data[..at]);
    out.extend_from_slice(&chunks);
    out.extend_from_slice(&data[at..]);
    std::fs::write(path, out)
}

fn chunk(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut ch: Vec<u8> = Vec::with_capacity(body.len() + 12);
    ch.extend_from_slice(&(body.len() as u32).to_be_bytes());
    ch.extend_from_slice(ty);
    ch.extend_from_slice(body);
    let mut crc_in: Vec<u8> = Vec::with_capacity(body.len() + 4);
    crc_in.extend_from_slice(ty);
    crc_in.extend_from_slice(body);
    ch.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    ch
}

/// 生成 eXIf 块里的 TIFF 数据（小端、只有 IFD0、ASCII 标签）。
///
/// 只放五个标签，够倒查用：图像说明、软件（带版本号）、作者、时间、版权。
/// 值一律放 IFD 之后的偏移区，避免「值 ≤4 字节要内联」的分支写错。
fn exif_tiff() -> Vec<u8> {
    let dt = exif_datetime();
    let tags: [(u16, String); 5] = [
        (0x010E, "Vid2Long - video to long image".to_string()),
        (0x0131, SOFTWARE_ID.to_string()),
        (0x013B, "༺格桑仁青༻ & Old Newbie".to_string()),
        (0x0132, dt),
        (0x8298, "(C) 2026 Gelsang Rinchen & Old Newbie".to_string()),
    ];
    // 中文按 UTF-8 写，ASCII-only 工具会显示成问号，但 ExifTool 读得对；
    // 这里宁可保留中文署名，也不为兼容牺牲信息。
    const TYPE_ASCII: u16 = 2;
    let base: u32 = (8 + 2 + tags.len() * 12 + 4) as u32;
    let mut entries: Vec<u8> = Vec::new();
    let mut blobs: Vec<u8> = Vec::new();
    for (tag, text) in tags.iter() {
        let mut raw = text.as_bytes().to_vec();
        raw.push(0);
        let off = base + blobs.len() as u32;
        entries.extend_from_slice(&tag.to_le_bytes());
        entries.extend_from_slice(&TYPE_ASCII.to_le_bytes());
        entries.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        entries.extend_from_slice(&off.to_le_bytes());
        blobs.extend_from_slice(&raw);
    }
    let mut out: Vec<u8> = Vec::with_capacity(base as usize + blobs.len());
    out.extend_from_slice(b"II\x2a\x00"); // 小端 + 42
    out.extend_from_slice(&8u32.to_le_bytes()); // IFD0 偏移
    out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    out.extend_from_slice(&entries);
    out.extend_from_slice(&0u32.to_le_bytes()); // 没有 IFD1
    out.extend_from_slice(&blobs);
    out
}

/// EXIF 的 DateTime 格式：`YYYY:MM:DD HH:MM:SS`，按东八区本地时间写（与导出注记一致）。
fn exif_datetime() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 8 * 3600;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}:{m:02}:{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// 儒略日天数 → (年, 月, 日)（Howard Hinnant 的 `civil_from_days`）
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn itxt(key: &str, text: &str) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::with_capacity(key.len() + text.len() + 5);
    body.extend_from_slice(key.as_bytes());
    body.push(0); // keyword 结束
    body.push(0); // compression flag：不压缩
    body.push(0); // compression method
    body.push(0); // language tag：空
    body.push(0); // translated keyword：空
    body.extend_from_slice(text.as_bytes());
    chunk(b"iTXt", &body)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    c ^ 0xFFFF_FFFF
}

// ───────────────────────────── JPEG ─────────────────────────────

/// 存成 JPEG（体积小，适合发群）。`quality` 1~100。
pub fn save_jpeg(path: &Path, w: u32, h: u32, rgb: &[u8], quality: u8) -> Result<u64, String> {
    save_jpeg_meta(path, w, h, rgb, quality, "")
}

/// 存 JPEG，并写入一条 COM 注释段。JPEG 的 COM 按惯例只放 ASCII，
/// 调用方传进来的 `note` 也应保持 ASCII（文件名里的中文不要塞这儿）。
pub fn save_jpeg_meta(
    path: &Path,
    w: u32,
    h: u32,
    rgb: &[u8],
    quality: u8,
    note: &str,
) -> Result<u64, String> {
    let need = w as usize * h as usize * 3;
    if rgb.len() != need {
        return Err(format!("图像缓冲长度不对：{} 应为 {need}", rgb.len()));
    }
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
        }
    }
    let tmp = tmp_name(path);
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("建临时文件失败：{e}"))?;
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, quality);
        enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8)
            .map_err(|e| format!("写图片失败：{e}"))?;
    }
    if let Err(e) = jpeg_insert_comment(&tmp, note) {
        eprintln!("[export] 写 JPEG 注释失败（不影响成图）：{e}");
    }
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| format!("覆盖旧文件失败：{e}"))?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("改名失败：{e}"));
    }
    Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
}

/// 在 SOI 之后插入 EXIF（APP1）与 COM（0xFFFE）段。
///
/// 与 PNG 侧同一套字段：APP1 里的 `Software` 就是资源管理器「属性 → 详细信息」
/// 里的「程序名称」，是最容易让用户看到版本号的一条路；COM 继续放一行注记。
fn jpeg_insert_comment(path: &Path, note: &str) -> std::io::Result<()> {
    let data = std::fs::read(path)?;
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return Ok(());
    }
    let mut text = String::from(SOFTWARE_ID);
    if !note.is_empty() {
        text.push_str(" | ");
        text.push_str(note);
    }
    // 段长度字段只有 16 位，含自身 2 字节；截断时别切断 UTF-8 字符。
    const CAP: usize = 0xFFF0;
    let mut cut = text.len().min(CAP);
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    let body = text.into_bytes();
    let mut seg: Vec<u8> = Vec::with_capacity(body.len() + 4);
    seg.push(0xFF);
    seg.push(0xFE);
    seg.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    seg.extend_from_slice(&body);

    // APP1(Exif)：FF E1 + 长度 + "Exif\0\0" + TIFF
    let tiff = exif_tiff();
    let app1_len = (2 + 6 + tiff.len()) as u16;
    let mut app1: Vec<u8> = Vec::with_capacity(app1_len as usize + 2);
    app1.push(0xFF);
    app1.push(0xE1);
    app1.extend_from_slice(&app1_len.to_be_bytes());
    app1.extend_from_slice(b"Exif\x00\x00");
    app1.extend_from_slice(&tiff);

    let mut out = Vec::with_capacity(data.len() + seg.len() + app1.len());
    out.extend_from_slice(&data[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&seg);
    out.extend_from_slice(&data[2..]);
    std::fs::write(path, out)
}
