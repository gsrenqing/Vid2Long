//! dev-only：真实视频端到端出图 + 逐阶段计时。
//!
//! 用法：
//!   stitchprobe <video> [--in 秒] [--out 秒] [--rect x0,y0,x1,y1]
//!                      [--step n] [--max-shift px] [--conf f]
//!                      [--png out.png] [--bench]

use std::path::PathBuf;
use std::time::Instant;

use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::profile::{estimate_shift, row_activity, GrayView};
use v2l_core::stitch::{read_oriented, stitch};
use v2l_core::types::{Frame, PixelFormat, Rect, StitchOptions};
use v2l_media::FfmpegDecoder;

fn usage() -> ! {
    eprintln!(
        "usage: stitchprobe <video> [--in s] [--out s] [--rect x0,y0,x1,y1] [--step n] \
         [--max-shift px] [--conf f] [--png out.png] [--bench]"
    );
    std::process::exit(2);
}

fn parse_rect(s: &str) -> Option<Rect> {
    let v: Vec<i32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    if v.len() == 4 {
        Some(Rect::new(v[0], v[1], v[2], v[3]))
    } else {
        None
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = match args.next() {
        Some(p) if !p.starts_with("--") => PathBuf::from(p),
        _ => usage(),
    };
    let mut in_sec = 0.0f64;
    let mut out_sec = f64::MAX;
    let mut rect: Option<Rect> = None;
    let mut step = 3u32;
    let mut max_shift = 400i32;
    let mut conf = 0.55f32;
    let mut png: Option<PathBuf> = None;
    let mut bench = false;
    let mut no_overlay = false;
    let mut no_band = false;
    let mut verbose = false;
    let mut diag_frames: Option<String> = None;
    let mut axis = v2l_core::Axis::Auto;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--in" => in_sec = args.next().unwrap_or_else(|| usage()).parse()?,
            "--out" => out_sec = args.next().unwrap_or_else(|| usage()).parse()?,
            "--rect" => rect = parse_rect(&args.next().unwrap_or_else(|| usage())),
            "--step" => step = args.next().unwrap_or_else(|| usage()).parse()?,
            "--max-shift" => max_shift = args.next().unwrap_or_else(|| usage()).parse()?,
            "--conf" => conf = args.next().unwrap_or_else(|| usage()).parse()?,
            "--png" => png = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "--bench" => bench = true,
            "--no-overlay" => no_overlay = true,
            "--no-band" => no_band = true,
            "--verbose" => verbose = true,
            "--diag" => diag_frames = Some(args.next().unwrap_or_else(|| usage())),
            "--axis" => {
                let v = args.next().unwrap_or_else(|| usage());
                axis = match v.as_str() {
                    "h" => v2l_core::Axis::Horizontal,
                    "v" => v2l_core::Axis::Vertical,
                    _ => v2l_core::Axis::Auto,
                };
            }
            _ => usage(),
        }
    }

    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let mut dec = FfmpegDecoder::open(&path, &cancel)?;
    let info = dec.info().clone();
    let fps = if info.fps.as_f64() > 0.0 {
        info.fps.as_f64()
    } else {
        30.0
    };
    let total = info.frames.max(1);
    let in_frame = (in_sec * fps).round().max(0.0) as u32;
    let out_frame = if out_sec.is_finite() {
        ((out_sec * fps).round() as i64).clamp(0, total as i64 - 1) as u32
    } else {
        total - 1
    };

    println!(
        "file   : {} ({}x{}, fps {:.3}, {} 帧{})",
        path.display(),
        info.width,
        info.height,
        fps,
        info.frames,
        if info.frames_estimated { "（估算）" } else { "" }
    );
    println!(
        "window : 帧 {in_frame}..{out_frame}  ({:.2}s)  step={step} max_shift={max_shift} conf={conf}",
        (out_frame - in_frame) as f64 / fps
    );

    let opts = StitchOptions {
        rect: rect.unwrap_or(Rect::new(0, 0, 0, 0)),
        in_frame,
        out_frame,
        step,
        max_shift,
        conf_thr: conf,
        axis,
        auto_overlay: !no_overlay,
        auto_band: !no_band,
        ..Default::default()
    };

    if let Some(spec) = diag_frames {
        let v: Vec<u32> = spec.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if v.len() != 2 {
            usage();
        }
        diag_pair(&mut dec, opts.rect, v[0], v[1], opts.max_shift, &cancel)?;
        return Ok(());
    }

    if bench {
        bench_phases(&mut dec, &opts, &cancel, fps)?;
        return Ok(());
    }

    let t = Instant::now();
    let mut last_pct = -1.0f32;
    let out = {
        let mut cb = |v: f32, m: &str| {
            if v - last_pct >= 10.0 {
                last_pct = v;
                println!("  [{v:5.1}%] {m}");
            }
        };
        stitch(&mut dec, &opts, &cancel, Some(&mut cb))?
    };
    let ms = t.elapsed().as_secs_f64() * 1000.0;

    let accepted = out.steps.iter().filter(|s| s.accepted).count();
    let total_rows: u32 = out.steps.iter().map(|s| s.rows).sum();
    println!(
        "result : {}x{}  (steps {} / accepted {}, rows {})",
        out.canvas.width(),
        out.canvas.height(),
        out.steps.len(),
        accepted,
        total_rows
    );
    println!(
        "band   : 顶 {} / 底 {} 行被当作固定条裁掉",
        out.top_cut, out.bottom_cut
    );
    println!(
        "time   : {ms:.0} ms  ({:.1} ms/step)   open+总 {:.1} ms",
        ms / out.steps.len().max(1) as f64,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    println!("report : {:?}", out.report);
    if std::env::var("V2L_DEBUG_OVERLAY").is_ok() {
        eprintln!(
            "[probe] mask={:?}",
            out.mask.as_ref().map(|m| (m.w, m.h, m.mean()))
        );
    }

    if verbose {
        println!("step   frame     s      conf  rows  ok");
        for st in &out.steps {
            println!(
                "       {:6}  {:8.2}  {:5.2}  {:4}  {}",
                st.frame, st.s, st.conf, st.rows, if st.accepted { "Y" } else { "-" }
            );
        }
    }

    let mut s_list: Vec<String> = out
        .steps
        .iter()
        .filter(|s| s.accepted)
        .map(|s| format!("{:.1}", s.s))
        .collect();
    if s_list.len() > 40 {
        s_list.truncate(40);
        s_list.push("…".into());
    }
    println!("offsets: {}", s_list.join(" "));

    // 诊断：dump 来源账（段起始行/行数/源行/帧），用于横纹行号与接缝对照。
    if let Some(dump) = std::env::var("V2L_DUMP_PLAN").ok() {
        use std::io::Write;
        let mut f = std::fs::File::create(&dump)?;
        for sg in &out.plan {
            writeln!(f, "{},{},{},{}", sg.frame, sg.dst_row, sg.rows, sg.src_row0)?;
        }
        eprintln!("[probe] plan dumped -> {dump} ({} 段)", out.plan.len());
    }

    // 诊断：dump 灰度拼接画布（core 阶段），用来分层定位灰线在 core 还是彩色重放。
    if let Some(gpath) = std::env::var("V2L_DUMP_GRAY").ok() {
        let cw = out.canvas.width() as usize;
        let ch = out.canvas.height() as usize;
        let g = out.canvas.data();
        let mut rgb = vec![0u8; cw * ch * 3];
        for y in 0..ch {
            for x in 0..cw {
                let v = g[y * cw + x];
                let o = (y * cw + x) * 3;
                rgb[o] = v;
                rgb[o + 1] = v;
                rgb[o + 2] = v;
            }
        }
        v2l_media::save_png_meta(&PathBuf::from(&gpath), cw as u32, ch as u32, &rgb, &[])
            .map_err(|e| anyhow::anyhow!(e))?;
        eprintln!("[probe] gray dumped -> {gpath}");
    }

    if let Some(p) = png {
        if let Some(dir) = p.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)?;
            }
        }
        // 彩色成品：拼接用的是灰度，这里按来源账重放彩色帧
        let (rw, rh) = if out.rot == v2l_core::Rotation::None {
            (out.width, out.canvas.height())
        } else {
            (out.canvas.height(), out.canvas.width())
        };
        let mut last = -1i32;
        let mut cb = |v: f32| {
            let k = (v / 10.0) as i32;
            if k != last {
                last = k;
                eprint!("\r  [合成彩色 {v:5.1}%]");
            }
        };
        let raw = v2l_media::compose_bgr(
            &mut dec,
            &out.plan,
            out.rect,
            out.base,
            out.keep_bands.as_ref(),
            out.rot,
            rw,
            rh,
            out.mask.as_ref(),
            &cancel,
            &mut cb,
        )?;
        eprintln!();
        let (rgb, fw, fh) = if out.rot == v2l_core::Rotation::None {
            (raw, rw as usize, rh as usize)
        } else {
            let inv = match out.rot {
                v2l_core::Rotation::Cw90 => v2l_core::Rotation::Ccw90,
                v2l_core::Rotation::Ccw90 => v2l_core::Rotation::Cw90,
                v2l_core::Rotation::R180 => v2l_core::Rotation::R180,
                v2l_core::Rotation::None => v2l_core::Rotation::None,
            };
            let (v, w, h) = v2l_media::rotate_bgr(&raw, rw, rh, inv);
            (v, w as usize, h as usize)
        };
        // v2.3：横版被切掉的「源图 y 方向整条固定元素」在成品上/下端保留一次
        let (rgb, fw, fh) = match out.keep_bands.as_ref() {
            Some(kb) if kb.side_top > 0 || kb.side_bot > 0 => {
                v2l_media::add_side_strips(rgb, fw, fh, &mut dec, out.base, kb, &cancel)?
            }
            _ => (rgb, fw as usize, fh as usize),
        };
        // v2.6：竖版左右被切掉的固定列，在成品左/右端各保留一次
        let (rgb, fw, fh) = match out.keep_bands.as_ref() {
            Some(kb) if kb.side_l > 0 || kb.side_r > 0 => {
                v2l_media::add_side_cols(rgb, fw, fh, &mut dec, out.base, kb, &cancel)?
            }
            _ => (rgb, fw, fh),
        };
        // BGR → RGB
        let mut px = rgb;
        for c in px.chunks_exact_mut(3) {
            c.swap(0, 2);
        }
        // 走 save_png_meta：探针出的图也带「Vid2Long + 版本号」，和正式导出一致
        v2l_media::save_png_meta(
            &p,
            fw as u32,
            fh as u32,
            &px,
            &[("Comment", "stitchprobe 探针输出".to_string())],
        )
        .map_err(|e| anyhow::anyhow!(e))?;
        let kb = std::fs::metadata(&p).map(|m| m.len() as f64 / 1024.0).unwrap_or(0.0);
        println!("png    : {} ({}x{}, {kb:.0} KB)", p.display(), fw, fh);
    }
    Ok(())
}

