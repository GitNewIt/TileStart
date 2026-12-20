//! 主程序权限切换。原实例保留单实例锁，直到新实例确认用户和权限均正确。
use super::SystemEvent;
use super::integration::current_user_sid;
use super::shell::{MUTEX_NAME, to_wide};
use crate::config::{ConfigStore, log_error, new_tile_id};
use crossbeam_channel::Sender;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError, HANDLE};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Environment::GetCommandLineW;
use windows::Win32::System::Threading::{CreateMutexExW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, IsUserAnAdmin,
    PathGetArgsW, SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH,
    ShellExecuteW, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{BSTR, Interface, Owned, PCWSTR, w};

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

fn exists(name: PCWSTR) -> bool {
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name)
            .map(|handle| Owned::new(handle))
            .is_ok()
    }
}

fn reserve(name: PCWSTR) -> Option<Owned<HANDLE>> {
    unsafe {
        let lock = Owned::new(CreateMutexExW(None, name, 0, SYNCHRONIZATION_SYNCHRONIZE.0).ok()?);
        (GetLastError() != ERROR_ALREADY_EXISTS).then_some(lock)
    }
}

fn wait_for(condition: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !condition() {
        if start.elapsed() >= Duration::from_secs(10) {
            return false;
        }
        thread::sleep(Duration::from_millis(30));
    }
    true
}

// 只允许重启当前二进制。启动参数作为独立参数传给 Shell，不经过命令解释器。
fn elevate(args: PCWSTR) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let wide: Vec<_> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let result = ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(wide.as_ptr()),
            args,
            None,
            SW_SHOWNORMAL,
        );
        if result.0 as isize > 32 {
            Ok(true)
        } else if GetLastError() == ERROR_CANCELLED {
            Ok(false)
        } else {
            Err(format!("ShellExecuteW: {}", result.0 as isize))
        }
    }
}

// 从桌面取得 Explorer 的 Shell 对象，让桌面用户启动普通实例。
// 直接在管理员进程里 CreateProcess 会继承当前权限，导致开关关闭后仍为管理员。
fn launch_from_desktop(args: &str) -> windows::core::Result<()> {
    let exe = std::env::current_exe()?;
    let file = BSTR::from_wide(&exe.as_os_str().encode_wide().collect::<Vec<_>>());
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let desktop = windows.FindWindowSW(
            &VARIANT::from(0i32),
            &empty,
            SWC_DESKTOP,
            &mut 0,
            SWFO_NEEDDISPATCH,
        )?;
        let provider: IServiceProvider = desktop.cast()?;
        let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
        let view: IShellFolderViewDual = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = view.Application()?.cast()?;
        shell.ShellExecute(&file, &VARIANT::from(args), &empty, &empty, &empty)
    }
}

const HANDOFF: &str = "--settings-handoff=";

fn ready_name(id: &str, enabled: bool) -> Option<Vec<u16>> {
    let sid = current_user_sid()?;
    Some(to_wide(&format!("TileStart.Ready.{sid}.{id}.{enabled}")))
}

/// 新实例通过会话内的临时互斥体报告实际权限。若用户在 UAC 中选择了其他账号，
/// SID 不同，原进程不会交出配置，也不会退出。
pub fn prepare_start(args: &[String], background: bool) -> bool {
    if let Some(id) = args.iter().find_map(|arg| arg.strip_prefix(HANDOFF)) {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) || !exists(MUTEX_NAME) {
            return false;
        }
        let Some(name) = ready_name(id, is_admin()) else {
            return false;
        };
        let Some(_ready) = reserve(PCWSTR(name.as_ptr())) else {
            return false;
        };
        return wait_for(|| !exists(MUTEX_NAME));
    }
    // 已有实例时仍走原有 IPC，避免每次右键固定或唤醒都出现 UAC。
    if exists(MUTEX_NAME) || is_admin() || !ConfigStore::load().run_as_admin {
        return true;
    }
    // 登录任务与 Run 项可能同时触发，避免重复申请权限。
    let Some(_prompt) = reserve(w!("TileStart.ElevationPrompt")) else {
        return !background && wait_for(|| exists(MUTEX_NAME));
    };
    if exists(MUTEX_NAME) {
        return true;
    }
    // 保留原始命令行中的路径引号、反斜杠和 --pin 等参数。
    let params = unsafe { PathGetArgsW(GetCommandLineW()) };
    match elevate(PCWSTR(params.0)) {
        Ok(started) => !started,
        Err(error) => {
            log_error(&error);
            true
        }
    }
}

static SWITCHING: AtomicBool = AtomicBool::new(false);

/// 只在新进程确认就绪后提交设置。用户拒绝授权时保留原进程和开关。
pub fn restart(enabled: bool, tx: Sender<SystemEvent>) {
    if SWITCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    thread::spawn(move || {
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok();
        let result = result.map_err(|e| e.to_string()).and_then(|_| {
            let result = start_replacement(enabled);
            unsafe { CoUninitialize() };
            result
        });
        match result {
            Ok(true) => {
                let _ = tx.send(SystemEvent::AdminRestartReady(enabled));
            }
            Ok(false) => SWITCHING.store(false, Ordering::Release),
            Err(error) => {
                log_error(&format!("切换 TileStart 权限失败: {error}"));
                let message = to_wide(crate::i18n::admin_restart_failed());
                unsafe {
                    let _ = MessageBoxW(
                        None,
                        PCWSTR(message.as_ptr()),
                        w!("TileStart"),
                        MB_OK | MB_ICONERROR,
                    );
                }
                SWITCHING.store(false, Ordering::Release);
            }
        }
    });
}

fn start_replacement(enabled: bool) -> Result<bool, String> {
    let id = new_tile_id();
    let name = ready_name(&id, enabled).ok_or("无法读取当前用户 SID")?;
    let args = format!("--settings {HANDOFF}{id}");
    if enabled {
        if !elevate(PCWSTR(to_wide(&args).as_ptr()))? {
            return Ok(false);
        }
    } else {
        launch_from_desktop(&args).map_err(|e| e.to_string())?;
    }
    if !wait_for(|| exists(PCWSTR(name.as_ptr()))) {
        return Err("等待新实例确认权限超时".into());
    }
    if !enabled {
        super::integration::restore_normal_logon()?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn application_privilege_is_opt_in_and_independent_of_tiles() {
        let mut cfg: AppConfig =
            serde_json::from_str(r#"{"Groups":[{"Tiles":[{"RunAsAdmin":true}]}]}"#).unwrap();
        assert!(!cfg.run_as_admin);
        assert!(cfg.groups[0].tiles[0].run_as_admin);
        cfg.run_as_admin = true;
        cfg.groups[0].tiles[0].run_as_admin = false;
        let loaded: AppConfig = serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert!(loaded.run_as_admin);
        assert!(!loaded.groups[0].tiles[0].run_as_admin);
    }

    #[test]
    fn handoff_requires_matching_privilege_and_a_live_instance() {
        let id = new_tile_id();
        let expected = ready_name(&id, true).unwrap();
        let wrong = ready_name(&id, false).unwrap();
        let name = PCWSTR(expected.as_ptr());
        let guard = reserve(name).unwrap();
        assert!(exists(name));
        assert!(!exists(PCWSTR(wrong.as_ptr())));
        assert!(reserve(name).is_none());
        drop(guard);
        assert!(!exists(name));
    }

    #[test]
    fn malformed_handoff_cannot_start_a_new_instance() {
        assert!(!prepare_start(&[format!("{HANDOFF}bad")], false));
    }
}
