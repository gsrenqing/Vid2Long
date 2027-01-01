// 静态 FFmpeg 链接：prefix 固定在纯 ASCII 路径（原因见 docs/DECISIONS.md D6）。
const FF_PREFIX: &str = "D:/build/ffmpeg-install";

fn main() {
    println!("cargo:rerun-if-changed=csrc/dec.c");
    println!("cargo:rerun-if-changed=build.rs");

    cc::Build::new()
        .file("csrc/dec.c")
        .include(format!("{FF_PREFIX}/include"))
        .flag_if_supported("-Wno-deprecated-declarations")
        .compile("v2dec");

    println!("cargo:rustc-link-search=native={FF_PREFIX}/lib");

    // 顺序：依赖者在前，被依赖者在后（静态库解析顺序敏感）
    for lib in ["avformat", "avcodec", "swscale", "swresample", "avutil"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }

    // MinGW 下静态 FFmpeg 需要的最小系统库集合
    for lib in ["mingwex", "m", "bcrypt", "user32", "advapi32", "ole32", "uuid"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
