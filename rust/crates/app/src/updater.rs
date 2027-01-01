//! 在线升级：检查 → 下载 → 替换。
//!
//! 规矩（D3/D16/D17）：
//! · 不做代码签名（自签名对普通用户没有鉴别意义，只会多一层警告）。
//! · 升级清单同时放 Gitee 与 GitHub：**Gitee 优先**（主仓在那边，GitHub 靠自动同步），
//!   Gitee 打不开才试 GitHub，两个都不通就明说「检查更新失败，请手动更新或稍后再试」
//!   并把主仓地址给用户（英文版则反过来，GitHub 优先）。
//! · 下载与替换前先看程序所在目录**能不能写**：`C:\Program Files`、盘根这类位置
//!   不能写，就弹提权请求（runas，UAC 由用户拍板）；用户拒绝或根本没法提权，
//!   再退回「另存到我指定位置 + 打开所在文件夹」，由他自己替换。
//!   绝不能只在界面上「预告」一句然后就失败（About Time v2.5 的教训）。
//! · 替换失败时旧版本必须还在：新版先落到 `.new.exe`，替换用 `move /y` 覆盖，
//!   搬不动就什么也不动。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::theme::{DANGER, OK_GREEN, TEXT_DIM, WARN_ORANGE};
use eframe::egui::Color32;

// 仓库名 v2.6.5 起与英文名对齐：Gitee 侧 video-to-long-image → Vid2Long。
//
// GitHub 账号不是 `oldnewbie`（那是 2014 年注册、0 仓库的空号），
// 实际镜像号是 `gsrenqing`（见 各种坑及避坑经验/13 号交接文档）。
// 2026-12-31 实测：`gsrenqing/video-to-long-image` 存在（main），
// `gsrenqing/Vid2Long` 还是 404 —— 即 GitHub 那边尚未改名。
// 所以清单按「新名优先、旧名兜底」排两条，改名前后都能检查到更新。
pub const GITEE_MANIFEST: &str =
    "https://gitee.com/oldnewbie/Vid2Long/raw/main/update.json";
pub const GITHUB_MANIFEST: &str =
    "https://raw.githubusercontent.com/gsrenqing/Vid2Long/main/update.json";
pub const GITHUB_MANIFEST_OLD: &str =
    "https://raw.githubusercontent.com/gsrenqing/video-to-long-image/main/update.json";
pub const GITEE_HOME: &str = "https://gitee.com/oldnewbie/Vid2Long";
pub const GITHUB_HOME: &str = "https://github.com/gsrenqing/Vid2Long";
/// 关于窗里显示、点击可打开的 GitHub 地址。
///
/// 2027-01-01：GitHub 侧仓库已由 `video-to-long-image` 改名为 `Vid2Long`，
/// 旧地址 301 重定向仍可用，所以这里直接显示新名（与 Gitee 侧一致）。
pub const GITHUB_SHOW: &str = "github.com/gsrenqing/Vid2Long";
pub const GITHUB_HOME_SHOW: &str = "https://github.com/gsrenqing/Vid2Long";

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    /// 已是最新
    Latest,
    /// 有新版本：版本号、下载地址、说明
    Newer(String, String, String),
    /// 下载中（0~1）
    Downloading(f32),
    /// 已下载到本地，等用户决定装还是另存
    Downloaded(PathBuf),
    /// 失败原因（要给用户看的话，不要技术堆栈）
    Failed(String),
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    tx: Option<Receiver<State>>,
    last_check: Option<Instant>,
    /// 下载线程的取消标志
    dl_cancel: Arc<AtomicBool>,
    /// 下载线程的百分比（0~1000），poll 时抄进 state
    dl_pct: Arc<AtomicU32>,
    dl_running: bool,
    /// 下载线程结束信号（下载完成/失败都从这里来，别用 state 反推）
    dl_rx: Option<Receiver<State>>,
}