/// 一对帧的暴力二维搜索 vs 估计器结果。用来分清「素材是分段滚动」和「估计器弱」。
fn diag_pair(
    dec: &mut FfmpegDecoder,
    rect: Rect,
    a: u32,
    b: u32,
    max_shift: i32,
    cancel: &CancelToken,
) -> anyhow::Result<()> {
    let fa = read_oriented(dec, a, PixelFormat::Gray8, cancel)?;
    let fb = read_oriented(dec, b, PixelFormat::Gray8, cancel)?;
    let r = if rect.is_empty() {
        Rect::full(fa.width as i32, fa.height as i32)
    } else {
        rect.clamp_to(fa.width as i32, fa.height as i32)
    };
    let ga = fa.crop(r);
    let gb = fb.crop(r);
    let (w, h) = (ga.width, ga.height);

    // 暴力：每 3 行 3 列抽样，s 在 [-max_shift, max_shift] 全搜
    let mut scored: Vec<(f64, i32)> = Vec::new();
    for s in -max_shift..=max_shift {
        let si = s as i64;
        if si.unsigned_abs() as usize >= h.saturating_sub(16) {
            continue;
        }
        let len = h - si.unsigned_abs() as usize;
        let (ra, rb) = if si >= 0 {
            (si as usize, 0usize)
        } else {
            (0usize, (-si) as usize)
        };
        let mut acc = 0f64;
        let mut cnt = 0u64;
        let mut y = 0;
        while y < len {
            let oa = (ra + y) * w;
            let ob = (rb + y) * w;
            let mut x = 0;
            while x < w {
                let d = ga.data[oa + x] as f64 - gb.data[ob + x] as f64;
                acc += d * d;
                cnt += 1;
                x += 3;
            }
            y += 3;
        }
        scored.push(((acc / cnt.max(1) as f64).sqrt(), s));
    }
    scored.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    println!("\n[[diag]] frames {a} vs {b}  roi {w}x{h}  (RMS 全搜，抽样 3x3)");
    for (e, s) in scored.iter().take(8) {
        println!("   brute s={s:5}  rms={e:7.2}");
    }

    let est = estimate_shift(
        &GrayView { data: &ga.data, w, h },
        &GrayView { data: &gb.data, w, h },
        max_shift,
        None,
    );
    println!("   estimator: s={:.2} conf={:.2} resid={:.2}", est.s, est.conf, est.resid);
    Ok(())
}

