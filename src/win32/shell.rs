//! Shell 启动、电源控制、系统主题读取、文件/目录对话框、回收站、单实例、托盘图标与全局快捷键
//!
//! 全部基于原生 Win32 API（`windows-rs`），零重型外部 GUI 依赖。

use crate::i18n as tr;
use crate::config::log_error;
use crate::win32::SystemEvent;
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateMutexExW, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    RegisterHotKey, UnregisterHotKey, VK_LBUTTON,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FOLDERID_Documents,
    FOLDERID_Pictures, FOLDERID_Profile, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    FileOpenDialog, IFileOpenDialog, IShellItem, KF_FLAG_DEFAULT, NIF_ICON, NIF_INFO, NIF_MESSAGE,
    NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SHCreateItemFromParsingName,
    SHFILEOPSTRUCTW, SHFileOperationW, SHGetKnownFolderPath, SIGDN_FILESYSPATH, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, MSG, PostMessageW, RegisterClassW, SW_SHOWNORMAL,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WM_SETTINGCHANGE,
    WM_USER, WNDCLASSW, WindowFromPoint,
};
use windows::core::{Interface, PCWSTR, w};

/// 将 Rust 字符串转为以 `\0` 结尾的 UTF-16 切片
pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 获取当前系统鼠标屏幕物理坐标
pub fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// 检查鼠标左键当前是否处于按下状态（用于窗口边缘手动缩放）
pub fn is_lbutton_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

fn window_process_id(hwnd: HWND) -> Option<u32> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

/// 切换窗口期间前台句柄可能暂时为空，此时无法判断用户切到了哪个应用。
pub fn foreground_process_id() -> Option<u32> {
    window_process_id(unsafe { GetForegroundWindow() })
}

/// 检查屏幕物理坐标下的窗口是否属于当前进程（放行设置中心等窗口）。
pub fn is_point_in_own_process(x: i32, y: i32) -> bool {
    window_process_id(unsafe { WindowFromPoint(POINT { x, y }) }) == Some(std::process::id())
}

/// 在后台线程异步启动程序 / 快捷方式 / 文件夹 / URL / `shell:AppsFolder\...`
///
/// 绝不能在 GPUI 主线程直接调用 `ShellExecuteW`：启动 UWP / URI（如 `ms-settings:`）时
/// Windows Shell 会在当前线程开启嵌套 COM 消息循环，导致 GPUI `on_input` 借用期内重入 panic。
pub fn launch(target: &str, args: Option<&str>, admin: bool) -> bool {
    launch_with_options(target, args, None, admin, None)
}

/// 返回值仅表示是否提交成功，实际启动结果由后台线程回传。
pub fn launch_with_options(
    target: &str,
    args: Option<&str>,
    working_dir: Option<&str>,
    admin: bool,
    feedback: Option<(Sender<SystemEvent>, std::time::Instant)>,
) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let target_owned = expand_env_vars(target);
    let args_owned = args
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(expand_env_vars);
    let dir_owned = working_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(expand_env_vars);

    thread::Builder::new()
        .name("ShellLauncher".to_string())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            // 开始菜单快捷方式已被删除时改用备份（涉及磁盘访问，放在后台线程判断）
            let target_owned = crate::shortcut::resolve_target(&target_owned);
            let result = launch_blocking(
                &target_owned,
                args_owned.as_deref(),
                dir_owned.as_deref(),
                admin,
            );
            if let Err(reason) = &result {
                log_error(&format!("启动目标失败: {target_owned} ({reason})"));
            }
            if let Some((tx, shown_at)) = feedback {
                let _ = tx.send(SystemEvent::LaunchFinished {
                    shown_at,
                    target: target_owned,
                    result,
                });
            }
            unsafe {
                CoUninitialize();
            }
        })
        .is_ok()
}

/// 读取普通快捷方式保存的路径，不触发 Shell 的交互式查找或修复。
/// 虚拟目录、应用标识等没有文件路径的目标仍交给 Shell 处理。
fn shortcut_path(path: &Path) -> Option<String> {
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};

    if !path.extension()?.eq_ignore_ascii_case("lnk") {
        return None;
    }
    let file = to_wide(path.to_str()?);
    let mut buf = [0u16; 32768];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(file.as_ptr()), STGM_READ).ok()?;
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .ok()?;
    }
    let end = buf.iter().position(|&c| c == 0)?;
    Some(expand_env_vars(&String::from_utf16(&buf[..end]).ok()?))
}