impl Updater {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::Idle)),
            tx: None,
            last_check: None,
            dl_cancel: Arc::new(AtomicBool::new(false)),
            dl_pct: Arc::new(AtomicU32::new(0)),
            dl_running: false,
            dl_rx: None,
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().map(|g| g.clone()).unwrap_or(State::Idle)
    }

    pub fn check(&mut self) {
        if matches!(self.state(), State::Checking) || self.dl_running {
            return;
        }
        self.last_check = Some(Instant::now());
        *self.state.lock().unwrap() = State::Checking;
        let (tx, rx): (Sender<State>, Receiver<State>) = mpsc::channel();
        self.tx = Some(rx);
        let st = self.state.clone();
        std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let r = fetch_manifest();
                let s = match r {
                    Ok(m) => {
                        if version_gt(&m.version, CURRENT) {
                            State::Newer(m.version, m.url, m.notes)
                        } else {
                            State::Latest
                        }
                    }
                    Err(e) => State::Failed(e),
                };
                *st.lock().unwrap() = s.clone();
                let _ = tx.send(s);
            })
            .ok();
    }

    /// 开始下载（后台线程，带进度与取消）
    pub fn download(&mut self) {
        let State::Newer(ver, url, _) = self.state() else {
            return;
        };
        if self.dl_running {
            return;
        }
        let dest = exe_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("v2l-{ver}.new.exe"));
        self.dl_running = true;
        self.dl_cancel.store(false, Ordering::Relaxed);
        self.dl_pct.store(0, Ordering::Relaxed);
        *self.state.lock().unwrap() = State::Downloading(0.0);
        let st = self.state.clone();
        let pct = self.dl_pct.clone();
        let cancel = self.dl_cancel.clone();
        let (tx, rx): (Sender<State>, Receiver<State>) = mpsc::channel();
        self.dl_rx = Some(rx);
        std::thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                let r = http_download(&url, &dest, &pct, &cancel);
                let s = match r {
                    Ok(_) => State::Downloaded(dest.clone()),
                    Err(e) => State::Failed(e),
                };
                let _ = tx.send(s.clone());
                *st.lock().unwrap() = s;
            })
            .ok();
    }

    pub fn cancel_download(&mut self) {
        self.dl_cancel.store(true, Ordering::Relaxed);
    }

    pub fn poll(&mut self) {
        if let Some(rx) = &self.tx {
            if let Ok(s) = rx.try_recv() {
                *self.state.lock().unwrap() = s;
                self.tx = None;
            }
        }
        if let Some(rx) = &self.dl_rx {
            if let Ok(s) = rx.try_recv() {
                *self.state.lock().unwrap() = s;
                self.dl_rx = None;
                self.dl_running = false;
            } else if self.dl_running {
                let p = self.dl_pct.load(Ordering::Relaxed) as f32 / 1000.0;
                let mut g = self.state.lock().unwrap();
                if matches!(&*g, State::Downloading(_)) {
                    *g = State::Downloading(p.min(0.999));
                }
            }
        }
    }

    pub fn has_new(&self) -> bool {
        matches!(self.state(), State::Newer(..))
    }

    pub fn summary(&self) -> (String, Color32) {
        match self.state() {
            State::Idle => ("尚未检查".into(), TEXT_DIM),
            State::Checking => ("检查中…".into(), TEXT_DIM),
            State::Latest => (format!("已是最新 v{CURRENT}"), OK_GREEN),
            State::Newer(v, _, _) => (format!("发现新版本 v{v}"), WARN_ORANGE),
            State::Downloading(_) => ("下载中…".into(), TEXT_DIM),
            State::Downloaded(_) => ("下载完成".into(), OK_GREEN),
            State::Failed(e) => (e, DANGER),
        }
    }

    pub fn open_download(&self) {
        if let State::Newer(_, url, _) = self.state() {
            open_url(&url);
        }
    }

    /// 主仓地址（检查失败时给用户手工下载用）
    pub fn home_url(&self) -> &'static str {
        GITEE_HOME
    }
}

