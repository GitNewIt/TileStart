//! 磁贴快捷方式副本管理
//!
//! 磁贴只保存目标路径。如果直接指向桌面上的 `.lnk`，用户清理桌面后磁贴就会失效。
//! 因此固定时把快捷方式复制到 `%APPDATA%\TileStart\Shortcuts`；
//! 复制整个文件可原样保留启动参数、工作目录、图标与「以管理员身份运行」等属性。
//!
//! 按来源分两种处理方式：
//! - 桌面等普通位置：磁贴直接改为指向副本（见 [`persist_target`]）
//! - 开始菜单：磁贴仍指向原路径，副本只作备份，原文件丢失时才启用（见 [`resolve_target`]）。
//!   因为应用列表靠原路径判断「是否已固定」，且软件升级时安装程序可能更新原快捷方式，
//!   一直使用副本会停留在旧版本程序上。
//!
//! 副本不会随「取消固定」删除：取消固定可以撤销，用户也可能恢复旧的 config.json，
//! 而单个快捷方式通常只有几 KB。

use crate::catalog::start_menu_roots;
use crate::config::{AppConfig, ConfigStore, TileKind, log_error};
use crate::win32::shell::expand_env_vars;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// 快捷方式副本目录：`%APPDATA%\TileStart\Shortcuts`
fn store_dir() -> PathBuf {
    ConfigStore::dir().join("Shortcuts")
}

/// 是否为快捷方式类文件（本身只是「指针」，复制后仍可正常启动）
fn is_shortcut_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "lnk" | "url" | "appref-ms"))
}

/// `path` 是否位于 `dir` 之内（Windows 路径不区分大小写；按路径分段比较，避免同前缀目录误判）
fn is_under(path: &Path, dir: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(dir))
}

/// 将快捷方式复制到 `dir` 并返回副本路径
///
/// 同名且内容一致时直接复用已有副本；同名但内容不同则依次尝试 `名称 (2)`、`名称 (3)`…
fn store_copy(src: &Path, dir: &Path) -> io::Result<PathBuf> {
    let content = fs::read(src)?;
    fs::create_dir_all(dir)?;
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let ext = src.extension().unwrap_or_default().to_string_lossy();
    let mut n = 1;
    loop {
        let file_name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let dest = dir.join(file_name);
        if !dest.exists() {
            fs::write(&dest, &content)?;
            return Ok(dest);
        }
        if fs::read(&dest).is_ok_and(|old| old == content) {
            return Ok(dest);
        }
        n += 1;
    }
}

/// 计算开始菜单快捷方式对应的备份路径；不在 `roots` 内的路径返回 `None`
///
/// 备份路径由原路径直接推导（`StartMenu\<根目录序号>\<相对路径>`），因此无需在配置中额外记录。
/// 根目录序号用于区分「公共」与「当前用户」开始菜单里的同名快捷方式。
fn start_menu_backup_path(src: &Path, roots: &[PathBuf], store: &Path) -> Option<PathBuf> {
    // 含 `..` 的路径可能跳出备份目录，不处理
    if src.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let (idx, root) = roots.iter().enumerate().find(|(_, r)| is_under(src, r))?;
    // 大小写可能与根目录不一致，不能用区分大小写的 strip_prefix，改为跳过相同段数
    let relative: PathBuf = src.components().skip(root.components().count()).collect();
    Some(store.join("StartMenu").join(idx.to_string()).join(relative))
}

/// 将 `src` 备份到 `dest`，内容未变化时不重复写盘
fn sync_backup(src: &Path, dest: &Path) -> io::Result<()> {
    let content = fs::read(src)?;
    if fs::read(dest).is_ok_and(|old| old == content) {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, content)
}

/// 返回实际可用的目标：开始菜单快捷方式已被删除且存在备份时返回备份路径，其余原样返回
///
/// 涉及磁盘访问，应在后台线程或低频操作中调用，不要放进每帧渲染。
pub fn resolve_target(target: &str) -> String {
    let expanded = expand_env_vars(target.trim());
    let src = Path::new(&expanded);
    if !is_shortcut_file(src) || src.exists() {
        return target.to_string();
    }
    start_menu_backup_path(src, &start_menu_roots(), &store_dir())
        .filter(|backup| backup.is_file())
        .map(|backup| backup.to_string_lossy().into_owned())
        .unwrap_or_else(|| target.to_string())
}

