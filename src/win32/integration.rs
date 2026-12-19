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
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_WRITE_DATA, PIPE_ACCESS_INBOUND, ReadFile,
    SECURITY_IDENTIFICATION, SYNCHRONIZE,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW, RegCloseKey,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR, w};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

const MAX_MESSAGE: usize = 128 * 1024;

/// 管道命名空间跨会话共享，因此名称也要区分用户和桌面会话。
fn ipc_endpoint() -> std::io::Result<(String, String, u32)> {
    let sid = current_user_sid().ok_or_else(|| std::io::Error::other("无法读取用户 SID"))?;
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session)? };
    Ok((format!(r"\\.\pipe\TileStart.{sid}.{session}"), sid, session))
}

/// 每次连接只发一条消息。主实例可能刚取得互斥锁、还没创建管道，短暂重试连接，
/// 写入后不重试，避免一次点击产生两块磁贴。
pub fn send_ipc_line(line: &str) -> std::io::Result<()> {
    send_to_pipe(&ipc_endpoint()?.0, line)
}

fn send_to_pipe(name: &str, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
    if line.len() > MAX_MESSAGE || parse_request(line).is_none() {
        return Err(std::io::Error::other("无效的 TileStart 请求"));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // GENERIC_WRITE 包含创建管道实例的权限。客户端只申请写数据与同步，
        // 并禁止管道服务端模拟调用者执行操作。
        match std::fs::OpenOptions::new()
            .access_mode((FILE_WRITE_DATA | SYNCHRONIZE).0)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(name)
        {
            Ok(mut file) => return file.write_all(line.as_bytes()),
            Err(e)
                if e.raw_os_error().is_some_and(|code| {
                    code as u32 == ERROR_FILE_NOT_FOUND.0 || code as u32 == ERROR_PIPE_BUSY.0
                }) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    }
}

fn parse_request(line: &str) -> Option<SystemEvent> {
    match line {
        "SHOW" => Some(SystemEvent::ShowRequested),
        "SETTINGS" => Some(SystemEvent::OpenSettings),
        _ => {
            let path = line.strip_prefix("PIN|")?;
            if path.contains(['\r', '\n', '\0', '|']) || !Path::new(path).is_absolute() {
                return None;
            }
            Some(SystemEvent::PinFromExternal(path.to_owned()))
        }
    }
}

/// 管理员进程的默认安全描述符会拒绝普通 Explorer。只给当前用户读取属性、写数据和同步权限，
/// 显式设为中等完整性，继续阻止低完整性进程写入。禁止远程连接和第二个服务端。
fn create_pipe(name: &str, sid: &str) -> std::io::Result<HANDLE> {
    // Windows 同步打开管道时还会检查 FILE_READ_ATTRIBUTES，缺少它会返回拒绝访问。
    let rights = (FILE_WRITE_DATA | SYNCHRONIZE | FILE_READ_ATTRIBUTES).0;
    let sddl = to_wide(&format!("D:P(A;;0x{rights:x};;;{sid})S:(ML;;NW;;;ME)"));
    let name = to_wide(name);
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let pipe = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            MAX_MESSAGE as u32,
            0,
            Some(&attrs),
        );
        let result = if pipe.is_invalid() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(pipe)
        };
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

fn receive_request(
    pipe: HANDLE,
    session: u32,
    buf: &mut [u8],
) -> std::io::Result<Option<SystemEvent>> {
    unsafe {
        if let Err(e) = ConnectNamedPipe(pipe, None) {
            // 客户端可能在 CreateNamedPipe 和 ConnectNamedPipe 之间已经连上，
            // 甚至已写完并关闭（ERROR_NO_DATA），此时仍要读出缓冲区中的消息。
            if e.code() != ERROR_PIPE_CONNECTED.to_hresult()
                && e.code() != ERROR_NO_DATA.to_hresult()
            {
                return Err(e.into());
            }
        }
        // 名称只负责路由，实际会话由内核核对，防止同一账号跨桌面发请求。
        let mut client_session = 0;
        GetNamedPipeClientSessionId(pipe, &mut client_session)?;
        if client_session != session {
            return Ok(None);
        }
        let mut read = 0;
        ReadFile(pipe, Some(buf), Some(&mut read), None)?;
        Ok(std::str::from_utf8(&buf[..read as usize])
            .ok()
            .and_then(parse_request))
    }
}

pub fn start_ipc_server(tx: Sender<SystemEvent>) -> std::io::Result<()> {
    let (name, sid, session) = ipc_endpoint()?;
    thread::Builder::new()
        .name("IpcPipeServer".to_string())
        .spawn(move || {
            let pipe = match create_pipe(&name, &sid) {
                Ok(pipe) => pipe,
                Err(e) => {
                    log_error(&format!("创建通信管道失败：{e}"));
                    return;
                }
            };
            let mut buf = vec![0; MAX_MESSAGE];
            loop {
                let request = receive_request(pipe, session, &mut buf);
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                }
                match request {
                    Ok(Some(event)) => {
                        if tx.send(event).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => log_error(&format!("读取通信管道失败：{e}")),
                }
            }
            unsafe {
                let _ = CloseHandle(pipe);
            }
        })?;
    Ok(())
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
pub(super) fn current_user_sid() -> Option<String> {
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

#[cfg(test)]
mod ipc_tests {
    use super::*;

    #[test]
    fn only_accept_single_known_requests() {
        for invalid in [
            "PIN|",
            "PIN|relative.exe",
            "PIN|C:\\a\nSETTINGS",
            "RUN|cmd.exe",
            "SHOW\0",
        ] {
            assert!(parse_request(invalid).is_none());
        }
    }

    #[test]
    fn local_pipe_delivers_multiple_requests() {
        let (base, sid, session) = ipc_endpoint().unwrap();
        let name = format!("{base}.test.{}", std::process::id());
        let pipe = create_pipe(&name, &sid).unwrap();
        assert!(create_pipe(&name, &sid).is_err());
        let mut buf = vec![0; MAX_MESSAGE];
        let mut round_trip = |line: &str| {
            let target = name.clone();
            let message = line.to_owned();
            let client = thread::spawn(move || send_to_pipe(&target, &message));
            let result = receive_request(pipe, session, &mut buf);
            unsafe { DisconnectNamedPipe(pipe).unwrap() };
            client.join().unwrap().unwrap();
            result.unwrap().unwrap()
        };
        for path in [
            r"D:\softtool\MenuStage\MenuStage.exe",
            r"C:\测试 目录\快捷方式.lnk",
            r"D:\",
        ] {
            assert!(matches!(round_trip(&format!("PIN|{path}")),
                SystemEvent::PinFromExternal(p) if p == path));
        }
        assert!(matches!(round_trip("SETTINGS"), SystemEvent::OpenSettings));
        assert!(matches!(round_trip("SHOW"), SystemEvent::ShowRequested));
        unsafe { CloseHandle(pipe).unwrap() };
    }
}