/// 装新版：
/// - 目录可写：正在运行的 exe 允许改名，于是「把自己改名成 *.old-<pid>.exe → 把新版放回原位 →
///   拉起新版 → 本进程退出」，全程在进程内完成，不经过 cmd，因此不受中文路径与代码页影响；
///   旧文件在下次启动时清掉。
/// - 目录不可写：用 PowerShell -EncodedCommand（UTF-16LE + base64）请求管理员权限执行同样的动作，
///   UAC 交给用户拍板；-EncodedCommand 天然没有编码问题。
pub fn install(new_exe: &Path) -> Result<(), String> {
    if !new_exe.exists() {
        return Err("下载的文件不见了".into());
    }
    let cur = std::env::current_exe().map_err(|e| format!("拿不到程序路径：{e}"))?;
    let cur_dir = cur.parent().ok_or("拿不到程序目录")?.to_path_buf();
    let pid = std::process::id();

    if dir_writable(&cur_dir) {
        let stem = cur
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "app".into());
        let backup = cur_dir.join(format!("{stem}.old-{pid}.exe"));
        let _ = std::fs::remove_file(&backup);
        // 运行中的 exe 允许改名（不允许删除），这是整条链路的支点
        std::fs::rename(&cur, &backup).map_err(|e| format!("旧程序改名失败：{e}"))?;
        if let Err(e) = std::fs::copy(new_exe, &cur) {
            let _ = std::fs::rename(&backup, &cur); // 回滚，别把用户的程序弄丢
            return Err(format!("写入新版失败（已回滚）：{e}"));
        }
        let _ = std::process::Command::new(&cur).spawn();
        return Ok(());
    }

    // 受保护目录：等本进程退出后复制覆盖，再启动新版
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue';\
         while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 300 }};\
         $i=0; while ($i -lt 60) {{ \
           try {{ Copy-Item -LiteralPath '{new}' -Destination '{cur}' -Force -ErrorAction Stop; break }} \
           catch {{ $i++; Start-Sleep -Seconds 1 }} }};\
         Start-Process -FilePath '{cur}';\
         Remove-Item -LiteralPath '{new}' -Force",
        pid = pid,
        new = q(new_exe),
        cur = q(&cur)
    );
    run_elevated_ps(&script).map_err(|e| {
        format!(
            "程序在受保护目录里，需要管理员权限才能替换（{e}）。\
             也可以「另存到我指定位置」后手动替换。"
        )
    })
}

/// 清掉上次升级留下的 *.old-<pid>.exe 与下载残留（程序启动时调用）
pub fn cleanup_leftovers() {
    let Ok(cur) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = cur.parent() else { return };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let self_name = cur.file_name().map(|s| s.to_string_lossy().to_string());
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let low = name.to_lowercase();
        let stale_old = low.contains(".old-") && low.ends_with(".exe");
        let stale_new = low.starts_with("v2l-") && low.ends_with(".new.exe");
        let stale_cmd = low.starts_with(".v2l-replace-") && low.ends_with(".cmd");
        if stale_old || stale_new || stale_cmd {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// 另存：把已下载的新版复制到用户选的路径，并打开所在文件夹
pub fn save_as(new_exe: &Path, dest: &Path) -> Result<(), String> {
    std::fs::copy(new_exe, dest).map_err(|e| format!("复制失败：{e}"))?;
    if let Some(d) = dest.parent() {
        reveal(d);
    }
    Ok(())
}

/// 以管理员权限（UAC）跑一段 PowerShell。
/// 脚本走 `-EncodedCommand`（UTF-16LE → base64），因此中文/空格/任意 Unicode 路径都不会被
/// 命令行编码毁掉——这是 cmd + .cmd 文件那套最容易踩的坑（chcp 65001 之后 move 中文路径会报
/// “找不到网络路径”，导致替换永远失败）。
#[cfg(windows)]
fn run_elevated_ps(script: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let w = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(std::iter::once(0)).collect() };

    // UTF-16LE 字节 → base64
    let mut bytes: Vec<u8> = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let b64 = base64_encode(&bytes);
    let args = format!("-NoProfile -WindowStyle Hidden -EncodedCommand {b64}");

    let op = w(OsStr::new("runas"));
    let file = w(OsStr::new("powershell.exe"));
    let a = w(OsStr::new(&args));
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            a.as_ptr(),
            std::ptr::null(),
            0, // SW_HIDE
        )
    };
    // ShellExecuteW 返回 > 32 才算成功；1223 = 用户在 UAC 上点了“否”
    if r as isize > 32 {
        Ok(())
    } else {
        Err(format!("提权未完成（代码 {}）", r as isize))
    }
}

