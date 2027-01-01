//! 后台线程：视频帧服务 + 拼接任务。
//!
//! 两条都遵守同一条规矩：**界面线程绝不做重活**。解码一帧 1080p 要 15~40 ms，
//! 拼接更是几十秒，放界面线程里拖动会卡、点取消会没反应（v1.2 的 F-05 就是这么来的）。
//!
//! 取消标志放在每一步、每个回调里，线程发现取消立刻收尾并回事件，
//! 界面层另有超时兜底（见 `StitchJob::poll`）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use v2l_core::cancel::CancelToken;
use v2l_core::decode::VideoDecoder;
use v2l_core::stitch::{stitch, StitchError, StitchOutcome};
use v2l_core::types::{Axis, Rect, Rotation, StitchOptions, VideoInfo};
use v2l_media::{add_side_cols, add_side_strips, compose_bgr, rotate_bgr, CachedFrame, FfmpegDecoder, FrameCache};

// ────────────────────────────────────────────────────────── 视频帧服务

pub struct VideoWorker {
    tx: Sender<u32>,
    latest: Arc<Mutex<Option<(u32, Arc<CachedFrame>)>>>,
    info: VideoInfo,
    stop: CancelToken,
    /// 后台线程真正解到的帧数（用于判断「卡住」）
    served: Arc<AtomicU32>,
}

