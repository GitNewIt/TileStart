//! "所有应用"目录扫描与中文拼音首字母搜索
//!
//! 移植自 C# 版 `AppCatalog.cs`：
//! 1. 扫描公共与当前用户开始菜单 Programs 目录，合并同名文件夹并摊平深层子目录
//! 2. 调用 `SHGetFileInfoW` 获取本地化名称（如 Accessories → Windows 附件）
//! 3. 通过原生 COM (`IShellItem` + `IEnumShellItems`) 枚举 `shell:AppsFolder` 补充商店 / UWP 应用
//! 4. 基于 GBK / GB2312 区位码计算中文拼音首字母，实现字母分组与首字母搜索（如 `wx` → 微信）

use crate::config::log_error;
use crate::win32::shell::to_wide;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHFILEINFOW,
    SHGFI_DISPLAYNAME, SHGetFileInfoW, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{PCWSTR, w};

/// 应用列表节点类型
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppNodeKind {
    Header,
    Folder,
    App,
}

/// 应用列表中的单个节点
#[derive(Debug, Clone)]
pub struct AppNode {
    pub kind: AppNodeKind,
    pub name: String,
    /// 应用为 `.lnk` 路径或 `shell:AppsFolder\AUMID`；文件夹为目录路径
    pub target: Option<String>,
    pub children: Vec<AppNode>,
    pub letter: String,
    /// 拼音首字母串（大写，如 `"WX"`）
    pub initials: String,
}

/// 目录扫描结果
#[derive(Debug, Clone, Default)]
pub struct CatalogResult {
    /// 顶层节点（文件夹 + 顶层应用，已按字母与名称排序）
    pub roots: Vec<AppNode>,
    /// 所有应用扁平列表（用于搜索）
    pub all_apps: Vec<AppNode>,
}

const JUNK_WORDS: &[&str] = &[
    "卸载",
    "uninstall",
    "uninst",
    "readme",
    "帮助",
    "help",
    "website",
    "官方网站",
];

const SKIP_FOLDERS: &[&str] = &["startup", "启动"];

fn is_valid_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "lnk" | "url" | "appref-ms" | "exe"
            )
        })
        .unwrap_or(false)
}

fn is_junk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    JUNK_WORDS.iter().any(|w| lower.contains(w))
}