#[cfg(windows)]
fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(not(windows))]
fn run_elevated_ps(_script: &str) -> Result<(), String> {
    Err("此平台不支持提权".into())
}

fn reveal(dir: &Path) {
    open_url(&dir.display().to_string());
}

pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let w = |s: &str| -> Vec<u16> {
            OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        let op = w("open");
        let u = w(url);
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                u.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
        }
    }
}

struct Manifest {
    version: String,
    url: String,
    notes: String,
}

/// 先 Gitee 再 GitHub，两个都失败就给一句人话 + 主仓地址
///
/// 本地自测：设环境变量 `V2L_UPDATE_MANIFEST=file:///D:/tmp/update.json`，
/// 清单里的 `url` 也写成 `file://...` 就能把「检查→下载→替换」整条链路在
/// 不联网、不发版的情况下跑通（只认 file://，不接受 http 明文）。
fn fetch_manifest() -> Result<Manifest, String> {
    let mut errs: Vec<String> = Vec::new();
    let mut urls: Vec<String> = Vec::new();
    if let Ok(m) = std::env::var("V2L_UPDATE_MANIFEST") {
        urls.push(m);
    }
    urls.push(GITEE_MANIFEST.to_string());
    urls.push(GITHUB_MANIFEST.to_string());
    urls.push(GITHUB_MANIFEST_OLD.to_string());
    for url in urls {
        let tag = if url.starts_with("file://") {
            "本地清单"
        } else if url.contains("gitee") {
            "Gitee"
        } else {
            "GitHub"
        };
        match fetch_text(&url) {
            Ok(body) => {
                if let Some(m) = parse_manifest(&body) {
                    return Ok(m);
                }
                errs.push(format!("{tag}：清单格式不对"));
            }
            Err(e) => errs.push(format!("{tag}：{e}")),
        }
    }
    Err(format!(
        "检查更新失败，请手动更新或稍后再试（{}）。主仓：{GITEE_HOME}　备用：{GITHUB_HOME}",
        errs.join("；")
    ))
}

/// file:// 直接读盘（本地自测），其余走 WinHTTP
fn fetch_text(url: &str) -> Result<String, String> {
    if let Some(p) = file_url_path(url) {
        return std::fs::read_to_string(&p).map_err(|e| format!("读本地清单失败：{e}"));
    }
    http_get(url)
}

fn file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let p = rest.trim_start_matches('/');
    Some(PathBuf::from(p))
}

/// 极简 JSON 取值：升级清单只有三个字符串字段，不值得为此引一个 JSON 库
fn parse_manifest(s: &str) -> Option<Manifest> {
    Some(Manifest {
        version: json_str(s, "version")?,
        url: json_str(s, "url")?,
        notes: json_str(s, "notes").unwrap_or_default(),
    })
}

