//! dev-only 探针：把两帧取出来，分别跑「整幅位移估计」和「小块投票」，
//! 打印每一块的投票明细。用来调周期宫格（桌面图标网格、商品格子）这类素材。
//!
//! 用法：
//!   blockprobe <视频> --a 12 --b 18 [--rect x0,y0,x1,y1] [--max-shift 400]

use std::path::PathBuf;

use v2l_core::blocks::block_offset_ext;
use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::profile::{estimate_shift, GrayView};
use v2l_core::types::{PixelFormat, Rect};
use v2l_media::FfmpegDecoder;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path: PathBuf = PathBuf::from(args.next().unwrap_or_else(|| {
        eprintln!("usage: blockprobe <video> --a N --b N [--rect x0,y0,x1,y1] [--max-shift N]");
        std::process::exit(2);
    }));
    let (mut fa, mut fb, mut rect, mut max_shift) = (0u32, 6u32, None::<Rect>, 400i32);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--a" => fa = args.next().unwrap_or_default().parse()?,
            "--b" => fb = args.next().unwrap_or_default().parse()?,
            "--max-shift" => max_shift = args.next().unwrap_or_default().parse()?,
            "--rect" => {
                let s = args.next().unwrap_or_default();
                let v: Vec<i32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if v.len() == 4 {
                    rect = Some(Rect::new(v[0], v[1], v[2], v[3]));
                }
            }
            _ => {}
        }
    }

    let cancel = CancelToken::new();
    let mut dec = FfmpegDecoder::open(&path, &cancel)?;
    let info = dec.info().clone();
    println!(
        "video  : {}x{}  fps={:.3}  frames={}",
        info.width,
        info.height,
        info.fps.as_f64(),
        info.frames
    );
    let r = rect.unwrap_or_else(|| Rect::new(0, 0, info.width as i32, info.height as i32));
    let get = |dec: &mut FfmpegDecoder, idx: u32| -> anyhow::Result<(Vec<u8>, usize, usize)> {
        let f = dec.read_frame(idx, PixelFormat::Gray8, &cancel)?;
        let f = f.crop(r);
        Ok((f.data, f.width, f.height))
    };
    let (da, wa, ha) = get(&mut dec, fa)?;
    let (db, wb, hb) = get(&mut dec, fb)?;
    println!("rect   : {},{} → {},{}  => {}x{}", r.x0, r.y0, r.x1, r.y1, wa, ha);

    let av = GrayView { data: &da, w: wa, h: ha };
    let bv = GrayView {
        data: &db,
        w: wb.min(wa),
        h: hb.min(ha),
    };

    let est = estimate_shift(&av, &bv, max_shift, None);
    println!(
        "estimate: s={:.2}  conf={:.3}  resid={:.2}  via_block={}",
        est.s, est.conf, est.resid, est.via_block
    );

    let mut log: Vec<String> = Vec::new();
    let verbose = block_offset_ext(&av, &bv, max_shift, 2, Some(&mut log));
    for l in &log {
        println!("  {l}");
    }
    match verbose {
        Some(v) => println!(
            "block   : shift={:.1}  agree={}  peak={:.3}",
            v.shift, v.agree, v.peak
        ),
        None => println!("block   : None（块数不足或不一致）"),
    }
    Ok(())
}
