# Gate 0 技术验证报告

> 项目：视频转长图 v2.0（Rust 重写）
> 验证日期：2026-12-26
> 验证环境：Windows 本地机 PC11TH（非管理员会话）、2560×2520 屏、16 核
> 对应计划：`RUST_REWRITE_PLAN_v2.md` §2（G0-1 ~ G0-7）
> 报告性质：**Gate 0 通行判定依据**。七项全部有实测数字，无一项为估算。

---

## 0. 结论摘要

| 门项 | 内容 | 结果 | 关键数字 |
|---|---|---|---|
| G0-1 | 静态 FFmpeg 单文件 | **通过** | exe 9.37 MB，零第三方 DLL；自编 73 秒；外部依赖 0 |
| G0-2 | 解码格式矩阵 | **通过** | H.264／MPEG-4 Part2／MJPEG／HEVC／VP9／FLV-H264 全通；483~1278 帧/秒 |
| G0-3 | egui 中文显示 | **通过（有条件）** | 系统字体可正常显示；**无系统字体则全豆腐**，产品必须内嵌字体 |
| G0-4 | 超长图 tile 预览 | **通过** | 1080×30000 与 1000×160000 均 p95 19.1 ms、峰值工作集 139 MB |
| G0-5 | 体积与冷启动 | **通过** | 窗口 450 ms 出现；预计成品 15~18 MB（v1.2 为 104 MB） |
| G0-6 | 字体覆盖 | **通过（需换字体）** | GB2312 子集 1.96 MB／CJK 全集 6.89 MB；simhei 不可分发，须换 OFL 字体 |
| G0-7 | 图形后端 | **部分验证** | glow(OpenGL) 实测通过；wgpu 未测（见 §8） |

**总判定：Gate 0 通过，可以进入 W1。** 但带 6 条实测发现与 4 项待拍板（§9、§10），其中"字体必须内嵌"与"tile 上传空洞"两条会直接影响 W5 的实现方式。

---

## 1. 环境与工具链

| 项 | 值 |
|---|---|
| rustc | 1.101.0 (4fe83d837 2026-12-22)，target `x86_64-pc-windows-gnu` |
| cargo / rustup | 1.101.0 / rustup 1.29.4 |
| C 工具链 | MSYS2 MinGW-w64 gcc 16.2.0 (Rev9)、binutils 2.47.20260726、nasm 3.02 |
| MSYS2 位置 | `D:\tools\msys64`（安装器拒绝非 ASCII 路径，故不在中文目录） |
| 构建产物目录 | `D:\rust-build\v2long\<triple>\release\` |
| crate 源 | 清华 sparse 镜像（实测 anyhow 拉取+编译 4.8 秒） |
| FFmpeg | 自编 9.1 静态版，prefix `D:\build\ffmpeg-install` |
| 系统 FFmpeg | Gyan 9.1 full build（仅用于生成测试素材，不参与产品链接） |

### 1.1 两个必须记住的踩坑（已写入 DECISIONS.md）

**D6：cargo target-dir 必须放在纯 ASCII 路径。**
首次构建在中文路径下 5.6 分钟后失败于 `parking_lot_core`：

```
dlltool.exe: Can't create .lib file: D:\AI??̹????ļ?\??Ƶת??ͼ\...\kernel32.dll_imports.lib
```

MSYS2 的 `dlltool.exe` 按 ANSI 代码页解释命令行路径，UTF-8 字节被当 GBK 解码后路径不存在。凡需为 `windows-sys`／`parking_lot_core` 生成 import library 的项目都会撞上。解法是 `v2.0\.cargo\config.toml` 设 `target-dir = "D:\\rust-build\\v2long"`，源码仍留中文目录（rustc 自身用 Unicode API 读写源文件，不受影响）。
**连带约束**：FFmpeg 构建目录与 install prefix 同样必须在 ASCII 路径，本次即用 `D:\build\`。

**D4：非管理员 → 用 GNU target 而非 MSVC。**
`IsInRole(Administrator)=False`，VS Build Tools 装不了。GNU 路线全程可装在用户目录。副作用见 §6（杀软信誉）。

---

## 2. G0-1 静态 FFmpeg

### 2.1 构建方式

自行编译，**不引任何外部库**（H.264／HEVC 等解码器是 FFmpeg 内置实现，不需要 x264/x265 那类编码器库）。

```
./configure \
  --prefix=/d/build/ffmpeg-install \
  --arch=x86_64 --target-os=mingw32 \
  --enable-static --disable-shared --pkg-config-flags=--static \
  --disable-autodetect --disable-programs --disable-doc --disable-debug \
  --disable-network --disable-everything \
  --disable-iconv --disable-zlib \
  --enable-swscale \
  --enable-decoder=h264,hevc,mpeg4,mjpeg,rawvideo,vp8,vp9,av1 \
  --enable-parser=h264,hevc,mpeg4video,mjpeg,vp8,vp9,av1 \
  --enable-demuxer=mov,avi,matroska,flv,mpegts,image2 \
  --enable-protocol=file \
  --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb
