# 生成「已知真值」的合成滚动视频，用于 W1 端到端量化验证（dev-only）
#
# 用法（PowerShell，项目根 D:\AI编程工作文件\视频转长图\v2.0）：
#   pwsh -File crates\media\tools\make_synth.ps1
#
# 真值：crop 的 y = v*t，从 0 开始，时长 D 秒 → 源图被扫过 v*D 行
#       期望长图高度 = 帧高 + v*D（最后一帧的顶边在 v*D 处）
param(
    [int]$W = 1080,
    [int]$FrameH = 1920,
    [int]$Speed = 150,      # px/s，匀速
    [double]$Seconds = 6,
    [int]$Fps = 30,
    [string]$OutDir = "D:\AI编程工作文件\视频转长图\v2.0\docs\w1-shots\synth"
)

$ErrorActionPreference = "Stop"
$root = "D:\AI编程工作文件\视频转长图\v2.0"
$exe = "D:\rust-build\v2long\x86_64-pc-windows-gnu\release\mksynth.exe"
$ff = "C:\Users\903\AppData\Local\Microsoft\WinGet\Packages\Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe\ffmpeg-9.1-full_build\bin\ffmpeg.exe"

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$scroll = [int]($Speed * $Seconds)
$totalH = $FrameH + $scroll + 40
$tall = Join-Path $OutDir "synth_tall.png"
$mp4 = Join-Path $OutDir "synth_scroll.mp4"

& $exe --png $tall --w $W --h $totalH
if ($LASTEXITCODE -ne 0) { throw "mksynth 失败" }

# 匀速上滚：crop 的 y 表达式跟着时间走，像素内容不缩放、不插值
& $ff -y -loglevel error -loop 1 -i $tall `
    -vf "crop=${W}:${FrameH}:0:'min($Speed*t,$($totalH - $FrameH))',format=yuv420p" `
    -t $Seconds -r $Fps -c:v libx264 -preset veryfast -crf 18 -pix_fmt yuv420p $mp4
if ($LASTEXITCODE -ne 0) { throw "ffmpeg 失败" }

$expected = $FrameH + $scroll
$frames = [int][math]::Round($Seconds * $Fps)
Write-Output "tall   : $tall ($totalH 行)"
Write-Output "video  : $mp4 ($frames 帧, ${Fps}fps, $Seconds 秒, $Speed px/s)"
Write-Output "TRUTH  : 期望长图 = $FrameH + $scroll = $expected 行"
