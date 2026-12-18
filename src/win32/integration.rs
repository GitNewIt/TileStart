//! Windows 系统集成：开机自启、登录计划任务、资源管理器右键菜单、命名管道 IPC
//!
//! 1:1 移植自 C# 版 `AutoStart`、`LogonTask`、`ShellContextMenu` 与 `App` IPC 逻辑，
//! 全部仅操作当前用户（HKCU）与本地命名管道，无需管理员权限。

use crate::i18n as tr;
use crate::config::log_error;
use crate::win32::SystemEvent;
use crate::win32::shell::to_wide;
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW, RegCloseKey,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR, w};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 命名管道路径（与 C# 版 `TileStart.Ipc.Pipe` 保持兼容）
const IPC_PIPE_PATH: &str = r"\\.\pipe\TileStart.Ipc.Pipe";

pub const LOGON_START_ARG: &str = "--logon";
pub const LOGON_REMOVE_ARG: &str = "--remove-logon-task";

// ==================== 命令行参数解析与命名管道 IPC ====================

/// 从命令行参数中解析 `--pin <路径>`，并修正 Windows 对根目录 `"C:\"` 尾部转义引号问题
pub fn parse_pin_arg(args: &[String]) -> Option<String> {
    for i in 0..args.len().saturating_sub(1) {
        if args[i].eq_ignore_ascii_case("--pin") {
            let mut raw = args[i + 1].trim().to_string();
            // Windows 命令行中 "%1" 遇到根目录 C:\ 会变成 C:"
            if raw.ends_with('"') {
                let bytes = raw.as_bytes();
                if bytes.len() == 3 && bytes[1] == b':' {
                    raw = format!("{}\\", &raw[..2]);
                } else {
                    raw = raw.trim_end_matches('"').to_string();
                }
            }
            if !raw.trim().is_empty() {
                return Some(raw);
            }
        }
    }
    None
}

