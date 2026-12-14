# TileStart-Rust 便捷构建与运行脚本（自动注入本机 E: 盘 MSVC 与 Windows SDK 工具路径）
param(
    [Parameter(Position = 0)]
    [ValidateSet("check", "run", "build", "release", "test")]
    [string]$Action = "run",

    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraArgs
)

$ErrorActionPreference = "Stop"

$MsvcBin = "E:\softdev\VisualStudio\Community\VC\Tools\MSVC\14.50.35717\bin\Hostx64\x64"
$SdkBin  = "E:\Windows Kits\10\bin\10.0.26100.0\x64"

if (Test-Path $MsvcBin) { $env:PATH = "$MsvcBin;$env:PATH" }
if (Test-Path $SdkBin)  { $env:PATH = "$SdkBin;$env:PATH" }

Set-Location $PSScriptRoot

switch ($Action) {
    "check"   { cargo check }
    "run"     { if ($ExtraArgs) { cargo run -- @ExtraArgs } else { cargo run } }
    "build"   { cargo build }
    "release" { cargo build --release }
    "test"    { cargo test }
}
