//! dev-only 探针：打开一个真实视频，打印容器/解码器事实，读指定帧并落 PNG，
//! 或顺序扫若乾帧测速。目的是让 W1 的「真实视频端到端」可复现，不是产品代码。
//!
//! 用法：
//!   devprobe <视频> --info
//!   devprobe <视频> --frame 123 --png out.png [--bgr]
//!   devprobe <视频> --scan 120 [--from 0]
//!   devprobe <视频> --seek 200 --frame 205 --png a.png   （验 seek 精度）

use std::path::PathBuf;
use std::time::Instant;

use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::types::PixelFormat;
use v2l_media::FfmpegDecoder;

fn usage() -> ! {
    eprintln!(
        "usage: devprobe <video> [--info] [--frame N] [--from N] [--scan N] \
         [--png out.png] [--bgr] [--seek N]"
    );
    std::process::exit(2);
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path: PathBuf = match args.next() {
        Some(p) if !p.starts_with("--") => PathBuf::from(p),
        _ => usage(),
    };

    let mut show_info = false;
    let mut frame: Option<u32> = None;
    let mut from: u32 = 0;
    let mut scan: Option<u32> = None;
    let mut png: Option<PathBuf> = None;
    let mut format = PixelFormat::Gray8;
    let mut seek_to: Option<u32> = None;
    let mut cancel_at: Option<u32> = None;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--info" => show_info = true,
            "--frame" => frame = Some(args.next().unwrap_or_else(|| usage()).parse()?),
            "--from" => from = args.next().unwrap_or_else(|| usage()).parse()?,
            "--scan" => scan = Some(args.next().unwrap_or_else(|| usage()).parse()?),
            "--png" => png = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "--bgr" => format = PixelFormat::Bgr24,
            "--seek" => seek_to = Some(args.next().unwrap_or_else(|| usage()).parse()?),
            "--cancel-at" => cancel_at = Some(args.next().unwrap_or_else(|| usage()).parse()?),
            _ => usage(),
        }
    }

    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let mut dec = FfmpegDecoder::open(&path, &cancel)?;
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let info = dec.info().clone();

    println!("file      : {}", path.display());
    println!("open      : {open_ms:.1} ms   (avcodec {:x})", v2l_media::avcodec_version());
    println!(
        "size      : {}x{}  rotation={:?}  oriented={}x{}",
        info.width,
        info.height,
        info.rotation,
        info.oriented_size().0,
        info.oriented_size().1
    );
    println!(
        "fps       : {}/{} = {:.4}   frames={}{}   duration={:.3}s",
        info.fps.num,
        info.fps.den,
        info.fps.as_f64(),
        info.frames,
        if info.frames_estimated { "（估算）" } else { "" },
        info.duration_ms as f64 / 1000.0
    );
    println!(
        "codec     : {}   full_range={}",
        info.codec, info.full_range
    );
    if show_info && frame.is_none() && scan.is_none() {
        return Ok(());
    }

    if let Some(s) = seek_to {
        let t = Instant::now();
        let f = dec.read_frame(s, PixelFormat::Gray8, &cancel)?;
        println!(
            "seek {s} -> actual {} (skewed={}) in {:.1} ms",
            f.index,
            dec.last_was_skewed,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 顺序扫：模拟真实拼接里逐帧取行的访问模式
    if let Some(n) = scan {
        let t = Instant::now();
        let mut got = 0u32;
        let mut bytes = 0usize;
        for i in from..from + n {
            if let Some(c) = cancel_at {
                if got >= c {
                    cancel.cancel();
                }
            }
            match dec.read_frame(i, PixelFormat::Gray8, &cancel) {
                Ok(f) => {
                    got += 1;
                    bytes += f.data.len();
                }
                Err(e) => {
                    println!("stop at {i}: {e}");
                    break;
                }
            }
        }
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let per = if got > 0 { ms / got as f64 } else { 0.0 };
        println!(
            "scan      : {got} frames from {from} in {ms:.1} ms  ({per:.2} ms/frame, {:.0} fps, {:.1} MB)",
            if per > 0.0 { 1000.0 / per } else { 0.0 },
            bytes as f64 / 1048576.0
        );
    }

    if let Some(idx) = frame {
        let t = Instant::now();
        let f = dec.read_frame(idx, format, &cancel)?;
        println!(
            "frame {idx} : actual {}  {}x{} {:?}  {:.1} ms  skewed={}",
            f.index,
            f.width,
            f.height,
            f.format,
            t.elapsed().as_secs_f64() * 1000.0,
            dec.last_was_skewed
        );

        if let Some(out) = png {
            let img = match format {
                PixelFormat::Gray8 => image::GrayImage::from_raw(
                    f.width as u32,
                    f.height as u32,
                    f.data.clone(),
                )
                .map(image::DynamicImage::ImageLuma8),
                PixelFormat::Bgr24 => {
                    let mut rgb = f.data.clone();
                    for px in rgb.chunks_exact_mut(3) {
                        px.swap(0, 2);
                    }
                    image::RgbImage::from_raw(f.width as u32, f.height as u32, rgb)
                        .map(image::DynamicImage::ImageRgb8)
                }
            };
            match img {
                Some(im) => {
                    if let Some(dir) = out.parent() {
                        if !dir.as_os_str().is_empty() {
                            std::fs::create_dir_all(dir)?;
                        }
                    }
                    im.save(&out)?;
                    println!("png       : {} ({:.0} KB)", out.display(), file_kb(&out));
                }
                None => anyhow::bail!("构造图像失败（尺寸与数据长度不匹配）"),
            }
        }
    }

    Ok(())
}

fn file_kb(p: &PathBuf) -> f64 {
    std::fs::metadata(p).map(|m| m.len() as f64 / 1024.0).unwrap_or(0.0)
}