/// 备份的 .lnk 可能仍在，但原程序已卸载。此时 Shell 可能接受请求却没有启动程序。
/// 只拒绝确定缺失的绝对路径，避免误拦 URL、系统命令和无法直接查询权限的目标。
fn check_launch_target(target: &str) -> Result<(), String> {
    let path = Path::new(target);
    let missing = |p: &Path| p.is_absolute() && matches!(p.try_exists(), Ok(false));
    if missing(path) || shortcut_path(path).is_some_and(|p| missing(Path::new(&p))) {
        return Err(tr::target_missing().into());
    }
    Ok(())
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use windows::Win32::System::Com::IPersistFile;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    #[test]
    fn shortcut_survives_but_program_was_removed() {
        let dir = std::env::temp_dir().join(format!("TileStart-link-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let exe = dir.join("测试程序.exe");
        let lnk = dir.join("测试程序.lnk");
        let exe = exe.to_str().unwrap();
        let lnk = lnk.to_str().unwrap();
        std::fs::write(exe, []).unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(PCWSTR(to_wide(exe).as_ptr())).unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            persist.Save(PCWSTR(to_wide(lnk).as_ptr()), true).unwrap();
        }
        let before = check_launch_target(lnk);
        std::fs::remove_file(exe).unwrap();
        let after = check_launch_target(lnk);
        unsafe { CoUninitialize() };
        std::fs::remove_file(lnk).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(before.is_ok());
        assert!(after.unwrap_err().contains(tr::target_missing()));
        assert!(check_launch_target(exe).is_err());
        assert!(check_launch_target(lnk).is_err());
    }

    #[test]
    fn shell_commands_and_urls_are_not_local_files() {
        for target in ["taskmgr.exe", "ms-clock:", "https://example.org", r"shell:AppsFolder\App"] {
            assert!(check_launch_target(target).is_ok());
        }
    }
}

/// 展开字符串中的 Windows `%VAR%` 环境变量（找不到对应变量时原样保留）
pub fn expand_env_vars(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = input[i + 1..].find('%') {
                let end = i + 1 + rel_end;
                let var_name = &input[i + 1..end];
                if !var_name.is_empty() {
                    if let Ok(val) = std::env::var(var_name) {
                        out.push_str(&val);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn launch_blocking(
    target: &str,
    args: Option<&str>,
    working_dir: Option<&str>,
    admin: bool,
) -> Result<(), String> {
    check_launch_target(target)?;
    unsafe {
        let verb = if admin { Some(to_wide("runas")) } else { None };
        let verb_ptr = verb
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());

        let (file_w, params_w, dir_w) = if target.to_ascii_lowercase().starts_with("shell:") {
            (to_wide("explorer.exe"), to_wide(target), Vec::new())
        } else {
            let custom_dir = working_dir
                .filter(|d| Path::new(d).is_dir())
                .map(to_wide);
            let auto_dir = Path::new(target)
                .parent()
                .filter(|p| p.exists())
                .and_then(|p| p.to_str())
                .map(to_wide);
            (
                to_wide(target),
                args.map(to_wide).unwrap_or_default(),
                custom_dir.or(auto_dir).unwrap_or_default(),
            )
        };

        let params_ptr = if params_w.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params_w.as_ptr())
        };
        let dir_ptr = if dir_w.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(dir_w.as_ptr())
        };

        let res = ShellExecuteW(
            None,
            verb_ptr,
            PCWSTR(file_w.as_ptr()),
            params_ptr,
            dir_ptr,
            SW_SHOWNORMAL,
        );
        let code = res.0 as isize;
        if code <= 32 {
            // 用户在 UAC 提权弹窗中点击「否」（ERROR_CANCELLED = 1223）不视为失败报错
            if GetLastError().0 == 1223 {
                return Ok(());
            }
            let reason = match code {
                2 => tr::file_missing(),
                3 => tr::folder_missing(),
                5 => tr::access_denied(),
                8 => tr::low_memory(),
                27 | 31 => tr::no_association(),
                _ => tr::invalid_target(),
            };
            return Err(tr::error_code(&reason, &code));
        }
        Ok(())
    }
}

/// 将文件移入回收站（同步轻量操作，供应用列表删除快捷方式使用）
pub fn move_to_recycle_bin(path: &str) -> bool {
    if !Path::new(path).exists() {
        return false;
    }
    // SHFileOperationW 的 pFrom 要求以双 '\0' 结尾
    let mut from_w: Vec<u16> = OsStr::new(path).encode_wide().collect();
    from_w.push(0);
    from_w.push(0);
    unsafe {
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from_w.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT).0 as u16,
            ..Default::default()
        };
        SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool()
    }
}