fn json_str(s: &str, key: &str) -> Option<String> {
    let k = format!("\"{key}\"");
    let i = s.find(&k)? + k.len();
    let rest = &s[i..];
    let c = rest.find(':')? + 1;
    let rest = &rest[c..];
    let q = rest.find('"')? + 1;
    let rest = &rest[q..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 把 WinHTTP 的整数错误码翻成一句能看懂的话（附带原始码，方便用户反馈）
#[cfg(windows)]
fn err_hint(code: u32) -> String {
    let s = match code {
        12029 => "连不上服务器（网络或防火墙拦截）",
        12002 => "请求超时",
        12007 => "域名解析失败",
        12017 | 12030 => "连接被中断",
        12037 => "服务器证书有问题",
        12175 => "TLS 加密握手失败",
        _ => "网络错误",
    };
    format!("{} {}", s, code)
}

/// a > b ？
fn version_gt(a: &str, b: &str) -> bool {
    let pa: Vec<u32> = a
        .trim_start_matches('v')
        .split('.')
        .filter_map(|x| x.parse().ok())
        .collect();
    let pb: Vec<u32> = b
        .trim_start_matches('v')
        .split('.')
        .filter_map(|x| x.parse().ok())
        .collect();
    for i in 0..pa.len().max(pb.len()) {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

// ────────────────────────────────────────────────────────── WinHTTP

#[cfg(windows)]
struct WinHttp<'a> {
    request: *mut core::ffi::c_void,
    _session: *mut core::ffi::c_void,
    _connect: *mut core::ffi::c_void,
    _phantom: std::marker::PhantomData<&'a ()>,
}

/// 打开一个 GET 请求并把收响应之前的活全干完
#[cfg(windows)]
fn winhttp_get(url: &str, timeouts: [i32; 4]) -> Result<WinHttp<'static>, String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let rest = url.strip_prefix("https://").ok_or("只支持 https")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    unsafe {
        let session = WinHttpOpen(
            wide("v2l-updater").as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if session.is_null() {
            return Err("初始化网络失败".into());
        }
        // 超时必须放在建连接之前：排在 WinHttpConnect 之后的话，连不上的域名会用默认 60 秒卡住，
        // 用户看到的就是「检查中…」一直转（真实 404/断网场景都要靠这一步兜住）
        WinHttpSetTimeouts(session, timeouts[0], timeouts[1], timeouts[2], timeouts[3]);
        let connect = WinHttpConnect(session, wide(host).as_ptr(), 443, 0);
        if connect.is_null() {
            WinHttpCloseHandle(session);
            return Err("连不上服务器".into());
        }
        let request = WinHttpOpenRequest(
            connect,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err("建请求失败".into());
        }
        if WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0) == 0 {
            let e = windows_sys::Win32::Foundation::GetLastError();
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err(format!("请求没发出去（WinHTTP {}）", err_hint(e)));
        }
        if WinHttpReceiveResponse(request, std::ptr::null_mut()) == 0 {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err("没有响应".into());
        }
        let mut code = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut code as *mut u32 as *mut _,
            &mut len,
            std::ptr::null_mut(),
        );
        if code != 200 {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err(format!("服务器返回 {code}"));
        }
        Ok(WinHttp {
            request,
            _session: session,
            _connect: connect,
            _phantom: std::marker::PhantomData,
        })
    }
}

#[cfg(windows)]
impl Drop for WinHttp<'_> {
    fn drop(&mut self) {
        use windows_sys::Win32::Networking::WinHttp::WinHttpCloseHandle;
        unsafe {
            WinHttpCloseHandle(self.request);
            WinHttpCloseHandle(self._connect);
            WinHttpCloseHandle(self._session);
        }
    }
}

#[cfg(windows)]
fn http_get(url: &str) -> Result<String, String> {
    use windows_sys::Win32::Networking::WinHttp::WinHttpReadData;
    let h = winhttp_get(url, [8000, 8000, 8000, 8000])?;
    let mut body: Vec<u8> = Vec::new();
    unsafe {
        loop {
            let mut buf = [0u8; 8192];
            let mut n = 0u32;
            if WinHttpReadData(
                h.request,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut n,
            ) == 0
            {
                return Err("读取失败".into());
            }
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > 256 * 1024 {
                break;
            }
        }
    }
    String::from_utf8(body).map_err(|_| "清单不是 UTF-8".into())
}

