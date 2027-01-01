# 统一构建入口：自动选 ASCII target-dir、自动找 MSYS2 工具链，免去「换机器改配置」
#
#   pwsh -File tools\build.ps1                 # 编译 workspace 全部 bin（release）
#   pwsh -File tools\build.ps1 -Offline        # 强制离线（火绒/断网时）
#   pwsh -File tools\build.ps1 -Test           # 跑 core 单测
#   pwsh -File tools\build.ps1 -Package core   # 只编某个 crate
#   pwsh -File tools\build.ps1 -Package v2l-app -Dist   # 额外产出 dist\ 发布包（改名 + 许可 + 校验和）
#
# 为什么 target-dir 必须是纯 ASCII：MSYS2 的 dlltool.exe 按 ANSI 代码页(GBK)解释路径参数，
# 中文路径会让它把 .lib 写到不存在的目录（DECISIONS D6）。源码路径不受影响。

param(
    [switch]$Offline,
    [switch]$Test,
    [switch]$Dist,
    [string]$Package = "v2l-media",
    [string]$TargetDir = "",
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$CargoArgs
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $root

# ---- 1) target-dir：环境变量 > 参数 > 就近 ASCII 盘 ----
function Test-Ascii([string]$p) { return ($p -match '^[\x20-\x7E]+$') }

if (-not $TargetDir) { $TargetDir = $env:V2L_TARGET_DIR }
if (-not $TargetDir) { $TargetDir = if (Test-Path "D:\") { "D:\rust-build\v2long" } else { "$env:SystemDrive\rust-build\v2long" } }
if (-not (Test-Ascii $TargetDir)) { throw "target-dir 必须是纯 ASCII：$TargetDir（设 V2L_TARGET_DIR 或 -TargetDir 指到别的盘）" }
New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
$env:CARGO_TARGET_DIR = $TargetDir

# ---- 2) MSYS2 工具链（GNU target 的 linker/ar 由 ~/.cargo/config.toml 指到这里）----
$msys = $env:MSYS2_ROOT
foreach ($c in @("D:\tools\msys64", "C:\msys64", "C:\tools\msys64")) {
    if (-not $msys -and (Test-Path (Join-Path $c "mingw64\bin\gcc.exe"))) { $msys = $c }
}
if (-not $msys) { throw "找不到 MSYS2（设 MSYS2_ROOT，或把 mingw64 工具链装到默认位置）" }
$env:Path = (Join-Path $msys "mingw64\bin") + ";" + $env:Path

$cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue)
if (-not $cargo) {
    $guess = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
    if (Test-Path $guess) { $cargo = Get-Item $guess } else { throw "找不到 cargo.exe（先装 rustup）" }
}
$cargo = $cargo.Source

# ---- 3) 执行 ----
$common = @("--target-dir", $TargetDir)
if ($Offline) { $common += "--offline" }

Write-Host "cargo    : $cargo"
Write-Host "msys2    : $msys"
Write-Host "target   : $TargetDir"

if ($Test) {
    & $cargo test @common -p $Package
} else {
    & $cargo build --release @common -p $Package --bins @CargoArgs
}
$code = $LASTEXITCODE
if ($code -ne 0) { exit $code }

# ---- 4) 发布包 ----
if ($Dist) {
    $rel = Join-Path $TargetDir "x86_64-pc-windows-gnu\release"
    $src = Join-Path $rel "v2l-app.exe"
    if (-not (Test-Path $src)) { throw "找不到成品：$src" }
    $distDir = Join-Path $root "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    Copy-Item $src (Join-Path $distDir "视频转长图.exe") -Force
    Copy-Item (Join-Path $root "README.md") (Join-Path $distDir "README.md") -Force -ErrorAction SilentlyContinue
    Copy-Item (Join-Path $root "crates\app\assets\fonts\OFL.txt") (Join-Path $distDir "字体许可-OFL.txt") -Force
    $ver = (& $cargo metadata --no-deps --format-version 1 --offline | ConvertFrom-Json).packages |
        Where-Object { $_.name -eq "v2l-app" } | Select-Object -First 1 -ExpandProperty version
    $exe = Join-Path $distDir "视频转长图.exe"
    $hash = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLower()
    $size = (Get-Item $exe).Length
    @(
        "视频转长图 v$ver  ($([math]::Round($size/1MB,2)) MB, 单文件绿色版，无需安装)",
        "SHA256  $hash",
        "",
        "文件名带中文与空格可直接运行（不要放 C:\Program Files，那样自动升级需要管理员权限）。"
    ) | Set-Content (Join-Path $distDir "SHA256SUMS.txt") -Encoding utf8
    Write-Host "dist     : $distDir"
    Write-Host "size     : $([math]::Round($size/1MB,2)) MB"
    Write-Host "sha256   : $hash"
}
exit 0