/// 在独立 STA 线程弹出系统现代文件夹选择框，选中后回调路径
pub fn pick_folder_async<F>(title: impl Into<String>, initial_dir: Option<String>, on_picked: F)
where
    F: FnOnce(String) + Send + 'static,
{
    let title = title.into();
    let _ = thread::Builder::new()
        .name("FolderPicker".to_string())
        .spawn(move || {
            if let Some(path) =
                open_file_dialog_blocking(&title, true, None, initial_dir.as_deref())
            {
                on_picked(path);
            }
        });
}

/// 在独立 STA 线程弹出系统现代图片文件选择框，选中后回调路径
pub fn pick_image_async<F>(title: impl Into<String>, initial_dir: Option<String>, on_picked: F)
where
    F: FnOnce(String) + Send + 'static,
{
    pick_file_async(
        title,
        tr::image_files(),
        "*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.webp",
        initial_dir,
        on_picked,
    );
}

/// 在独立 STA 线程弹出自定义过滤器的系统文件选择框（供浏览程序/图标等使用）
pub fn pick_file_async<F>(
    title: impl Into<String>,
    filter_name: impl Into<String>,
    filter_spec: impl Into<String>,
    initial_dir: Option<String>,
    on_picked: F,
) where
    F: FnOnce(String) + Send + 'static,
{
    let title = title.into();
    let filter_name = filter_name.into();
    let filter_spec = filter_spec.into();
    let _ = thread::Builder::new()
        .name("FilePicker".to_string())
        .spawn(move || {
            if let Some(path) = open_file_dialog_blocking(
                &title,
                false,
                Some((&filter_name, &filter_spec)),
                initial_dir.as_deref(),
            ) {
                on_picked(path);
            }
        });
}

fn open_file_dialog_blocking(
    title: &str,
    pick_folder: bool,
    filter: Option<(&str, &str)>,
    initial_dir: Option<&str>,
) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let mut opts = dialog.GetOptions().ok()?;
            opts |= FOS_FORCEFILESYSTEM;
            if pick_folder {
                opts |= FOS_PICKFOLDERS;
            } else {
                opts |= FOS_FILEMUSTEXIST;
                if let Some((fname, fspec)) = filter {
                    let spec_name = to_wide(fname);
                    let spec_pat = to_wide(fspec);
                    let all_name = to_wide(tr::all_files());
                    let all_pat = to_wide("*.*");
                    let filters = [
                        COMDLG_FILTERSPEC {
                            pszName: PCWSTR(spec_name.as_ptr()),
                            pszSpec: PCWSTR(spec_pat.as_ptr()),
                        },
                        COMDLG_FILTERSPEC {
                            pszName: PCWSTR(all_name.as_ptr()),
                            pszSpec: PCWSTR(all_pat.as_ptr()),
                        },
                    ];
                    let _ = dialog.SetFileTypes(&filters);
                }
            }
            let _ = dialog.SetOptions(opts);
            let title_w = to_wide(title);
            let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
            if let Some(dir) = initial_dir.filter(|d| Path::new(d).is_dir()) {
                let dir_w = to_wide(dir);
                if let Ok(item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_w.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&item);
                }
            }
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const _));
            s
        })();
        CoUninitialize();
        result
    }
}

/// 通过 Win32 `SHGetKnownFolderPath` 获取真实的系统已知文件夹路径（支持用户迁移到 D:/E: 盘或 OneDrive）
fn known_folder(id: &windows::core::GUID) -> Option<String> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.filter(|p| !p.trim().is_empty())
    }
}

pub fn user_profile_dir() -> String {
    known_folder(&FOLDERID_Profile)
        .or_else(|| std::env::var("USERPROFILE").ok())
        .unwrap_or_else(|| r"C:\Users".to_string())
}

pub fn documents_dir() -> String {
    known_folder(&FOLDERID_Documents).unwrap_or_else(|| format!(r"{}\Documents", user_profile_dir()))
}

pub fn pictures_dir() -> String {
    known_folder(&FOLDERID_Pictures).unwrap_or_else(|| format!(r"{}\Pictures", user_profile_dir()))
}