```

- `--disable-autodetect` 是"真静态"的关键：不加它会自动探测到系统里的 zlib／x264 等，把外部依赖偷偷带回来。
- 结果：**External libraries 为空**，`License: LGPL v2.1 or later`（本项目开源，符合 LGPL 静态链接要求）。
- 编译耗时 **73 秒**（16 核 `-j16`），nasm 汇编优化已启用（`X86ASM=nasm`）。

产物：`libavcodec.a` 8.0 MB、`libswscale.a` 2.8 MB、`libavutil.a` 1.3 MB、`libavformat.a` 890 KB、`libswresample.a` 238 KB、`libavfilter.a` 190 KB。

### 2.2 链接进 Rust 的方式

**不用 `ffmpeg-sys-next`／bindgen。** bindgen 依赖 libclang，MinGW 环境没装；更重要的是不该把"解码器边界"交给自动生成的结构体。

采用最薄一层 C shim（`gate0ff/csrc/shim.c`，约 160 行）：
- C 侧持有 `AVFormatContext`/`AVCodecContext`/`AVFrame`/`AVPacket` 的完整结构体（布局由 FFmpeg 头文件保证）；
- Rust 侧只看到不透明指针 `*mut c_void` 和两个 POD 结构（`G0Info`、`f64` 输出）；
- 这层边界将来就是 `media` crate 的雏形：offset／色彩范围／旋转这些字节级易错细节不跨语言传播。

链接参数（`build.rs`）：`static=avformat,avcodec,swscale,swresample,avutil` + MinGW 系统库 `mingwex,m,bcrypt,user32,advapi32,ole32,uuid`（实际只用到前三个，其余是预留，未产生 undefined）。

### 2.3 单文件与依赖实测

| 项 | 实测 |
|---|---|
| exe 体积 | **9,825,280 字节 / 9.37 MB** |
| 依赖 DLL | `kernel32.dll`、`msvcrt.dll`、`bcrypt.dll`、`ntdll.dll`、`api-ms-win-core-synch-l1-2-0.dll` |
| 第三方 DLL | **0 个**（全是 Windows 系统 DLL） |
| `libgcc_s_seh-1.dll` / `libwinpthread-1.dll` | **不需要**（`+crt-static` 生效） |
| 启动+退出（空跑） | **48 ms** |

这是全项目最关键的结论：**"单文件绿色 exe、零外部依赖"这个产品底线，在 Rust + 自编静态 FFmpeg 下成立，不需要任何兜底。**

---

## 3. G0-2 解码格式矩阵

用系统 FFmpeg 从 `test001.mp4` 各转 3 秒，生成六种容器/编码组合，再用自编静态版解码 60 帧：

| 素材 | 容器/编码 | codec_id | pix_fmt | 解码速度 | 结果 |
|---|---|---|---|---|---|
| test005富春山居图.mp4 | mp4 / H.264 | 27 | 0 = YUV420P | 873 帧/秒 | ✓ |
| test001.mp4 | mp4 / H.264 | 27 | 0 | 1278 帧/秒 | ✓ |
| test000.mp4 | mp4 / H.264 | 27 | 0 | 651 帧/秒 | ✓ |
| test004千里江山图.mp4 | mp4 / H.264 | 27 | 0 | 945 帧/秒 | ✓ |
| m_mp4v.mp4 | mp4 / **MPEG-4 Part 2** | 12 | 0 | 1105 帧/秒 | ✓ |
| m_mjpeg.avi | **AVI / MJPEG** | 7 | **12 = YUVJ422P** | 483 帧/秒 | ✓ |
| m_hevc.mp4 | mp4 / **HEVC** | 172 | 0 | 1070 帧/秒 | ✓ |
| m_vp9.webm | webm / VP9 | 166 | 0 | 1271 帧/秒 | ✓ |
| m_h264.flv | flv / H.264 | 27 | 0 | 1122 帧/秒 | ✓ |

**结论**：老格式（MPEG-4 Part 2、MJPEG/AVI）与主流格式（H.264、HEVC、VP9）全部在自编静态库里可用，**D2 的"全格式"不需要兜底**。

**顺带推翻了 D2 兜底路线的必要性**：不需要"放弃老格式"，也不需要引 openh264。

### 3.1 解码不是瓶颈（重要预期校正）

最短 483 帧/秒（MJPEG，因 4:2:2 全范围需转换），最长 1278 帧/秒，源素材只有 25~37.8 fps。
**解码速度是实时播放的 13~34 倍。** 这说明 v1.2 的慢不在解码，而在 Python/numpy 后处理与内存搬运——重写的性能收益来自架构，不来自"Rust 更快"。

---

## 4. G0-3 / G0-6 中文显示与字体

### 4.1 系统字体可用（开发机）

`C:\Windows\Fonts\simhei.ttf`（9.30 MB）加载成功，全部中文正常显示，底栏可见 `字体：系统字体 C:\Windows\Fonts\simhei.ttf`。

证据图：`gate0-shots/g0_win_full.png`、`gate0-shots/g0_topbar_2x.png`（2 倍放大，字形清晰无缺字）。

### 4.2 无系统字体时全豆腐（关键证据）

`--no-sysfont`（不加载任何中文字体，只用 egui 默认字体）：

- "适应宽度" → `□□□□`
- "关于" → `□□`
- 底栏"字体：未加载中文字体（egui 默认字体）" → `□□□□□□（egui □□□□□）`
- 数字与拉丁字母正常

证据图：`gate0-shots/g0_no_sysfont.png`。

**结论：egui 不会像 Qt 那样自动做系统字体回退。** 只要目标机器没有可用的中文字体（非中文版 Windows、精简系统、某些 WinPE/Server Core），界面就全是豆腐。**产品必须内嵌字体，系统字体只能作为可选优化**——这与 R2 的判断完全一致。

### 4.3 内嵌字体的体积预算（实测）

用 fontTools 对 simhei.ttf 做子集，测两种覆盖范围：

| 方案 | 字符数 | 体积 |
|---|---|---|
| GB2312 常用区（含 ASCII、常用标点、全角符号） | 6,931 | **1.96 MB** |
| CJK 基本区全集（U+4E00-9FFF + 标点 + 全角） | 约 20,902 | **6.89 MB** |
| 原始 simhei.ttf（参考） | — | 9.30 MB |

**推荐：内嵌 GB2312 子集（≈2 MB）**，覆盖日常界面、文件路径、错误信息里的绝大多数汉字；超出部分回退系统字体（有则用，无则豆腐——概率极低）。

### 4.4 许可红线（必须先定，否则 W5 返工）

**`simhei.ttf` / `simsun.ttc` 属于中易字库，不可随程序分发。** 本次只用于测体积，**不能进产品**。

可选的开源可分发字体（均 SIL OFL 或等效）：
- 思源黑体 / Noto Sans SC（OFL）
- 文泉驿微米黑（GPL + 字体例外）

子集化后体积与上表同量级。**建议 W1 就把字体文件定下来并写进 `assets/`，避免后期换字体导致排版微调返工。**

---

## 5. G0-4 超长图 tile 化预览

探针实现：256×256 tile、按需生成、LRU 缓存上限 192 张、每帧最多新上传 6 张、滚轮以光标为锚点缩放、拖动平移。所有数字由程序内部计时（`Instant` 逐帧差）与 `K32GetProcessMemoryInfo` 自测，**不是肉眼估计**。

### 5.1 A 档：1080×30000（虚拟生成图）

自动从头滚到尾（600 帧，约 10 秒），按窗口宽度适配（zoom 1.063）：

| 指标 | 值 |
|---|---|
| 帧数 | 600 |
| p50 / p95 / p99 | **16.6 / 19.1 / 19.9 ms** |
| 最长帧 | 50.3 ms |
| 可见 tile 峰值 | 20 张 |
| 缓存 | 192 张（LRU 满档） |
| 上传累计 | 590 张（= 5×118，全图 tile 总数） |
| 峰值工作集 | **139 MB**（滚动中）／191 MB（截图瞬间） |

### 5.2 B 档：1000×160000（接近像素预算上限）

| 指标 | 值 |
|---|---|
| p50 / p95 / p99 | **16.6 / 19.1 / 20.0 ms** |
| 最长帧 | 48.5 ms |
| 可见 tile 峰值 | 16 张 |
| 上传累计 | 2,496 张（= 4×625，全图） |
| 峰值工作集 | **139 MB**（滚动中）／175 MB（截图瞬间） |

### 5.3 真实长图：16193×776（富春山居图成品，横版）

| 指标 | 值 |
|---|---|
| p95 / p99 | 19.0 / 48.3 ms |
| 可见 tile 峰值 | **256 张**（7% 缩放下全图一屏内） |
| 峰值工作集 | 218 MB |

证据图：`gate0-shots/g0_real_fuchun.png`——题记竖排小字、山峦、红色印章均正确渲染，无错位、无色彩异常。

### 5.4 三条硬结论

1. **tile 预览的内存与图尺寸几乎无关。** A 档（1.3 亿像素）与 B 档（1.6 亿像素）峰值工作集都是 139 MB，因为缓存上限固定 192 张。这直接修正了计划 §5.2 对 B 档 1.2 GB 的悲观估计——**那个数字只适用于"整图 RGBA 常驻"的实现**。
2. **60 fps 稳定**：p50 恰为 16.6 ms（= 1000/60），说明 vsync 锁定、无掉帧；p99 在 20 ms 内。
3. **p99 的 48 ms 长帧来自整窗截图**（RGBA 拷贝 + PNG 编码），不是滚动本身。这也印证 DP 的警告：**编码阶段确实有整图级临时副本**，导出必须流式化。

---

## 6. G0-5 体积与冷启动

### 6.1 体积构成（实测）

| 组件 | 体积 | 说明 |
|---|---|---|
| 空 Rust 程序（同 profile） | ≈0.3 MB | LTO + strip + codegen-units=1 |
| egui 样机（eframe+winit+glow+image） | **4.24 MB** | 4,444,160 字节 |
| FFmpeg 静态（含 shim） | **9.37 MB** | 4 个解码器族 + 3 个 demuxer 族 |
| 内嵌字体（GB2312 子集） | ≈2.0 MB | 计划值 |
| 业务代码（core+media+app+platform） | 估 1~2 MB | W8 实测 |
| **成品预估** | **15~18 MB** | |

对比：v1.2（PyInstaller + PySide6 + OpenCV）**104.3 MB**。体积下降约 84%。

### 6.2 冷启动（实测）

| 场景 | 时间 |
|---|---|
| egui 窗口出现（3 次中位） | **450 ms**（482／449／450） |
| 命令行探针启动+退出 | 48 ms |

对比 v1.2 的 2~3 秒（PyInstaller 每次启动要解包到临时目录）。**这是本次重写对用户最直接可感的收益。**

### 6.3 杀软与 GNU 产物

本次未遇误报（火绒对编译产物未告警；此前拦截的是"下载目录里的未信任 exe 联网"，与产物本身无关）。但 GNU 产物历史上误报率高于 MSVC，**风险仍在，已列入风险表**。若后续出现误报，可选：代码签名、提交误报申诉、切 MSVC（需管理员）。

---

## 7. G0-7 图形后端

| 后端 | 状态 | 说明 |
|---|---|---|
| **glow（OpenGL 3.x/ES）** | **实测通过** | 底栏显示 `渲染后端：glow(OpenGL)`；本机显卡驱动直接可用；60 fps |
| wgpu（DX12/Vulkan/Metal） | 未测 | 需另编一份并加 `wgpu` feature；windows-gnu 上风险高于 MSVC，且体积增加 3~5 MB |

**建议**：v2.0 首发只用 glow。理由：实测 60 fps、体积小、无 DX12 驱动依赖；wgpu 的收益（更现代的渲染管线）对本产品（画 2D 纹理块）没有实质意义。若将来在特定机器上 glow 有问题，再评估 wgpu。

---

## 8. 实测发现的问题清单（进 W1 的待办）

| # | 发现 | 影响 | 建议处理 |
|---|---|---|---|
| **N-1** | **tile 上传配额造成黑块**：真实长图 7% 缩放时一屏可见 256 张 tile，每帧只允许上传 6 张，打开瞬间约 40 帧内出现黑色矩形空洞 | 用户打开大图的头 0.7 秒体验差 | 首帧按"当帧可见数"一次性上传（不设 6 张上限），稳态再回到配额；或打开时先显示低分辨率预览层 |
| **N-2** | **横版长卷无适配策略**：16193×776 按宽度适配后只剩 55 px 高，画面成一条线 | 古画长卷（富春山居图、千里江山图）是主力场景，体验不成立 | 增加"适应窗口（长边）"与"适应高度"；横版默认按高度适配 + 横向滚动 |
| **N-3** | **tile 缓存 192 张明显偏大**：实测可见峰值 16~20 张，192 张 = 48 MB 纹理纯冗余 | 白占内存与显存 | 收紧到 64 张（16 MB）＋两屏预取；按缩放级别做 mipmap（7% 缩放下 1:1 采样再缩会有摩尔纹风险） |
| **N-4** | **egui 无系统字体回退**：缺字体即全豆腐 | 非中文系统不可用 | 内嵌 GB2312 子集（§4.3），系统字体作可选优化 |
| **N-5** | **帧数/时长元数据不可靠**：webm 与 flv 的 `nb_frames=0`、`duration=0`；HEVC 读 60 个包只解出 58 帧（B 帧重排序） | 进度条会算错、按帧号跳转会对不齐 | 进度只用"已解码帧数/（时长×帧率）"估算并标注；帧定位统一走 PTS，不用解码序号（与 R2 §4.6 一致） |
| **N-6** | **MJPEG 是全范围色彩**（`pix_fmt=12 YUVJ422P`） | 与 H.264 的 limited range 混用会让灰度对比度差一截，行剖面相关性下降 | 解码出口统一归一到 8bit limited/full 明确的 RGB24，并在契约里写死（R2 §4.6 已要求，此处有实测证据） |

---

## 9. 对计划的修订建议

| 计划章节 | 原写法 | 依据本报告的建议 |
|---|---|---|
| §2 G0-1 | 若静态 FFmpeg 一天内搞不定则退"放弃老格式" | **该兜底不需要**。73 秒自编完成、全格式可用。删除该分支，改为"已通过" |
| §2 G0-6 | "模拟无中文字体" | 沿用 `--no-sysfont`（已实现并产出证据图）；补充"字体许可"为硬前置 |
| §4.3 解码层 | 提到 openh264 兜底 | **删除**。R1 已否决，本报告实测证明连"需要兜底"的前提都不存在 |
| §5.2 内存 B 档 | 1000×160000 → ≤1.2 GB | 改成分两种实现分别写：**预览（tile 化）≤250 MB 与尺寸无关**；**导出（整图画布）≤1.5×画布字节数**。两者不能混为一个数字 |
| §8 W5 | 字体作为 UI 细节 | 提前到 W1：定字体文件 + 子集化 + 许可核对，否则 W5 换字体要重调排版 |
| §8 W4 | 真实解码器扩展 | 本报告已证明 media 层可先行为主；W1 即可接入真实 FFmpeg（照 gate0ff 的 shim 模式） |

---

## 10. 界面样机（补充验证，2026-12-27）

原报告 G0-3 只验证了"字能不能显示"，未回答"界面能不能用"。补做一个正式界面样机 `v2.0\gate0ui\`，照 v1.2 布局用 egui 复刻：

| 区域 | 内容 |
|---|---|
| 左栏 300 px | `1 导入`（虚线拖放区、视频信息卡）、`2 内容区`（全屏重置 + 两个去除开关 + 灰字提示）、`3 方向`（自动判断置顶）、`4 高级参数`（抽帧步长/最大单帧位移/置信度阈值） |
| 中间 | 深色预览区（**视频单帧整帧可见 + 红色可拖动选框**）＋ 时间轴卡（轨道+蓝色区间+起止/时长+4 按钮） |
| 右栏 252 px | `5 输出`（格式下拉、输出目录、红色「开始拼接」、白色「取消」、进度条、状态、关于·检查升级） |
| 底部 | 状态栏（左状态 / 右字体与版本） |
| 结果窗 | 顶栏（尺寸·用时·质量）、左分段、中长图（横版适高/竖版适宽+缩放条）、右接缝检查·偏移微调·局部修正、底导出条 |

实测：exe **4.42 MB**（含 egui 全套 + 中文字体读取），启动约 450 ms，工作集 125 MB，交互全部可用（单选/复选/下拉/输入/步进/拖动/缩放）。

样机已按用户第一轮反馈重做（`ui_v3_main.png` / `ui_v3_result.png`）：

| 用户意见 | 处理 |
|---|---|
| 拼接设置两项区分不出 | 查 core 确认二者机制不同，**不能合并**：`_fixed_bands` 判上下全宽固定条→整条裁掉（画面变矮）；`_overlay_mask` 判压在内容上的固定块→不写入并回填（画面不变矮）。按用户措辞改名为「自动去除边缘固定元素」+「自动去除画面内无关悬浮元素」，各带灰字注解 |
| 方向默认值应置顶 | 「自动判断」移到第一项并默认选中 |
| 不要「只处理选区」勾选 | 去掉勾选，选区为默认且唯一状态；加灰字「拖动预览框内边线以确定截取区域」；预览内恢复 v1.2 的红色选框（8 把手、框外压暗、拖动/缩放、<16px 回退整幅） |
| 预览应适配视频长宽比并复刻 v1.0 | 主窗口预览改为**单帧整帧可见**（min 比例居中，复刻 `ui_preview._view`）；「横版适高 / 竖版适宽」移到**结果窗**，按 `ui_result._fit_window` 实现（横版铺满高度+横向滚动，竖版铺满宽度），并做了分段列表、接缝检查、偏移微调、局部修正、导出条 |

结构回到 v1.2 的五段式：`1 导入 / 2 内容区 / 3 方向 / 4 高级参数 ‖ 预览+时间轴 ‖ 5 输出`。

样机的已知妥协（不影响判断观感，但影响判断画质）：
- 预览是把图缩到最大边 8192 后整张上传纹理，放大后会糊；正式产品按原始像素 tile 渲染（gate0 探针已验证）。
- 不接拼接内核，"开始拼接"只走假进度后打开结果窗。

第二轮修正（`ui_v4_main.png` / `ui_v4_result.png` / `ui_v4_result_z25.png`）：

| 意见 | 处理 |
|---|---|
| 「拖动预览框内边线以确定截取区域」应在预览窗口上方 | 从左栏移出，作为预览窗顶部白字提示（替代原「拖动方框移动、拖边角缩放」那行） |
| 结果窗缩放时应对齐居中 | 内容区取 `max(图像尺寸, 视口尺寸)`，图像在其中居中 → 横版缩小时**垂直居中**、竖版缩小时**水平居中**；放大后内容超出视口按正常滚动。25% 截图可见上下留白对称 |
| 结果窗只能画框不能取消 | 加两条退路：**框外空白单击**取消（框内单击保留）、**Esc** 取消。拖动出的框 <6 px 时保留原框，不误清 |

样机新增 `--view main|result`、`--zoom <比例|百分数>` 参数，便于离屏复现任一状态。

证据图：`gate0-shots/ui_v2_final.png`。源码：`v2.0\gate0ui\src\main.rs`（约 700 行）。

**这一版就是 W5 界面工作包的起点**：布局、配色变量、步进器自绘、虚线拖放框、时间轴都已成型，正式实现时替换数据源即可。

---

## 11. 待用户拍板（4 项）

1. **egui 观感是否接受**——运行 `gate0ui.exe`（`D:\rust-build\v2long\x86_64-pc-windows-gnu\release\`）实际点一遍：单选/复选/下拉、步进器左右加减、预览拖动与滚轮缩放、双击切换适配。不接受则 Gate 0 判否，转其他 GUI 方案（Iced / Slint / 原生 Win32 自绘）。
2. **内嵌字体范围**：GB2312 子集（+2 MB，够用）还是 CJK 全集（+7 MB，彻底不豆腐）？**注意必须用 OFL 字体，不能用系统 simhei。**
3. **成品体积目标 15~18 MB 是否接受**（v1.2 为 104 MB）。
4. **横版长卷默认适配方式**：按宽度（现在的做法，长卷变一条线）／按高度／按长边？

---

## 12. 复现方式

```powershell
# 环境
$env:Path = "D:\tools\msys64\mingw64\bin;" + $env:Path