/// 在后台线程执行全量扫描（带独立 STA COM 初始化）
pub fn scan_catalog() -> CatalogResult {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mut folders: HashMap<String, AppNode> = HashMap::new();
    let mut roots: Vec<AppNode> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for root in start_menu_roots() {
        if !root.exists() {
            continue;
        }
        // 顶层快捷方式
        for file in collect_files(&root, false, 1) {
            if let Some(app) = make_app(&file) {
                let key = format!("/{}", app.name.to_ascii_lowercase());
                if seen.insert(key) {
                    roots.push(app);
                }
            }
        }
        // 一级文件夹（子目录摊平到一级文件夹）
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if SKIP_FOLDERS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(dir_name))
                {
                    continue;
                }
                let folder_key = dir_name.to_ascii_lowercase();
                let folder = folders.entry(folder_key).or_insert_with(|| {
                    let disp = display_name(&path).unwrap_or_else(|| dir_name.to_string());
                    AppNode {
                        kind: AppNodeKind::Folder,
                        name: disp,
                        target: path.to_str().map(|s| s.to_string()),
                        children: Vec::new(),
                        letter: "#".to_string(),
                        initials: String::new(),
                    }
                });
                let folder_name_lower = folder.name.to_ascii_lowercase();
                for file in collect_files(&path, true, 4) {
                    if let Some(app) = make_app(&file) {
                        let key = format!("{}/{}", folder_name_lower, app.name.to_ascii_lowercase());
                        if seen.insert(key) {
                            folder.children.push(app);
                        }
                    }
                }
            }
        }
    }

    let mut known_names: HashSet<String> = HashSet::new();
    for r in &roots {
        known_names.insert(r.name.to_ascii_lowercase());
    }
    for (_, mut folder) in folders {
        if folder.children.is_empty() {
            continue;
        }
        folder
            .children
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        for c in &folder.children {
            known_names.insert(c.name.to_ascii_lowercase());
        }
        roots.push(folder);
    }

    // 2) 通过 COM 枚举 shell:AppsFolder 补充 UWP / 商店应用
    append_apps_folder_uwp(&mut roots, &mut known_names);

    // 3) 计算字母分组与拼音首字母并排序
    let mut all_apps = Vec::new();
    for node in &mut roots {
        node.letter = group_letter(&node.name);
        node.initials = pinyin_initials(&node.name);
        for child in &mut node.children {
            child.letter = node.letter.clone();
            child.initials = pinyin_initials(&child.name);
            all_apps.push(child.clone());
        }
        if node.kind == AppNodeKind::App {
            all_apps.push(node.clone());
        }
    }

    roots.sort_by(|a, b| {
        letter_order(&a.letter)
            .cmp(&letter_order(&b.letter))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    all_apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    unsafe {
        CoUninitialize();
    }

    CatalogResult { roots, all_apps }
}

/// 公共与当前用户的开始菜单 Programs 目录
pub fn start_menu_roots() -> Vec<PathBuf> {
    let mut list = Vec::new();
    if let Some(pd) = std::env::var_os("ProgramData") {
        list.push(
            PathBuf::from(pd)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        list.push(
            PathBuf::from(ad)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    list
}

fn collect_files(dir: &Path, recursive: bool, max_depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if max_depth == 0 {
        return out;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if is_valid_ext(&path) {
                    out.push(path);
                }
            } else if recursive && path.is_dir() {
                out.extend(collect_files(&path, true, max_depth - 1));
            }
        }
    }
    out
}

fn make_app(file: &Path) -> Option<AppNode> {
    let mut name = display_name(file).unwrap_or_else(|| {
        file.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    });
    if name.to_ascii_lowercase().ends_with(".lnk") {
        name.truncate(name.len() - 4);
    }
    if name.trim().is_empty() || is_junk(&name) {
        return None;
    }
    Some(AppNode {
        kind: AppNodeKind::App,
        name,
        target: file.to_str().map(|s| s.to_string()),
        children: Vec::new(),
        letter: "#".to_string(),
        initials: String::new(),
    })
}

fn display_name(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    let w = to_wide(s);
    unsafe {
        let mut info = SHFILEINFOW::default();
        let ret = SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        );
        if ret == 0 {
            return None;
        }
        let len = info
            .szDisplayName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDisplayName.len());
        let name = String::from_utf16_lossy(&info.szDisplayName[..len]);
        let trimmed = name.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

fn append_apps_folder_uwp(roots: &mut Vec<AppNode>, known_names: &mut HashSet<String>) {
    unsafe {
        let folder_item: Result<IShellItem, _> =
            SHCreateItemFromParsingName(w!("shell:AppsFolder"), None);
        let Ok(folder_item) = folder_item else {
            return;
        };
        let enumerator: Result<IEnumShellItems, _> =
            folder_item.BindToHandler(None, &BHID_EnumItems);
        let Ok(enumerator) = enumerator else {
            return;
        };

        loop {
            let mut items: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            let hr = enumerator.Next(&mut items, Some(&mut fetched));
            if hr.is_err() || fetched == 0 {
                break;
            }
            let Some(child) = items[0].take() else {
                break;
            };
            let Ok(name_pw) = child.GetDisplayName(SIGDN_NORMALDISPLAY) else {
                continue;
            };
            let Ok(path_pw) = child.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) else {
                continue;
            };
            let name = name_pw.to_string().unwrap_or_default();
            let path = path_pw.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(name_pw.0 as *const _));
            windows::Win32::System::Com::CoTaskMemFree(Some(path_pw.0 as *const _));

            if name.trim().is_empty() || path.trim().is_empty() || is_junk(&name) {
                continue;
            }
            // 桌面程序的 Path 是绝对路径或 GUID，已由开始菜单目录覆盖；这里仅补充 AUMID
            if path.contains(":\\") || path.starts_with('{') {
                continue;
            }
            if !known_names.insert(name.to_ascii_lowercase()) {
                continue;
            }
            roots.push(AppNode {
                kind: AppNodeKind::App,
                name,
                target: Some(format!(r"shell:AppsFolder\{path}")),
                children: Vec::new(),
                letter: "#".to_string(),
                initials: String::new(),
            });
        }
    }
    let _ = log_error;
}