/// 在资源管理器中选中文件或目录
pub fn open_location(path: &str) {
    if Path::new(path).exists() {
        let arg = format!("/select,\"{path}\"");
        launch("explorer.exe", Some(&arg), false);
    }
}

/// 电源操作
pub fn power_lock() {
    let _ = std::process::Command::new("rundll32.exe")
        .args(["user32.dll,LockWorkStation"])
        .spawn();
}

pub fn power_sleep() {
    unsafe {
        let _ = SetSuspendState(false, false, false);
    }
}

/// 静默调用系统 `shutdown.exe`
///
/// `shutdown.exe` 是控制台程序，而本程序（release）是没有控制台的 GUI 进程，
/// 直接 spawn 时系统会为它新建一个终端窗口并一闪而过；
/// 必须带上 `CREATE_NO_WINDOW` 才不会出现窗口。
fn run_shutdown(args: &[&str]) {
    if let Err(err) = std::process::Command::new("shutdown.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
    {
        log_error(&format!("执行 shutdown.exe {args:?} 失败: {err}"));
    }
}

/// 注销当前用户
pub fn power_sign_out() {
    run_shutdown(&["/l"]);
}

/// 立即关机
pub fn power_shutdown() {
    run_shutdown(&["/s", "/t", "0"]);
}

/// 立即重启
pub fn power_restart() {
    run_shutdown(&["/r", "/t", "0"]);
}

/// 读取注册表 DWORD 值
fn read_hkcu_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    unsafe {
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut _ as *mut std::ffi::c_void),
            Some(&mut size),
        );
        if status.is_ok() { Some(data) } else { None }
    }
}

/// 系统 Windows 模式是否为浅色
pub fn system_is_light() -> bool {
    read_hkcu_dword(
        w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
        w!("SystemUsesLightTheme"),
    )
    .map(|v| v != 0)
    .unwrap_or(false)
}

/// 任务栏是否居中（Win11 默认居中）
pub fn is_taskbar_centered() -> bool {
    read_hkcu_dword(
        w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
        w!("TaskbarAl"),
    )
    .map(|v| v != 0)
    .unwrap_or(true)
}

/// 系统主题色（返回 0x00RRGGBB，默认 Win10/11 蓝 `#0078D7`）
pub fn system_accent_rgb() -> u32 {
    if let Some(abgr) = read_hkcu_dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor")) {
        let r = abgr & 0xFF;
        let g = (abgr >> 8) & 0xFF;
        let b = (abgr >> 16) & 0xFF;
        (r << 16) | (g << 8) | b
    } else {
        0x0078D7
    }
}

// ==================== 单实例守卫 ====================

/// 单实例守卫（持有 Mutex 直到进程退出）
pub struct SingleInstanceGuard {
    _mutex: HANDLE,
}

pub(super) const MUTEX_NAME: PCWSTR = w!("TileStart.SingleInstance.Mutex");

fn report_ipc_error(error: &dyn std::fmt::Display, background: bool) {
    log_error(&format!("TileStart 实例通信失败：{error}"));
    if background {
        return;
    }
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    tr::activate(&crate::config::ConfigStore::load().language);
    let message = to_wide(tr::ipc_failed());
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(message.as_ptr()), w!("TileStart"), MB_OK | MB_ICONERROR);
    }
}

/// 尝试获取单实例锁；若已有实例运行则返回 `None`
pub fn acquire_single_instance(
    tx: Sender<SystemEvent>,
    pin_arg: Option<&str>,
    open_settings: bool,
    background: bool,
) -> Option<SingleInstanceGuard> {
    unsafe {
        // 仅用互斥体的存在判断主实例，无需修改权限或取得所有权。
        let mutex = match CreateMutexExW(None, MUTEX_NAME, 0, SYNCHRONIZATION_SYNCHRONIZE.0) {
            Ok(handle) => handle,
            Err(e) => {
                report_ipc_error(&e, background);
                return None;
            }
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(mutex);
            let request = if let Some(path) = pin_arg {
                format!("PIN|{path}")
            } else if open_settings {
                "SETTINGS".to_owned()
            } else if !background {
                "SHOW".to_owned()
            } else {
                return None;
            };
            if let Err(e) = crate::win32::integration::send_ipc_line(&request) {
                report_ipc_error(&e, false);
            }
            return None;
        }
        if let Err(e) = crate::win32::integration::start_ipc_server(tx) {
            report_ipc_error(&e, background);
        }
        Some(SingleInstanceGuard { _mutex: mutex })
    }
}