/// 通过命名管道向已在运行的实例发送单行命令（如 `PIN|<path>` 或 `SETTINGS`）
pub fn send_ipc_line(line: &str) -> bool {
    let pipe_w = to_wide(IPC_PIPE_PATH);
    let payload = format!("{line}\n");
    unsafe {
        let _ = WaitNamedPipeW(PCWSTR(pipe_w.as_ptr()), 2000);
        let Ok(handle) = CreateFileW(
            PCWSTR(pipe_w.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) else {
            return false;
        };
        let mut written = 0u32;
        let ok = WriteFile(handle, Some(payload.as_bytes()), Some(&mut written), None).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

/// 启动后台命名管道监听线程，接收外部进程转发的 `PIN|<path>` / `SETTINGS` 请求
pub fn start_ipc_server(tx: Sender<SystemEvent>) {
    let _ = thread::Builder::new()
        .name("IpcPipeServer".to_string())
        .spawn(move || {
            let pipe_w = to_wide(IPC_PIPE_PATH);
            loop {
                unsafe {
                    let handle = CreateNamedPipeW(
                        PCWSTR(pipe_w.as_ptr()),
                        PIPE_ACCESS_INBOUND,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        4,
                        4096,
                        4096,
                        0,
                        None,
                    );
                    if handle.is_invalid() {
                        thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }
                    // ConnectNamedPipe 返回 Ok 或 ERROR_PIPE_CONNECTED(535) 均表示已有客户端连接
                    let connected = ConnectNamedPipe(handle, None).is_ok()
                        || GetLastError().0 == 535;
                    if connected {
                        let mut buf = [0u8; 4096];
                        let mut data = Vec::new();
                        loop {
                            let mut read = 0u32;
                            if ReadFile(handle, Some(&mut buf), Some(&mut read), None).is_err()
                                || read == 0
                            {
                                break;
                            }
                            data.extend_from_slice(&buf[..read as usize]);
                            if data.len() > 32 * 1024 {
                                break;
                            }
                        }
                        if let Ok(text) = String::from_utf8(data) {
                            for line in text.lines() {
                                let line = line.trim();
                                if let Some(path) = line.strip_prefix("PIN|") {
                                    let p = path.trim();
                                    if !p.is_empty() {
                                        let _ = tx.try_send(SystemEvent::PinFromExternal(
                                            p.to_string(),
                                        ));
                                    }
                                } else if line == "SETTINGS" {
                                    let _ = tx.try_send(SystemEvent::OpenSettings);
                                }
                            }
                        }
                    }
                    let _ = DisconnectNamedPipe(handle);
                    let _ = CloseHandle(handle);
                }
            }
        });
}

// ==================== 注册表通用读写辅助 ====================

fn read_hkcu_string(subkey: &str, value_name: Option<&str>) -> Option<String> {
    let sub_w = to_wide(subkey);
    let val_w = value_name.map(to_wide);
    let val_ptr = val_w
        .as_ref()
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());
    unsafe {
        let mut size: u32 = 0;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            val_ptr,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if status.is_err() || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status2 = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            val_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if status2.is_err() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

fn read_hkcu_binary(subkey: &str, value_name: &str) -> Option<Vec<u8>> {
    let sub_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    unsafe {
        let mut size: u32 = 0;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut size),
        );
        if status.is_err() || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let status2 = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if status2.is_ok() { Some(buf) } else { None }
    }
}

fn write_hkcu_string(subkey: &str, value_name: Option<&str>, data: &str) -> bool {
    let sub_w = to_wide(subkey);
    let val_w = value_name.map(to_wide);
    let val_ptr = val_w
        .as_ref()
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());
    let data_w = to_wide(data);
    let bytes =
        unsafe { std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2) };
    unsafe {
        let mut hkey = Default::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_err()
        {
            return false;
        }
        let ok = RegSetValueExW(hkey, val_ptr, None, REG_SZ, Some(bytes)).is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

fn delete_hkcu_value(subkey: &str, value_name: &str) {
    let sub_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            None,
            KEY_SET_VALUE | KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn delete_hkcu_tree(subkey: &str) {
    let sub_w = to_wide(subkey);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
    }
}

fn current_exe_str() -> Option<String> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
}

// ==================== 开机自动启动（HKCU\Run + 登录计划任务） ====================

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const AUTOSTART_NAME: &str = "TileStart";

fn autostart_command() -> Option<String> {
    current_exe_str().map(|exe| format!("\"{exe}\" --background"))
}

/// 开机自动启动是否已启用（以 HKCU\Run 项为唯一开关依据）
pub fn is_autostart_enabled() -> bool {
    read_hkcu_string(RUN_KEY, Some(AUTOSTART_NAME)).is_some()
}

/// 启动项存在且未在任务管理器 / 系统设置中被禁用
pub fn is_autostart_active() -> bool {
    if !is_autostart_enabled() {
        return false;
    }
    if let Some(bytes) = read_hkcu_binary(STARTUP_APPROVED_KEY, AUTOSTART_NAME) {
        if let Some(&first) = bytes.first() {
            return (first & 1) == 0;
        }
    }
    true
}

/// 启动项是否指向当前这份可执行程序（避免开发版改写安装版的计划任务）
pub fn is_autostart_owned_by_this_exe() -> bool {
    let Some(cmd) = autostart_command() else {
        return false;
    };
    read_hkcu_string(RUN_KEY, Some(AUTOSTART_NAME))
        .is_some_and(|v| v.eq_ignore_ascii_case(&cmd))
}

/// 开启或关闭开机自动启动，并异步同步登录计划任务
pub fn set_autostart_enabled(enabled: bool) {
    if enabled {
        if let Some(cmd) = autostart_command() {
            let _ = write_hkcu_string(RUN_KEY, Some(AUTOSTART_NAME), &cmd);
        }
    } else {
        delete_hkcu_value(RUN_KEY, AUTOSTART_NAME);
    }
    sync_logon_task_async();
}

/// 获取当前 Windows 登录用户的 SID 字符串（如 `S-1-5-21-...`）
fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_str = PWSTR::null();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_str).is_err() || sid_str.is_null() {
            return None;
        }
        let s = sid_str.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(sid_str.0 as *mut c_void)));
        s
    }
}

fn logon_task_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn run_schtasks(args: &[&str]) -> (i32, String) {
    let sys_dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let exe = Path::new(&sys_dir).join("System32").join("schtasks.exe");
    match Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) => {
            let code = out.status.code().unwrap_or(-1);
            let mut txt = String::from_utf8_lossy(&out.stdout).into_owned();
            txt.push_str(&String::from_utf8_lossy(&out.stderr));
            (code, txt)
        }
        Err(e) => (-1, e.to_string()),
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 后台异步同步登录计划任务（与 C# `LogonTask.Sync` 对齐）
pub fn sync_logon_task_async() {
    let _ = thread::Builder::new()
        .name("LogonTaskSync".to_string())
        .spawn(sync_logon_task_blocking);
}

