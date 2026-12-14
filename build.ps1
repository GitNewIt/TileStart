<#
.SYNOPSIS
  构建 TileStart（Rust + GPUI）发布包：便携版 zip + 安装包（Inno Setup）。

.EXAMPLE
  .\build.ps1                 # 使用 Cargo.toml 中的版本号
  .\build.ps1 -Version 2.0.0  # 指定版本号
  .\build.ps1 -SkipInstaller  # 只生成便携版
#>
param(
    [string]$Version,
    [switch]$SkipInstaller
)

$ErrorActionPreference = 'Stop'
$root    = $PSScriptRoot
$cargo   = Join-Path $root 'Cargo.toml'
$publish = Join-Path $root 'publish'
$dist    = Join-Path $root 'dist'

if (-not $Version) {
    $toml = Get-Content $cargo -Raw -Encoding UTF8
    if ($toml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw '无法从 Cargo.toml 读取版本号'
    }
}
Write-Host "==> TileStart $Version (Rust + GPUI)" -ForegroundColor Cyan

Remove-Item $publish, $dist -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $publish, $dist | Out-Null

# 构建单文件原生 Release 二进制
Push-Location $root
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release 失败' }
} finally {
    Pop-Location
}

$exe = Join-Path $root 'target\release\TileStart.exe'
if (-not (Test-Path $exe)) { throw "未找到编译产物: $exe" }
Copy-Item $exe (Join-Path $publish 'TileStart.exe') -Force

$zip = Join-Path $dist "TileStart-$Version-win-x64-portable.zip"
Compress-Archive -Path (Join-Path $publish '*') -DestinationPath $zip -CompressionLevel Optimal
Write-Host "==> 便携版: $zip" -ForegroundColor Green

if (-not $SkipInstaller) {
    $iscc = (Get-Command iscc.exe -ErrorAction SilentlyContinue).Source
    if (-not $iscc) {
        $iscc = @(
            "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
            "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
            "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
        ) | Where-Object { Test-Path $_ } | Select-Object -First 1
    }
    if (-not $iscc) {
        throw '未找到 Inno Setup 6（ISCC.exe）。安装：winget install JRSoftware.InnoSetup'
    }
    & $iscc "/DAppVersion=$Version" "/DSourceDir=$publish" "/DOutputDir=$dist" `
        (Join-Path $root 'installer\TileStart.iss')
    if ($LASTEXITCODE -ne 0) { throw 'ISCC 编译失败' }
    Write-Host "==> 安装包: $dist\TileStart-$Version-win-x64-setup.exe" -ForegroundColor Green
}