// ==================== 原生托盘图标 + 全局快捷键 + 主题监听消息窗口 ====================

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_UPDATE_TRAY: u32 = WM_APP + 2;
const WM_UPDATE_HOTKEY: u32 = WM_APP + 3;
const WM_SHOW_BALLOON: u32 = WM_APP + 4;
/// Win32 托盘气泡被用户点击时的通知码（`NIN_BALLOONUSERCLICK = WM_USER + 5`）
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

const HOTKEY_ID: i32 = 0x5157;

struct TrayRuntime {
    tx: Sender<SystemEvent>,
    hwnd: AtomicIsize,
    tray_added: AtomicBool,
    want_tray: AtomicBool,
    hotkey_ok: AtomicBool,
    desired_hotkey: Mutex<String>,
    pending_balloon: Mutex<Option<(String, String)>>,
}

static TRAY_RT: OnceLock<TrayRuntime> = OnceLock::new();

/// 启动独立后台消息窗口，负责系统托盘图标、`RegisterHotKey` 全局快捷键与系统主题变更监听
pub fn start_tray_and_hotkey(tx: Sender<SystemEvent>, show_tray: bool, hotkey: String) {
    let rt = TRAY_RT.get_or_init(|| TrayRuntime {
        tx,
        hwnd: AtomicIsize::new(0),
        tray_added: AtomicBool::new(false),
        want_tray: AtomicBool::new(show_tray),
        hotkey_ok: AtomicBool::new(true),
        desired_hotkey: Mutex::new(hotkey.clone()),
        pending_balloon: Mutex::new(None),
    });
    rt.want_tray.store(show_tray, Ordering::Relaxed);
    *rt.desired_hotkey.lock() = hotkey;

    let _ = thread::Builder::new()
        .name("TrayAndHotkey".to_string())
        .spawn(run_tray_loop);
}

/// 动态显示或隐藏托盘图标（设置中心实时生效）
pub fn update_tray_visible(show: bool) {
    if let Some(rt) = TRAY_RT.get() {
        rt.want_tray.store(show, Ordering::Relaxed);
        let h = rt.hwnd.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(h as *mut std::ffi::c_void)),
                    WM_UPDATE_TRAY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

/// 动态重新注册全局快捷键（设置中心实时生效）
pub fn update_hotkey(hotkey: &str) {
    if let Some(rt) = TRAY_RT.get() {
        *rt.desired_hotkey.lock() = hotkey.to_string();
        let h = rt.hwnd.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(h as *mut std::ffi::c_void)),
                    WM_UPDATE_HOTKEY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

/// 当前全局快捷键是否已成功注册（无冲突）
pub fn is_hotkey_registered() -> bool {
    TRAY_RT
        .get()
        .map(|rt| rt.hotkey_ok.load(Ordering::Relaxed))
        .unwrap_or(true)
}

/// 发送一条托盘气泡提醒（例如发现新版本时提醒）
pub fn show_tray_balloon(title: &str, body: &str) {
    if let Some(rt) = TRAY_RT.get() {
        *rt.pending_balloon.lock() = Some((title.to_string(), body.to_string()));
        let h = rt.hwnd.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(h as *mut std::ffi::c_void)),
                    WM_SHOW_BALLOON,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

fn make_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: crate::win32::window_fx::load_app_icon(true),
        ..Default::default()
    };
    let tip = to_wide(tr::tray_tip());
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    nid
}

fn apply_tray_state(hwnd: HWND) {
    let Some(rt) = TRAY_RT.get() else { return };
    let want = rt.want_tray.load(Ordering::Relaxed);
    let added = rt.tray_added.load(Ordering::Relaxed);
    let nid = make_nid(hwnd);
    unsafe {
        if want && !added {
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                rt.tray_added.store(true, Ordering::Relaxed);
            }
        } else if want && added {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        } else if !want && added {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            rt.tray_added.store(false, Ordering::Relaxed);
        }
    }
}

fn apply_hotkey_state(hwnd: HWND) {
    let Some(rt) = TRAY_RT.get() else { return };
    let text = rt.desired_hotkey.lock().clone();
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        if text.trim().is_empty() {
            rt.hotkey_ok.store(true, Ordering::Relaxed);
            return;
        }
        if let Some((mods, vk)) = parse_hotkey(&text) {
            let ok = RegisterHotKey(Some(hwnd), HOTKEY_ID, mods | MOD_NOREPEAT, vk).is_ok();
            rt.hotkey_ok.store(ok, Ordering::Relaxed);
        } else {
            rt.hotkey_ok.store(false, Ordering::Relaxed);
        }
    }
}

