//! 临时诊断：把位移估计的各阶段拆开计时（dev 工具，不计入产品）。
use std::time::Instant;

use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::profile::{
    band_ncc_offset, box_down, ncc_2d, pixel_search_2d, profile_minima, row_profile,
};
use v2l_core::{GrayView, PixelFormat};
use v2l_media::FfmpegDecoder;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_default();
    let a: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let b: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(6);
    let cancel = CancelToken::new();
    let mut dec = FfmpegDecoder::open(&path, &cancel).expect("open");
    let fa = dec.read_frame(a, PixelFormat::Gray8, &cancel).expect("a");
    let fb = dec.read_frame(b, PixelFormat::Gray8, &cancel).expect("b");
    let (w, h) = (fa.width, fa.height);
    println!("frame {a}->{b}  {w}x{h}");
    let va = GrayView { data: &fa.data, w, h };
    let vb = GrayView { data: &fb.data, w, h };
    let act = v2l_core::row_activity(&fa.data, w, h);
    let weight: Vec<f32> = act.iter().map(|&x| (x / 40.0).clamp(0.2, 1.0)).collect();

    let n = 20u32;
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / n as f64;

    let mut t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(row_profile(&fa.data, w, h));
    }
    println!("row_profile      {:7.2} ms", ms(t.elapsed()));

    let pa = row_profile(&fa.data, w, h);
    let pb = row_profile(&fb.data, w, h);
    t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(profile_minima(&pa, &pb, Some(&weight), 400));
    }
    println!("profile_minima   {:7.2} ms", ms(t.elapsed()));

    t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(band_ncc_offset(&va, &vb, 400, Some(&weight)));
    }
    println!("band_ncc_offset  {:7.2} ms", ms(t.elapsed()));

    let sc = 6usize;
    t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(box_down(&fa.data, w, h, sc));
    }
    println!("box_down(sc=6)   {:7.2} ms", ms(t.elapsed()));

    let (sa, tw, th) = box_down(&fa.data, w, h, sc);
    let (sb, _, _) = box_down(&fb.data, w, h, sc);
    t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(pixel_search_2d(&sa, &sb, tw, th, 66, None));
    }
    println!("pixel_search_2d  {:7.2} ms  ({}x{})", ms(t.elapsed()), tw, th);

    t = Instant::now();
    for _ in 0..n * 6 {
        std::hint::black_box(ncc_2d(&fa.data, &fb.data, w, h, 12));
    }
    println!("ncc_2d x6        {:7.2} ms", ms(t.elapsed()));

    t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(v2l_core::blocks::block_offset(&va, &vb, 400, 2));
    }
    println!("block_offset     {:7.2} ms", ms(t.elapsed()));
}