pub fn sync_logon_task_blocking() {
    let _guard = logon_task_lock().lock();
    let Some(sid) = current_user_sid() else {
        return;
    };
    let task_name = format!("TileStart-{sid}");
    let (code, xml) = run_schtasks(&["/Query", "/TN", &task_name, "/XML"]);
    let exists = code == 0;

    if !is_autostart_active() {
        if exists {
            let _ = run_schtasks(&["/Delete", "/TN", &task_name, "/F"]);
        }
        return;
    }
    if !is_autostart_owned_by_this_exe() {
        return;
    }
    let Some(exe) = current_exe_str() else {
        return;
    };
    let escaped_exe = escape_xml(&exe);
    if exists && xml.to_ascii_lowercase().contains(&escaped_exe.to_ascii_lowercase()) {
        return;
    }

    let task_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>登录时立即启动 TileStart</Description></RegistrationInfo>
  <Triggers><LogonTrigger><UserId>{sid}</UserId></LogonTrigger></Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{escaped_exe}</Command><Arguments>--background {LOGON_START_ARG}</Arguments></Exec>
  </Actions>
</Task>"#
    );

    let temp_file = std::env::temp_dir().join(format!("tilestart_task_{}.xml", std::process::id()));
    // schtasks /XML 需要 UTF-16LE 带 BOM
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for u in task_xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&temp_file, utf16_bytes).is_ok() {
        if let Some(tf_str) = temp_file.to_str() {
            let (c, out) = run_schtasks(&["/Create", "/TN", &task_name, "/XML", tf_str, "/F"]);
            if c != 0 {
                log_error(&format!("创建登录计划任务失败（{c}）：{out}"));
            }
        }
        let _ = std::fs::remove_file(&temp_file);
    }
}

/// 删除登录计划任务（供 `--remove-logon-task` 或禁用时调用）
pub fn remove_logon_task() {
    let _guard = logon_task_lock().lock();
    if let Some(sid) = current_user_sid() {
        let task_name = format!("TileStart-{sid}");
        let _ = run_schtasks(&["/Delete", "/TN", &task_name, "/F"]);
    }
}

// ==================== 资源管理器右键菜单（HKCU，无需管理员权限） ====================

/// 仅更新已启用的菜单标题，不重新注册命令或改变程序路径。
pub fn refresh_context_label() {
    if is_context_menu_enabled() {
        for sub in CTX_SUBKEYS {
            if read_hkcu_string(sub, None).as_deref() != Some(tr::pin_verb()) {
                write_hkcu_string(sub, None, tr::pin_verb());
            }
        }
    }
}

const CTX_SUBKEYS: [&str; 3] = [
    r"Software\Classes\exefile\shell\TileStartPin",
    r"Software\Classes\lnkfile\shell\TileStartPin",
    r"Software\Classes\Directory\shell\TileStartPin",
];

/// 检查右键菜单「固定到 TileStart 开始屏幕」是否已注册
pub fn is_context_menu_enabled() -> bool {
    CTX_SUBKEYS.iter().all(|sub| {
        let cmd_key = format!(r"{sub}\command");
        read_hkcu_string(&cmd_key, None).is_some_and(|s| !s.trim().is_empty())
    })
}

/// 开启或关闭资源管理器右键菜单「固定到 TileStart 开始屏幕」
pub fn set_context_menu_enabled(enabled: bool) -> bool {
    if enabled {
        let Some(exe) = current_exe_str() else {
            return false;
        };
        let icon = format!("\"{exe}\",0");
        let cmd = format!("\"{exe}\" --pin \"%1\"");
        for sub in CTX_SUBKEYS {
            if !write_hkcu_string(sub, None, tr::pin_verb()) {
                return false;
            }
            let _ = write_hkcu_string(sub, Some("Icon"), &icon);
            let cmd_key = format!(r"{sub}\command");
            if !write_hkcu_string(&cmd_key, None, &cmd) {
                return false;
            }
        }
        true
    } else {
        for sub in CTX_SUBKEYS {
            delete_hkcu_tree(sub);
        }
        true
    }
}

/// 防止编译未使用的 w! 警告（预留扩展）
#[allow(dead_code)]
fn _keep_w_import() {
    let _ = w!("");
}