/// 字母排序顺序：`#` 在最前，其余 A..=Z
pub fn letter_order(letter: &str) -> u8 {
    let b = letter.as_bytes().first().copied().unwrap_or(b'#');
    if b == b'#' {
        0
    } else if b.is_ascii_uppercase() {
        b - b'A' + 1
    } else {
        27
    }
}

/// 按名称或拼音首字母匹配搜索词
pub fn matches_query(app: &AppNode, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let ql = q.to_lowercase();
    if app.name.to_lowercase().contains(&ql) {
        return true;
    }
    let qu = q.to_ascii_uppercase();
    app.initials.contains(&qu)
}

// ==================== GB2312 区位码拼音首字母 ====================

const PINYIN_BOUNDS: [i32; 24] = [
    1601, 1637, 1833, 2078, 2274, 2302, 2433, 2594, 2787, 3106, 3212, 3472, 3635, 3722, 3730,
    3858, 4027, 4086, 4390, 4558, 4684, 4925, 5249, 5590,
];
const PINYIN_LETTERS: &[u8] = b"ABCDEFGHJKLMNOPQRSTWXYZ";

/// 获取单个字符的英文/拼音首字母
pub fn char_initial(ch: char) -> Option<char> {
    if ch.is_ascii_alphabetic() {
        return Some(ch.to_ascii_uppercase());
    }
    if ('Ａ'..='Ｚ').contains(&ch) {
        return char::from_u32(ch as u32 - 'Ａ' as u32 + 'A' as u32);
    }
    if ('ａ'..='ｚ').contains(&ch) {
        return char::from_u32(ch as u32 - 'ａ' as u32 + 'A' as u32);
    }
    if !('\u{4E00}'..='\u{9FA5}').contains(&ch) {
        return None;
    }
    let mut tmp = [0u8; 4];
    let s = ch.encode_utf8(&mut tmp);
    let (bytes, _, had_err) = encoding_rs::GBK.encode(s);
    if had_err || bytes.len() != 2 {
        return None;
    }
    let code = (bytes[0] as i32 - 160) * 100 + (bytes[1] as i32 - 160);
    for i in 0..PINYIN_LETTERS.len() {
        if code >= PINYIN_BOUNDS[i] && code < PINYIN_BOUNDS[i + 1] {
            return Some(PINYIN_LETTERS[i] as char);
        }
    }
    None
}

/// 获取分组首字母（A-Z 或 `#`）
pub fn group_letter(name: &str) -> String {
    if let Some(ch) = name.trim_start().chars().next() {
        if let Some(l) = char_initial(ch) {
            return l.to_string();
        }
    }
    "#".to_string()
}

/// 生成完整拼音首字母串（如 `"微信"` → `"WX"`）
pub fn pinyin_initials(name: &str) -> String {
    let mut out = String::new();
    let mut word_start = true;
    for ch in name.chars() {
        if ('\u{4E00}'..='\u{9FA5}').contains(&ch) {
            if let Some(i) = char_initial(ch) {
                out.push(i);
            }
            word_start = true;
        } else if ch.is_alphanumeric() {
            if word_start {
                out.push(ch.to_ascii_uppercase());
            }
            word_start = false;
        } else {
            word_start = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pinyin_initials() {
        assert_eq!(group_letter("微信"), "W");
        assert_eq!(pinyin_initials("微信"), "WX");
        assert_eq!(pinyin_initials("Visual Studio Code"), "VSC");
        assert_eq!(group_letter("123App"), "#");
    }
}