fn apply_balloon(hwnd: HWND) {
    let Some(rt) = TRAY_RT.get() else { return };
    let Some((title, body)) = rt.pending_balloon.lock().take() else {
        return;
    };
    if !rt.tray_added.load(Ordering::Relaxed) {
        return;
    }
    let mut nid = make_nid(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    let title_w = to_wide(&title);
    let body_w = to_wide(&body);
    let tn = title_w.len().min(nid.szInfoTitle.len());
    let bn = body_w.len().min(nid.szInfo.len());
    nid.szInfoTitle[..tn].copy_from_slice(&title_w[..tn]);
    nid.szInfo[..bn].copy_from_slice(&body_w[..bn]);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn run_tray_loop() {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("TileStartRustTrayWindow");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("TileStart"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };

        if let Some(rt) = TRAY_RT.get() {
            rt.hwnd.store(hwnd.0 as isize, Ordering::Release);
        }

        apply_hotkey_state(hwnd);
        apply_tray_state(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(rt) = TRAY_RT.get() {
            if rt.tray_added.swap(false, Ordering::Relaxed) {
                let nid = make_nid(hwnd);
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY if w_param.0 as i32 == HOTKEY_ID => {
                if let Some(rt) = TRAY_RT.get() {
                    let _ = rt.tx.try_send(SystemEvent::HotkeyPressed);
                }
                return LRESULT(0);
            }
            WM_UPDATE_TRAY => {
                apply_tray_state(hwnd);
                return LRESULT(0);
            }
            WM_UPDATE_HOTKEY => {
                apply_hotkey_state(hwnd);
                return LRESULT(0);
            }
            WM_SHOW_BALLOON => {
                apply_balloon(hwnd);
                return LRESULT(0);
            }
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
                if let Some(rt) = TRAY_RT.get() {
                    let _ = rt.tx.try_send(SystemEvent::ThemeChanged);
                }
                return LRESULT(0);
            }
            WM_TRAY_ICON => {
                let ev = (l_param.0 & 0xFFFF) as u32;
                if let Some(rt) = TRAY_RT.get() {
                    if ev == WM_LBUTTONUP {
                        let _ = rt.tx.try_send(SystemEvent::TrayOpen);
                    } else if ev == WM_RBUTTONUP {
                        // 右键弹出 GPUI 现代托盘菜单，携带当前鼠标物理像素坐标
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let _ = rt.tx.try_send(SystemEvent::TrayContextMenu(pt.x, pt.y));
                    } else if ev == NIN_BALLOONUSERCLICK {
                        // 点击新版本更新气泡直接打开设置中心「关于」页
                        let _ = rt.tx.try_send(SystemEvent::OpenAbout);
                    }
                }
                return LRESULT(0);
            }
            WM_DESTROY => return LRESULT(0),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w_param, l_param)
    }
}

/// 解析类似 `"Ctrl+Alt+Z"` 的快捷键文本为 Win32 修饰符与虚拟键码
pub fn parse_hotkey(text: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let parts: Vec<&str> = text
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods = HOT_KEY_MODIFIERS(0);
    for &p in &parts[..parts.len() - 1] {
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            _ => return None,
        }
    }
    let key = parts[parts.len() - 1].to_ascii_uppercase();
    let vk: u32 = if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            b as u32
        } else {
            return None;
        }
    } else {
        match key.as_str() {
            "SPACE" => 0x20,
            "TAB" => 0x09,
            "RETURN" | "ENTER" => 0x0D,
            "ESCAPE" | "ESC" => 0x1B,
            "BACKSPACE" => 0x08,
            "DELETE" => 0x2E,
            "HOME" => 0x24,
            "END" => 0x23,
            "PAGEUP" => 0x21,
            "PAGEDOWN" => 0x22,
            "LEFT" => 0x25,
            "UP" => 0x26,
            "RIGHT" => 0x27,
            "DOWN" => 0x28,
            "F1" => 0x70,
            "F2" => 0x71,
            "F3" => 0x72,
            "F4" => 0x73,
            "F5" => 0x74,
            "F6" => 0x75,
            "F7" => 0x76,
            "F8" => 0x77,
            "F9" => 0x78,
            "F10" => 0x79,
            "F11" => 0x7A,
            "F12" => 0x7B,
            _ => return None,
        }
    };
    Some((mods, vk))
}
