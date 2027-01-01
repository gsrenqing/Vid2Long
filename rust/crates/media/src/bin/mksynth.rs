//! dev-only：生成一张「已知真值」的超长测试图，再交给 ffmpeg 做成匀速滚动视频，
//! 这样拼接结果的行数有解析解（`帧高 + 速度 × 时长`），可以把端到端误差量化出来。
//!
//! 用法：mksynth --png tall.png [--w 1080] [--h 20000]

use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: mksynth --png out.png [--w 1080] [--h 20000] [--seed 1]");
    std::process::exit(2);
}

struct Rng(u64);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        // xorshift64*，确定性
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (self.next_u32() % ((hi - lo).max(1) as u32)) as i32
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut png: Option<PathBuf> = None;
    let mut w: u32 = 1080;
    let mut h: u32 = 20_000;
    let mut seed: u64 = 1;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--png" => png = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "--w" => w = args.next().unwrap_or_else(|| usage()).parse()?,
            "--h" => h = args.next().unwrap_or_else(|| usage()).parse()?,
            "--seed" => seed = args.next().unwrap_or_else(|| usage()).parse()?,
            _ => usage(),
        }
    }
    let png = png.unwrap_or_else(|| usage());
    let (w, h) = (w as usize, h as usize);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

    let mut img = vec![246u8; w * h];

    // 左侧 8px 的「标尺」：每 16 行一个深色刻度，每 256 行一段粗刻度，
    // 长图里能直接数出行号，肉眼就能判断有没有重复/丢失。
    for y in 0..h {
        for x in 0..8 {
            img[y * w + x] = 30;
        }
        if y % 16 == 0 {
            for x in 0..8 {
                img[y * w + x] = 200;
            }
        }
        if y % 256 == 0 {
            for x in 8..40 {
                img[y * w + x] = 20;
            }
        }
    }

    // 每 72 行一张「卡片」：标题条 + 三行正文 + 一个缩略图块。
    // 各卡片的宽度、缩略图位置、正文条长度都由 rng 决定，相邻行不会自发重复，
    // 这样位移估计不存在周期性歧义。
    let mut y = 24usize;
    let mut idx = 0usize;
    while y + 64 < h {
        let x0 = 56;
        let cw = w - 56 - 24;
        // 卡片边框
        for x in x0..x0 + cw {
            img[y * w + x] = 214;
            img[(y + 62) * w + x] = 214;
        }
        for yy in y..y + 63 {
            img[yy * w + x0] = 214;
            img[yy * w + x0 + cw - 1] = 214;
        }
        // 标题条（宽度随卡片变化）
        let tw = rng.range(120, 420) as usize;
        for yy in y + 6..y + 18 {
            for x in x0 + 10..(x0 + 10 + tw).min(x0 + cw - 10) {
                img[yy * w + x] = rng.range(40, 90) as u8;
            }
        }
        // 正文三行
        for line in 0..3usize {
            let lw = rng.range(200, 700) as usize;
            let ly = y + 24 + line * 10;
            for yy in ly..ly + 5 {
                for x in x0 + 10..(x0 + 10 + lw).min(x0 + cw - 10) {
                    img[yy * w + x] = rng.range(120, 170) as u8;
                }
            }
        }
        // 右侧缩略图块（灰度渐变 + 噪声，靠它给 NCC 提供纹理）
        let th = 40usize;
        let tx = x0 + cw - 20 - 120;
        for yy in 0..th {
            for x in 0..120usize {
                let g = ((yy * 3 + x) % 200) as u8;
                let n = rng.range(0, 24) as u8;
                img[(y + 10 + yy) * w + tx + x] = g.saturating_add(n);
            }
        }
        // 每隔若干张卡片插一条整宽深色分隔，让时间轴更可读
        if idx % 7 == 6 {
            for yy in y + 64..(y + 68).min(h) {
                for x in 0..w {
                    img[yy * w + x] = 150;
                }
            }
            y += 4;
        }
        y += 76;
        idx += 1;
    }

    if let Some(dir) = png.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let im = image::GrayImage::from_raw(w as u32, h as u32, img)
        .ok_or_else(|| anyhow::anyhow!("构造图像失败"))?;
    im.save(&png)?;
    let kb = std::fs::metadata(&png).map(|m| m.len() as f64 / 1024.0).unwrap_or(0.0);
    println!("synth: {} ({}x{}, {kb:.0} KB, {idx} 张卡片)", png.display(), w, h);
    Ok(())
}