impl VideoWorker {
    pub fn open(path: &PathBuf) -> Result<Self, String> {
        let stop = CancelToken::new();
        // 先开一次只为拿元信息；解码器不是 Send，真正的解码器在线程里自己开
        let info = {
            let dec = FfmpegDecoder::open(path, &stop).map_err(|e| e.to_string())?;
            dec.info().clone()
        };
        let (tx, rx) = mpsc::channel::<u32>();
        let latest = Arc::new(Mutex::new(None));
        let stop2 = stop.clone();
        let latest2 = latest.clone();
        let served = Arc::new(AtomicU32::new(0));
        let served2 = served.clone();
        let path2 = path.clone();

        std::thread::Builder::new()
            .name("video-frames".into())
            .spawn(move || {
                let mut cache = match FfmpegDecoder::open(&path2, &stop2) {
                    Ok(d) => FrameCache::new(Box::new(d), 256),
                    Err(_) => return,
                };
                let mut req: Option<u32> = None;
                loop {
                    if stop2.is_cancelled() {
                        break;
                    }
                    if req.is_none() {
                        match rx.recv_timeout(Duration::from_millis(120)) {
                            Ok(i) => req = Some(i),
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        }
                    }
                    // 只解最新一次请求：拖动时中间那些帧没人要
                    while let Ok(i) = rx.try_recv() {
                        req = Some(i);
                    }
                    let Some(idx) = req.take() else { continue };
                    match cache.frame(idx, &stop2) {
                        Ok(f) => {
                            served2.fetch_add(1, Ordering::Relaxed);
                            if let Ok(mut g) = latest2.lock() {
                                *g = Some((idx, f));
                            }
                        }
                        Err(_) => {
                            // 单帧解不出来（坏帧/已取消）不致命，等下一次请求
                        }
                    }
                }
            })
            .map_err(|e| format!("起预览线程失败：{e}"))?;

        Ok(Self {
            tx,
            latest,
            info,
            stop,
            served,
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn request(&self, idx: u32) {
        let _ = self.tx.send(idx);
    }

    /// 取走「解码线程刚出的那一帧」（没有新帧就返回 None）
    pub fn take(&self) -> Option<(u32, Arc<CachedFrame>)> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }

    pub fn served(&self) -> u32 {
        self.served.load(Ordering::Relaxed)
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

// ────────────────────────────────────────────────────────── 拼接任务

pub struct JobParams {
    pub path: PathBuf,
    pub info: VideoInfo,
    pub opts: StitchOptions,
}

pub enum JobEvent {
    Done(Box<StitchOutcome>, ColorImage),
    Failed(String),
    Cancelled,
}

/// 彩色成品（宽、高、RGB 交错）
pub struct ColorImage {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

struct Shared {
    pct: f32,
    msg: String,
    event: Option<JobEvent>,
    finished_at: Option<Instant>,
}

pub struct StitchJob {
    shared: Arc<Mutex<Shared>>,
    cancel: CancelToken,
    pub started: Instant,
    /// 取消后等这么久还没收尾，就认为线程卡在 FFmpeg 里（已经通知了 interrupt）
    cancel_deadline: Option<Instant>,
    taken: bool,
}

impl StitchJob {
    pub fn spawn(p: JobParams) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            pct: 0.0,
            msg: "准备中…".into(),
            event: None,
            finished_at: None,
        }));
        let cancel = CancelToken::new();
        let s2 = shared.clone();
        let c2 = cancel.clone();
        let handle = std::thread::Builder::new()
            .name("stitch".into())
            .spawn(move || {
                let r = run(p, &s2, &c2);
                let mut g = match s2.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                g.pct = if matches!(r, JobEvent::Done(..)) { 100.0 } else { g.pct };
                g.finished_at = Some(Instant::now());
                g.event = Some(r);
            });
        // 线程起不来（系统句柄耗尽等）不能 panic 掉整个界面：写一条失败事件让 UI 照常报错
        if let Err(e) = handle {
            if let Ok(mut g) = shared.lock() {
                g.finished_at = Some(Instant::now());
                g.event = Some(JobEvent::Failed(format!(
                    "无法创建拼接线程（{e}），请关掉一些程序后重试"
                )));
            }
        }
        Self {
            shared,
            cancel,
            started: Instant::now(),
            cancel_deadline: None,
            taken: false,
        }
    }

    pub fn progress(&self) -> (f32, String) {
        match self.shared.lock() {
            Ok(g) => (g.pct, g.msg.clone()),
            Err(_) => (0.0, String::new()),
        }
    }

    /// 每帧调一次：有结果就取走（只会成功一次）
    pub fn poll(&mut self) -> Option<JobEvent> {
        let mut g = self.shared.lock().ok()?;
        if let Some(e) = g.event.take() {
            self.taken = true;
            return Some(e);
        }
        if let Some(d) = self.cancel_deadline {
            // 取消后 3 秒还没动静：FFmpeg 的 interrupt 已经发过了，直接弃线程
            if d.elapsed() > Duration::from_secs(3) {
                self.taken = true;
                g.finished_at = Some(Instant::now());
                return Some(JobEvent::Cancelled);
            }
        }
        None
    }

    pub fn cancel(&mut self) {
        if self.taken {
            return;
        }
        self.cancel.cancel();
        self.cancel_deadline = Some(Instant::now());
        if let Ok(mut g) = self.shared.lock() {
            g.msg = "正在取消…".into();
        }
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

fn run(p: JobParams, shared: &Arc<Mutex<Shared>>, cancel: &CancelToken) -> JobEvent {
    let set = |pct: f32, msg: &str| {
        if let Ok(mut g) = shared.lock() {
            g.pct = pct;
            g.msg = msg.to_string();
        }
    };
    let t0 = Instant::now();

    let mut dec = match FfmpegDecoder::open(&p.path, cancel) {
        Ok(d) => d,
        Err(e) => return JobEvent::Failed(format!("打开视频失败：{e}")),
    };

    // 拼接占 0~80%，彩色重放占 80~100%
    let mut cb = |pct: f32, msg: &str| set(pct * 0.8, msg);
    let out = match stitch(&mut dec, &p.opts, cancel, Some(&mut cb)) {
        Ok(o) => o,
        Err(StitchError::Cancelled) => return JobEvent::Cancelled,
        Err(e) => return JobEvent::Failed(e.to_string()),
    };
    if cancel.is_cancelled() {
        return JobEvent::Cancelled;
    }

    set(81.0, "重放彩色帧…");
    let (rw, rh) = if out.rot == Rotation::None {
        (out.width, out.canvas.height())
    } else {
        (out.canvas.height(), out.canvas.width())
    };
    let mut cb2 = |pct: f32| set(81.0 + pct * 0.19, "重放彩色帧…");
    let raw = match compose_bgr(
        &mut dec,
        &out.plan,
        out.rect,
        out.base,
        out.keep_bands.as_ref(),
        out.rot,
        rw,
        rh,
        out.mask.as_ref(),
        cancel,
        &mut cb2,
    ) {
        Ok(v) => v,
        Err(StitchError::Cancelled) => return JobEvent::Cancelled,
        Err(e) => return JobEvent::Failed(e.to_string()),
    };
    let (mut bgr, fw, fh) = if out.rot == Rotation::None {
        (raw, rw, rh)
    } else {
        set(99.0, "转回横版…");
        let inv = match out.rot {
            Rotation::Cw90 => Rotation::Ccw90,
            Rotation::Ccw90 => Rotation::Cw90,
            Rotation::R180 => Rotation::R180,
            Rotation::None => Rotation::None,
        };
        rotate_bgr(&raw, rw, rh, inv)
    };
    // v2.3：横版被切掉的「源图 y 方向整条固定元素」在成品上/下端保留一次
    let (mut bgr, fw, fh) = match out.keep_bands.as_ref() {
        Some(kb) if kb.side_top > 0 || kb.side_bot > 0 => {
            set(99.5, "贴回边缘固定元素…");
            match add_side_strips(bgr, fw as usize, fh as usize, &mut dec, out.base, kb, cancel) {
                Ok((v, w, h)) => (v, w as u32, h as u32),
                Err(e) => return JobEvent::Failed(e.to_string()),
            }
        }
        _ => (bgr, fw, fh),
    };
    // v2.6：竖版左右被切掉的固定列，在成品左/右端各保留一次（尾部像素延展）
    let (bgr, fw, fh) = match out.keep_bands.as_ref() {
        Some(kb) if kb.side_l > 0 || kb.side_r > 0 => {
            set(99.6, "贴回左右固定列…");
            match add_side_cols(bgr, fw as usize, fh as usize, &mut dec, out.base, kb, cancel) {
                Ok((v, w, h)) => (v, w as u32, h as u32),
                Err(e) => return JobEvent::Failed(e.to_string()),
            }
        }
        _ => (bgr, fw, fh),
    };
    // BGR → RGB
    let mut bgr = bgr;
    for c in bgr.chunks_exact_mut(3) {
        c.swap(0, 2);
    }

    let _ = t0;
    let img = ColorImage {
        w: fw,
        h: fh,
        rgb: bgr,
    };
    set(100.0, "完成");
    JobEvent::Done(Box::new(out), img)
}

/// 供界面显示的「方向 → 内核轴」
pub fn axis_of(dir: u8) -> Axis {
    match dir {
        1 => Axis::Vertical,
        2 => Axis::Horizontal,
        _ => Axis::Auto,
    }
}

/// 选区（图像坐标）→ 内核 `Rect`。整幅选择交给内核自己算（传空 rect）。
pub fn rect_of(sel: [f32; 4]) -> Rect {
    let x0 = sel[0].max(0.0).round() as i32;
    let y0 = sel[1].max(0.0).round() as i32;
    let x1 = sel[2].max(0.0).round() as i32;
    let y1 = sel[3].max(0.0).round() as i32;
    Rect::new(x0.min(x1), y0.min(y1), x1.max(x0 + 1), y1.max(y0 + 1))
}

/// 让编译器盯着 `Receiver` 别被误删（调试用）
#[allow(dead_code)]
fn _keep(_r: Receiver<u32>) {}