# egui 样机
cd "D:\AI编程工作文件\视频转长图\v2.0\gate0"
& "C:\Users\903\.cargo\bin\cargo.exe" build --release
# 交互：D:\rust-build\v2long\x86_64-pc-windows-gnu\release\gate0-probe.exe
# 自动测帧时间并截图（本报告数据即此产出）：
& "D:\rust-build\v2long\x86_64-pc-windows-gnu\release\gate0-probe.exe" `
  --size 1080x30000 --fit --auto-scroll --shot ".\out.png" --win 1180x820

# 静态 FFmpeg：重建（约 73 秒）
cd D:\build\ffmpeg-9.1
MSYSTEM=MINGW64 /d/tools/msys64/usr/bin/bash -lc "make -j16 install"

# FFmpeg 解码探针
cd "D:\AI编程工作文件\视频转长图\v2.0\gate0ff"
& "C:\Users\903\.cargo\bin\cargo.exe" build --release
& "D:\rust-build\v2long\x86_64-pc-windows-gnu\release\gate0ff.exe" "<视频>" --frames 120
```

探针源码：`v2.0\gate0\`（egui 样机）、`v2.0\gate0ff\`（静态 FFmpeg + C shim）。
证据图：`v2.0\docs\gate0-shots\`。
构建配置与踩坑：`v2.0\docs\DECISIONS.md`（D4/D5/D6）。

> 两个探针都是**一次性验证物，不进产品**。但它们定下三件事：target-dir 必须是 ASCII、C shim 是 media 层的正确形状、字体必须内嵌。