/// 分阶段计时：解码 / 位移估计 / 全流程，用于 W2 之后对比优化效果。
fn bench_phases(
    dec: &mut FfmpegDecoder,
    opts: &StitchOptions,
    cancel: &CancelToken,
    fps: f64,
) -> anyhow::Result<()> {
    let info = dec.info().clone();
    let _ = fps;
    let n = 60u32.min(opts.out_frame.saturating_sub(opts.in_frame).max(1));

    // 1) 纯解码
    let t = Instant::now();
    let mut bytes = 0usize;
    for i in opts.in_frame..opts.in_frame + n {
        let f = read_oriented(dec, i, PixelFormat::Gray8, cancel)?;
        bytes += f.data.len();
    }
    let dec_ms = t.elapsed().as_secs_f64() * 1000.0;

    // 2) 解码 + 裁剪 + 位移估计
    let t = Instant::now();
    let rect = if opts.rect.is_empty() {
        Rect::full(info.width as i32, info.height as i32)
    } else {
        opts.rect
    };
    let first = read_oriented(dec, opts.in_frame, PixelFormat::Gray8, cancel)?.crop(rect);
    let act = row_activity(&first.data, first.width, first.height);
    let wt: Vec<f32> = act.iter().map(|&a| (a / 6.0).clamp(0.25, 1.0)).collect();
    let mut est_sum = 0.0f64;
    let mut prev: Frame = first;
    for i in 1..n {
        let cur = read_oriented(dec, opts.in_frame + i, PixelFormat::Gray8, cancel)?.crop(rect);
        let te = Instant::now();
        let _ = estimate_shift(
            &GrayView { data: &prev.data, w: prev.width, h: prev.height },
            &GrayView { data: &cur.data, w: cur.width, h: cur.height },
            opts.max_shift,
            Some(&wt),
        );
        est_sum += te.elapsed().as_secs_f64() * 1000.0;
        prev = cur;
    }
    let est_ms = t.elapsed().as_secs_f64() * 1000.0;

    // 3) 全流程
    let t = Instant::now();
    let out = stitch(dec, opts, cancel, None)?;
    let full_ms = t.elapsed().as_secs_f64() * 1000.0;

    println!("\n[[bench]]  frames sampled = {n}");
    println!(
        "decode gray         : {dec_ms:8.1} ms  ({:.2} ms/frame, {:.0} fps, {:.0} MB 裸数据)",
        dec_ms / n as f64,
        n as f64 / (dec_ms / 1000.0),
        bytes as f64 / 1048576.0
    );
    println!(
        "decode+est (per pair): {est_ms:8.1} ms  ({:.2} ms/frame, 其中位移估计 {:.2} ms/对)",
        est_ms / n as f64,
        est_sum / (n - 1).max(1) as f64
    );
    println!(
        "full stitch         : {full_ms:8.1} ms  -> {}x{}  ({:.2} ms/step)",
        out.canvas.width(),
        out.canvas.height(),
        full_ms / out.steps.len().max(1) as f64
    );
    Ok(())
}
