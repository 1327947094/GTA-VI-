[CmdletBinding()]
param(
    [switch]$Test
)

$ErrorActionPreference = 'Stop'

$Root = $PSScriptRoot
if (-not $Root) {
    $Root = Split-Path -Parent $MyInvocation.MyCommand.Path
}
Set-Location -LiteralPath $Root

Write-Host 'VeyraSub 构建' -ForegroundColor Cyan
Write-Host "项目目录: $Root"

if (-not (Test-Path -LiteralPath (Join-Path $Root 'Cargo.toml') -PathType Leaf)) {
    throw "未在 $Root 找到 Cargo.toml。请在 VeyraSub 项目目录中运行 build.ps1。"
}

$cargo = $null
$cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
if ($cargoCommand) {
    $cargo = $cargoCommand.Source
}
if (-not $cargo) {
    $defaultCargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $defaultCargo -PathType Leaf) {
        $cargo = $defaultCargo
    }
}
if (-not $cargo) {
    throw '未找到 cargo。请先安装 Rust 工具链（https://rustup.rs/），重新打开终端后再运行 build.ps1。'
}

if ($Test) {
    Write-Host "`n[1/3] cargo test" -ForegroundColor Yellow
    & $cargo test
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test 失败（退出码 $LASTEXITCODE），已停止构建。"
    }
    Write-Host "`n[2/3] cargo build --release" -ForegroundColor Yellow
} else {
    Write-Host "`n[1/2] cargo build --release" -ForegroundColor Yellow
}
& $cargo build --release
if ($LASTEXITCODE -ne 0) {
    throw "cargo build --release 失败（退出码 $LASTEXITCODE）。"
}

# 0.6.0 起应用主程序放在应用根目录：`VeyraSub.exe`（GUI 子系统，默认入口）；
# 它启动/转发的内部核心仍在 `bin\veyrasub-core.exe`（控制台核心 / 旧 CLI 兼容）。
$releaseDir = Join-Path $Root 'target\release'
$binDir = Join-Path $Root 'bin'
if (-not (Test-Path -LiteralPath $binDir -PathType Container)) {
    New-Item -ItemType Directory -Path $binDir -Force | Out-Null
}

$artifacts = @(
    @{ Source = (Join-Path $releaseDir 'veyra_dsp.dll'); Dest = (Join-Path $binDir 'veyra_dsp.dll') },
    @{ Source = (Join-Path $releaseDir 'veyrasub.exe'); Dest = (Join-Path $Root 'VeyraSub.exe') },
    @{ Source = (Join-Path $releaseDir 'veyrasub-core.exe'); Dest = (Join-Path $binDir 'veyrasub-core.exe') }
)
$missing = @()
foreach ($artifact in $artifacts) {
    if (-not (Test-Path -LiteralPath $artifact.Source -PathType Leaf)) {
        $missing += $artifact.Source
    }
}
if ($missing.Count -gt 0) {
    throw ("构建命令已结束，但未找到以下产物：`n  {0}" -f ($missing -join "`n  "))
}

$builtFiles = @()
foreach ($artifact in $artifacts) {
    Copy-Item -LiteralPath $artifact.Source -Destination $artifact.Dest -Force
    $builtFiles += Get-Item -LiteralPath $artifact.Dest
}

Write-Host ''
Write-Host 'VeyraSub 构建成功' -ForegroundColor Green
foreach ($built in $builtFiles) {
    $hash = (Get-FileHash -LiteralPath $built.FullName -Algorithm SHA256).Hash
    Write-Host ("  输出文件: {0}" -f $built.FullName)
    Write-Host ("  文件大小: {0:N2} MB ({1:N0} 字节)  SHA256: {2}" -f ($built.Length / 1MB), $built.Length, $hash)
}
Write-Host '下一步: 双击应用根目录的 VeyraSub.exe 启动 VeyraSub 桌面 App。'
Write-Host '  （旧核心 CLI 仍可使用 bin\veyrasub-core.exe。）'
