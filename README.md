# 视频转长图 · Vid2Long

把**垂直或水平滚动 / 滑动 / 摇拍 / 移拍**的录屏视频，自动截取拼接成一张完整长图。

适合长网页滚动录屏、长表单、聊天记录、Excel 长表、长篇小说页面，以及横卷画作（如《千里江山图》）的摇拍视频。

> 主仓：<https://gitee.com/oldnewbie/Vid2Long>（源码与成品都放这里）
> 镜像：<https://github.com/gsrenqing/Vid2Long>（手动补推，兼作升级清单兜底）
>
> 当前版本：**v2.6.8**（Rust 重写版，见 [rust/](rust/)）。v1.x 的 Python 版归档在 [src/](src/)，不再演进，但保留下来做内核行为对照——这次横纹排查就是拿 v1.2 的成图当基准才定到根因。

## 它能做什么

- **拖入即用**：把 mp4 / mov / mkv / avi 拖进窗口，框选有效区域（默认整幅），设头帧/尾帧，点「开始拼接」。
- **自动判方向**：纵向滚动、横向滑动，也可以让程序自己判断；横版长卷会自己选水平轴。
- **边缘固定元素**：贴边一直不动的状态栏、任务栏、地址栏、底部按钮条，判出来之后**不参与拼接**，在长图对应端**只保留一次**；留在选区里的按同规则处理。
- **画面内悬浮元素**（测试功能）：压在图上的播放按钮、Banner、悬浮球，不写入这些像素，改用同一内容行在前后帧里露出来的真像素补齐。
- **结果可校对**：结果窗里整图自适应窗口，可缩放、可拖动框选局部修正（抹除 / 剪切整段 / 撤销），可做接缝检查与偏移微调。
- **单文件绿色版**：一个 exe，不写注册表，不装运行库，配置只在 `%LOCALAPPDATA%\视频转长图`。

## 下载与升级

- 成品：**两个平台都能直接下** —— Gitee [Releases](https://gitee.com/oldnewbie/Vid2Long/releases) 与 GitHub [Releases](https://github.com/gsrenqing/Vid2Long/releases)，附件同名 `Vid2Long-<版本>.exe`，两边是同一个二进制（改一次名/重编一次，两端各传一次；成品不进 git 历史）。
- 程序内「关于 → 检查升级」读根目录的 [update.json](update.json)，Gitee 优先（国内直连快）、GitHub 兜底；两个都不通会明说「检查更新失败，请手动更新或稍后再试」并给出主仓地址。
- 导出图默认文件名带版本号（`<源文件名>_长图_v2.6.8.png`），便于倒查是哪个版本出的图；图内同时写元数据（PNG：iTXt + eXIf；JPEG：EXIF + COM）。

> 注意：Windows 资源管理器「属性 → 详细信息」**读不到 PNG 的任何文本元数据**（iTXt / eXIf / XMP 三种都试过，面板里只有分辨率），这不是没写进去。要看图内版本号请用 ExifTool 一类工具，或直接看文件名。

## 使用边界（v2.6.8）

| 项目 | 限制 | 说明 |
| --- | --- | --- |
| 运动方向 | 必须保持垂直或水平 | 偏移超过 90°、180° 倾角超过 ±2° 的，无法正常拼接 |
| 画面类型 | 优先文字、表单、网页 | 实拍影像的曝光/色温会变，能拼则拼，拼不好会明确告警 |
| 速度 | 不宜过快 | 单帧位移超过内容一半、或摇动/滚动速度突变时会告警 |
| 固定元素 | 需贴边且真的不动 | 半透明底条也可以，但要求与周边活动像素存在明显的亮度/色彩差异；纯色无边界的条按固定元素墨迹边缘裁切 |

门限目前是工程值，欢迎拿真实素材来试、来报。

## 源码

```
rust/                    当前版本（v2.x，Rust）
├── Cargo.toml           workspace（v2l-core / v2l-media / v2l-app）
├── .cargo/config.toml   target-dir 指到纯 ASCII 盘（原因见 rust/docs/DECISIONS.md D6）
├── crates/core          拼接内核：位移估计、固定元素判据、掩膜与回填、接缝、导出决策
├── crates/media         FFmpeg 解码/编码、导出（含图元数据写入）、探针 bin
├── crates/app           egui 界面、结果窗、在线升级
├── tools/               构建与取证小脚本（build.ps1 自动挑 ASCII 盘、找 MSYS2）
└── docs/                设计决策、Gate 0 报告、重写计划与验收依据

src/                      v1.x（Python + PySide6），仅作对照存档
dist/                     版本清单与说明文本
update.json               在线升级清单
```

### 构建 Rust 版

前置：Windows + MSYS2（MinGW-w64）、Rust 1.80+ 的 `x86_64-pc-windows-gnu` target、静态 FFmpeg（prefix 需位于纯 ASCII 路径，当前 `crates/media/build.rs` 里写的是 `D:/build/ffmpeg-install`，换机器自行改这一行）。

```powershell
# 把 MinGW 的 bin 前置进 PATH，否则链接会失败
$env:Path = "D:\tools\msys64\mingw64\bin;" + $env:Path
cd rust
cargo build --release -p v2l-app      # 中间产物走 .cargo/config.toml 指定的 ASCII 目录
cargo test  -p v2l-core               # 内核单测
```

`crates/media` 里的 `stitchprobe` 是取证用的命令行探针：

```powershell
cargo run --release -p v2l-media --bin stitchprobe -- <视频> --rect "x0,y0,x1,y1" --png out.png
```

### 跑 Python 版（v1.x）

```powershell
python src\launcher.py
```

依赖：Python 3.10+、PySide6、opencv-python、numpy、Pillow。

## 已知问题与踩过的坑

- **成图上的贯穿横纹**（v2.6.0–v2.6.7）：Rust 重写时把 v1.x「判出边缘固定条后再加 0.5% 余量」这道保险去掉了，膜与内容之间那条一像素宽的中性灰描边行被当成内容留在裁区，每段贴进去就成一条通宽灰线。v2.6.8 已按 v1.x 口径补回余量。诊断过程记在 `rust/docs/DECISIONS.md`。
- 极快的甩动（单帧位移 > 内容一半）会跳过若干帧，长图可能缺一小段，报告里会写明帧号。
- 等间距的虚线型界面元素（进度条刻度）在极端配色下可能残留一两行，可用结果窗的框选抹除补救。
- 实拍视频的自动曝光会让接缝偏色，暂不做色调补偿。
- 程序所在的目录若没有写权限（`C:\Program Files`、盘根），在线升级会先要求指定下载位置，再用管理员权限手动替换；拒绝 UAC 时不会弄丢已下载的文件。

## 作者

༺格桑仁青༻ & Old Newbie · 2025–2026 · 甘孜藏族自治州

## 许可

MIT，见 [LICENSE](LICENSE)。
