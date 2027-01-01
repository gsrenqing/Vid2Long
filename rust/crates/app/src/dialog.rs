//! 原生文件对话框（Win32 公共对话框）。
//!
//! 不用第三方 crate：一是少一个依赖、少一份要跟进的 CVE；二是我们要的是
//! 「中文路径必须能用」，而 Win32 的宽字符对话框天然支持任意 Unicode。

#![cfg(windows)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BROWSEINFOW, BIF_EDITBOX, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};

const VIDEO_FILTER: &str =
    "视频文件\0*.mp4;*.mov;*.m4v;*.mkv;*.avi;*.wmv;*.flv;*.webm;*.ts;*.mpg;*.mpeg\0所有文件\0*.*\0\0";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> PathBuf {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    PathBuf::from(OsString::from_wide(&buf[..end]))
}

pub fn open_video() -> Option<PathBuf> {
    unsafe {
        let mut file = vec![0u16; 4096];
        let filter = wide(VIDEO_FILTER);
        let title = wide("选择要转换的视频");
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
        Some(from_wide(&file))
    }
}

/// 保存图片。`default_name` 只给文件名，目录由用户在对话框里选；
/// `init_dir` 给定时对话框从这里开始（默认视频所在目录）。
pub fn save_image(default_name: &str, png: bool, init_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    unsafe {
        let mut file = vec![0u16; 4096];
        for (i, c) in default_name.encode_utf16().enumerate() {
            if i + 1 < file.len() {
                file[i] = c;
            }
        }
        let dir = init_dir
            .filter(|d| d.is_dir())
            .map(|d| wide(&d.to_string_lossy()));
        let filter = wide(if png {
            "PNG 图片\0*.png\0所有文件\0*.*\0\0"
        } else {
            "JPEG 图片\0*.jpg;*.jpeg\0所有文件\0*.*\0\0"
        });
        let def = wide(if png { "png" } else { "jpg" });
        let title = wide("导出长图");
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrDefExt = def.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        if let Some(ref d) = dir {
            ofn.lpstrInitialDir = d.as_ptr();
        }
        ofn.Flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR;
        if GetSaveFileNameW(&mut ofn) == 0 {
            return None;
        }
        Some(from_wide(&file))
    }
}

/// 另存 exe（升级包受保护目录装不了时，让用户挑个地方放）
pub fn save_exe(default_name: &str) -> Option<PathBuf> {
    unsafe {
        let mut file = vec![0u16; 4096];
        for (i, c) in default_name.encode_utf16().enumerate() {
            if i + 1 < file.len() {
                file[i] = c;
            }
        }
        let filter = wide("程序文件\0*.exe\0所有文件\0*.*\0\0");
        let def = wide("exe");
        let title = wide("另存新版程序");
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrDefExt = def.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR;
        if GetSaveFileNameW(&mut ofn) == 0 {
            return None;
        }
        Some(from_wide(&file))
    }
}

pub fn pick_dir() -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let title = wide("选择输出目录");
        let mut disp = vec![0u16; 1024];
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.pszDisplayName = disp.as_mut_ptr();
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX;
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut path = vec![0u16; 4096];
        let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
        CoTaskMemFree(pidl as *const _);
        if ok == 0 {
            return None;
        }
        Some(from_wide(&path))
    }
}

/// 在资源管理器里定位文件（导出后给用户看结果）
pub fn reveal(path: &std::path::Path) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let op = wide("open");
    let arg = wide(&format!("/select,\"{}\"", path.display()));
    let file = wide("explorer.exe");
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            arg.as_ptr(),
            std::ptr::null(),
            1,
        );
    }
}