/// 为磁贴目标保存快捷方式副本，返回磁贴应当记录的目标路径
///
/// - 开始菜单中的快捷方式：保存或更新备份，仍返回原路径
/// - 其他位置的快捷方式：返回副本路径
/// - 已在副本目录中、文件已不存在，或不是快捷方式（exe、文件夹、网址、
///   `shell:AppsFolder\...` 等）：原样返回
///
/// 复制失败时记录日志并沿用原路径，保证固定操作本身仍然成功。
pub fn persist_target(target: String) -> String {
    let expanded = expand_env_vars(target.trim());
    let src = Path::new(&expanded);
    if !is_shortcut_file(src) || !src.is_file() {
        return target;
    }
    let dir = store_dir();
    if is_under(src, &dir) {
        return target;
    }
    if let Some(backup) = start_menu_backup_path(src, &start_menu_roots(), &dir) {
        if let Err(err) = sync_backup(src, &backup) {
            log_error(&format!("备份开始菜单快捷方式失败: {expanded} ({err})"));
        }
        return target;
    }
    match store_copy(src, &dir) {
        Ok(dest) => dest.to_string_lossy().into_owned(),
        Err(err) => {
            log_error(&format!("保存快捷方式副本失败: {expanded} ({err})"));
            target
        }
    }
}

/// 启动时为已有磁贴补存或更新副本（仅限原快捷方式仍存在的），返回配置是否有改动
pub fn migrate_tiles(cfg: &mut AppConfig) -> bool {
    let mut changed = false;
    for tile in cfg.groups.iter_mut().flat_map(|g| g.tiles.iter_mut()) {
        if tile.kind != TileKind::App {
            continue;
        }
        let Some(old) = tile.target.clone() else {
            continue;
        };
        // 网络共享离线时访问会长时间阻塞，不能拖慢启动，故跳过 UNC 路径
        if old.trim_start().starts_with(r"\\") {
            continue;
        }
        let new = persist_target(old.clone());
        if new != old {
            tile.target = Some(new);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_copy_survives_source_deletion_and_handles_same_name() {
        let root = std::env::temp_dir().join(format!("tilestart_shortcut_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("Shortcuts");
        fs::create_dir_all(&root).unwrap();
        let src = root.join("微信.lnk");

        fs::write(&src, b"v1").unwrap();
        let first = store_copy(&src, &store).unwrap();
        // 内容相同 → 复用同一份副本
        assert_eq!(store_copy(&src, &store).unwrap(), first);

        // 同名但内容不同 → 另存，不能覆盖已有磁贴正在使用的副本
        fs::write(&src, b"v2").unwrap();
        let second = store_copy(&src, &store).unwrap();
        assert_ne!(first, second);

        // 删除原快捷方式后副本仍然可用
        fs::remove_file(&src).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"v1");
        assert_eq!(fs::read(&second).unwrap(), b"v2");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn test_start_menu_backup_path_and_sync() {
        let root = std::env::temp_dir().join(format!("tilestart_backup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("Shortcuts");
        let roots = [root.join("Common"), root.join("User")];
        fs::create_dir_all(roots[1].join("工具")).unwrap();
        let src = roots[1].join("工具").join("a.lnk");
        fs::write(&src, b"v1").unwrap();

        // 路径大小写不同也应映射到同一根目录
        let lower = PathBuf::from(src.to_string_lossy().to_lowercase());
        let expected = store.join("StartMenu").join("1").join("工具").join("a.lnk");
        assert_eq!(start_menu_backup_path(&src, &roots, &store), Some(expected.clone()));
        assert_eq!(start_menu_backup_path(&lower, &roots, &store), Some(expected.clone()));
        // 公共与用户开始菜单的同名快捷方式互不覆盖
        let common = roots[0].join("工具").join("a.lnk");
        assert_ne!(start_menu_backup_path(&common, &roots, &store), Some(expected.clone()));
        // 开始菜单之外、含 `..` 的路径不处理
        assert_eq!(start_menu_backup_path(&root.join("b.lnk"), &roots, &store), None);
        let escape = roots[1].join("..").join("b.lnk");
        assert_eq!(start_menu_backup_path(&escape, &roots, &store), None);

        // 安装程序更新原快捷方式后，备份随之更新；原文件删除后备份仍在
        sync_backup(&src, &expected).unwrap();
        fs::write(&src, b"v2").unwrap();
        sync_backup(&src, &expected).unwrap();
        fs::remove_file(&src).unwrap();
        assert_eq!(fs::read(&expected).unwrap(), b"v2");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn test_persist_target_keeps_non_shortcuts() {
        for t in [
            r"C:\Windows\explorer.exe",
            "https://github.com",
            r"shell:AppsFolder\MSEdge",
            r"C:\不存在\a.lnk",
        ] {
            assert_eq!(persist_target(t.to_string()), t);
            assert_eq!(resolve_target(t), t);
        }
    }

    #[test]
    fn test_is_under_ignores_case_and_matches_whole_segments() {
        let dir = Path::new(r"C:\Data\Programs");
        assert!(is_under(Path::new(r"c:\data\programs\A\b.lnk"), dir));
        assert!(!is_under(Path::new(r"C:\Data\Programs2\b.lnk"), dir));
    }
}
