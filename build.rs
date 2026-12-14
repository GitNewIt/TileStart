//! Windows 资源编译脚本：将 `assets/app.ico` 与版本信息嵌入 `TileStart.exe`
//!
//! 零第三方构建依赖，自动查找系统 PATH 或 Windows SDK 中的 `rc.exe` 生成 `.res` 并链接到主二进制。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("assets").join("app.ico");
    if !ico_path.exists() {
        println!("cargo:warning=未找到 assets/app.ico，跳过 Windows 图标资源嵌入");
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=未找到 Windows SDK rc.exe，跳过 Windows 图标资源嵌入");
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");

    let ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "2.0.0".to_string());
    let mut nums = ver
        .split('.')
        .map(|s| s.parse::<u16>().unwrap_or(0))
        .collect::<Vec<_>>();
    while nums.len() < 4 {
        nums.push(0);
    }
    let ver_comma = format!("{},{},{},{}", nums[0], nums[1], nums[2], nums[3]);
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");

    // 资源 ID = 1 作为 EXE 默认主图标（资源管理器、任务管理器、右键菜单 "{exe}",0 均读取此图标）
    let rc_content = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico_escaped}"

1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "080404b0"
        BEGIN
            VALUE "FileDescription", "TileStart 开始屏幕"
            VALUE "FileVersion", "{ver}"
            VALUE "InternalName", "TileStart"
            VALUE "OriginalFilename", "TileStart.exe"
            VALUE "ProductName", "TileStart"
            VALUE "ProductVersion", "{ver}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0804, 1200
    END
END
"#
    );

    if let Err(e) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=写入 app.rc 失败: {e}");
        return;
    }

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(s) if s.success() && res_path.exists() => {
            println!("cargo:rustc-link-arg-bin=TileStart={}", res_path.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe 编译资源失败，退出码: {s}");
        }
        Err(e) => {
            println!("cargo:warning=调用 rc.exe 失败: {e}");
        }
    }
}

/// 查找 `rc.exe`：优先 PATH，其次按版本号倒序扫描 Windows Kits 10 目录
fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe")
        .arg("/?")
        .output()
        .is_ok()
    {
        return Some(PathBuf::from("rc.exe"));
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    let pf86 = env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());
    let kits_bin = Path::new(&pf86).join(r"Windows Kits\10\bin");
    let entries = fs::read_dir(kits_bin).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path().join(arch).join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}
