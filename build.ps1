<#
.SYNOPSIS
  构建 TileStart 发布包：便携版 zip + 安装包（Inno Setup）。

.EXAMPLE
  .\build.ps1                 # 使用 csproj 中的版本号
  .\build.ps1 -Version 1.2.0  # 指定版本号
  .\build.ps1 -SkipInstaller  # 只生成便携版
#>
param(
    [string]$Version,
    [switch]$SkipInstaller
)

$ErrorActionPreference = 'Stop'
$root    = $PSScriptRoot
$proj    = Join-Path $root 'src\TileStart\TileStart.csproj'
$publish = Join-Path $root 'publish'
$dist    = Join-Path $root 'dist'

if (-not $Version) {
    $Version = ([xml](Get-Content $proj -Raw)).Project.PropertyGroup.Version | Where-Object { $_ } | Select-Object -First 1
}
Write-Host "==> TileStart $Version" -ForegroundColor Cyan

Remove-Item $publish, $dist -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $dist | Out-Null

# 自包含单文件：用户无需另装 .NET 运行时
dotnet publish $proj -c Release -r win-x64 --self-contained true `
    -p:PublishSingleFile=true `
    -p:IncludeNativeLibrariesForSelfExtract=true `
    -p:DebugType=None `
    -p:Version=$Version `
    -o $publish
if ($LASTEXITCODE -ne 0) { throw 'dotnet publish 失败' }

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