/// 流式下载到文件：每 64KB 更新一次百分比，随时可取消
#[cfg(windows)]
fn http_download(
    url: &str,
    dest: &Path,
    pct: &AtomicU32,
    cancel: &AtomicBool,
) -> Result<u64, String> {
    use windows_sys::Win32::Networking::WinHttp::*;

    // 本地自测：file:// 直接复制，别的走 WinHTTP
    if let Some(src) = file_url_path(url) {
        let bytes = std::fs::read(&src).map_err(|e| format!("读本地升级包失败：{e}"))?;
        if bytes.len() < 1024 * 1024 {
            return Err("绿色包太小，可能不是程序".into());
        }
        if !bytes.starts_with(b"MZ") {
            return Err("不是 exe".into());
        }
        let tmp = dest.with_extension("part");
        std::fs::write(&tmp, &bytes).map_err(|e| format!("写盘失败：{e}"))?;
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        std::fs::rename(&tmp, dest).map_err(|e| format!("改名失败：{e}"))?;
        pct.store(1000, Ordering::Relaxed);
        return Ok(bytes.len() as u64);
    }

    let h = winhttp_get(url, [15000, 15000, 60000, 60000])?;

    // 总长度（拿不到就按未知处理，进度条当成不确定）
    let mut total: u64 = 0;
    unsafe {
        let mut len = 0u64;
        let mut sz = std::mem::size_of::<u64>() as u32;
        if WinHttpQueryHeaders(
            h.request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            std::ptr::null(),
            &mut len as *mut u64 as *mut _,
            &mut sz,
            std::ptr::null_mut(),
        ) != 0
        {
            total = len;
        }
    }

    let tmp = dest.with_extension("part");
    let mut out = std::fs::File::create(&tmp).map_err(|e| format!("建临时文件失败：{e}"))?;
    let mut got: u64 = 0;
    unsafe {
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(out);
                let _ = std::fs::remove_file(&tmp);
                return Err("已取消下载".into());
            }
            let mut buf = [0u8; 65536];
            let mut n = 0u32;
            if WinHttpReadData(
                h.request,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut n,
            ) == 0
            {
                drop(out);
                let _ = std::fs::remove_file(&tmp);
                return Err("下载中断".into());
            }
            if n == 0 {
                break;
            }
            use std::io::Write;
            out.write_all(&buf[..n as usize])
                .map_err(|e| format!("写盘失败：{e}"))?;
            got += n as u64;
            if got > 512 * 1024 * 1024 {
                drop(out);
                let _ = std::fs::remove_file(&tmp);
                return Err("文件太大，不像本程序".into());
            }
            if total > 0 {
                pct.store(((got * 1000 / total) as u32).min(1000), Ordering::Relaxed);
            }
        }
    }
    drop(out);

    // 安全闸：太小或不是 PE 就当下载失败（F-02）
    let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if size < 1024 * 1024 {
        let _ = std::fs::remove_file(&tmp);
        return Err("下载到的文件太小，可能不是程序".into());
    }
    {
        use std::io::Read;
        let mut f = std::fs::File::open(&tmp).map_err(|e| format!("回读失败：{e}"))?;
        let mut head = [0u8; 2];
        f.read_exact(&mut head).map_err(|e| format!("回读失败：{e}"))?;
        if &head != b"MZ" {
            let _ = std::fs::remove_file(&tmp);
            return Err("下载到的不是 exe".into());
        }
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("改名失败：{e}"))?;
    pct.store(1000, Ordering::Relaxed);
    Ok(size)
}

// ────────────────────────────────────────────────────────── 写入权限

/// 程序所在目录能不能写（用真实写一个临时文件来判断，别只查 ACL）
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".v2l-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 当前 exe 所在目录
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}
