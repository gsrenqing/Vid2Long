// 把 v1.0 的 icon.ico 编成 exe 资源，让资源管理器 / 任务栏 / 快捷方式显示同一个图标。
//
// 为什么走 windres 而不是 winres/embed-resource 这类 crate：本项目要能离线编译，
// 手写这一段只依赖 MinGW 自带的 windres（Gate 0 已经证明 GNU target 可用）。
// 注意：windres 对非 ASCII 路径不可靠（本工程目录就在 D:\AI编程工作文件\… 下），
// 所以 rc 与 ico 都先复制到 OUT_DIR（target 目录是纯 ASCII）再编译。

use std::path::PathBuf;
use std::process::Command;

fn find_windres() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("V2L_WINDRES") {
        cands.push(PathBuf::from(p));
    }
    cands.push(PathBuf::from(r"D:\tools\msys64\mingw64\bin\windres.exe"));
    // 同目录的 gcc 能编，windres 一般也在旁边
    if let Ok(p) = std::env::var("V2L_GCC") {
        if let Some(dir) = PathBuf::from(p).parent() {
            cands.push(dir.join("windres.exe"));
        }
    }
    for c in cands {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=V2L_WINDRES");
    println!("cargo:rerun-if-env-changed=V2L_GCC");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(windres) = find_windres() else {
        println!("cargo:warning=找不到 windres，exe 将没有自定义图标");
        return;
    };

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let _ = std::fs::create_dir_all(&out);
    let ico = out.join("v2l-icon.ico");
    let rc = out.join("v2l-icon.rc");
    let obj = out.join("v2l-icon.o");
    if std::fs::copy("assets/icon.ico", &ico).is_err() {
        println!("cargo:warning=assets/icon.ico 缺失，跳过图标");
        return;
    }
    // rc 里写绝对路径，windres 从 rc 文件所在目录不再解析相对路径。
    // 路径必须用正斜杠：windres 的 rc 词法会把 `\x` 当转义序列，反斜杠会报
    // "unrecognized escape sequence"。
    let ico_rc = ico.display().to_string().replace('\\', "/");

    // 版本资源：让 exe 右键属性里能看到英文名与版本号（v2.6.5 起）。
    // 这一段刻意全用 ASCII：windres 对 rc 里的中文要另外指定 code page，
    // 而资源管理器显示这些字段本来就用系统语言，不差这几个汉字。
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts: Vec<u32> = ver.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    while parts.len() < 4 {
        parts.push(0);
    }
    let v4 = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let rc_text = format!(
        r#"1 ICON "{ico_rc}"
1 VERSIONINFO
FILEVERSION {v4}
PRODUCTVERSION {v4}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Old Newbie"
      VALUE "FileDescription", "Vid2Long - video to long image"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "vid2long"
      VALUE "LegalCopyright", "(C) 2026 Gelsang Rinchen & Old Newbie"
      VALUE "OriginalFilename", "Vid2Long.exe"
      VALUE "ProductName", "Vid2Long"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    if std::fs::write(&rc, rc_text).is_err() {
        println!("cargo:warning=写 rc 失败，跳过图标");
        return;
    }

    // windres 内部要调 MSYS2 的 gcc 做预处理，只给 exe 绝对路径不够：
    // 必须带上 MSYSTEM 与 mingw64/usr 的 PATH，否则报 "preprocessing failed"。
    let bin = windres.parent().unwrap_or_else(|| std::path::Path::new("."));
    let usr_bin = bin.join("..").join("..").join("usr").join("bin");
    let mut path = std::ffi::OsString::new();
    path.push(bin);
    path.push(";");
    path.push(&usr_bin);
    if let Ok(p) = std::env::var("PATH") {
        path.push(";");
        path.push(p);
    }

    let st = Command::new(&windres)
        .env("MSYSTEM", "MINGW64")
        .env("PATH", &path)
        .args(["-O", "coff", "-i"])
        .arg(&rc)
        .arg("-o")
        .arg(&obj)
        .output();
    match st {
        Ok(o) if o.status.success() && obj.is_file() => {
            println!("cargo:rustc-link-arg={}", obj.display());
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            let first = err.lines().next().unwrap_or("").trim();
            println!("cargo:warning=windres 编图标失败（{first}），exe 将使用默认图标");
        }
        Err(e) => println!("cargo:warning=windres 起不来（{e}），exe 将使用默认图标"),
    }
}
