//! 应用内更新检查、下载、SHA-256 校验与静默覆写安装
//!
//! 1:1 移植自 C# 版 `Updater.cs` 与 `AppInfo`：
//! - 全部使用 Windows 原生 `WinHTTP`（自动遵循系统代理与系统受信任证书）与 `BCrypt` SHA-256，
//!   无需引入庞大 TLS/HTTP 第三方依赖，保持二进制轻巧。
//! - 检测程序目录是否存在 `unins*.exe` 判断安装版或便携版，检测 HKLM 卸载表判断 AllUsers 安装。
//! - 状态由线程安全的 `Arc<Mutex<UpdaterSnapshot>>` 管理，关闭设置窗口不影响后台下载进度。

use crate::i18n as tr;
use crate::config::log_error;
use crate::win32::shell::{launch, to_wide};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CUSTOM,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::{PCWSTR, PWSTR, w};

pub const REPO_URL: &str = "https://github.com/GitNewIt/TileStart";
pub const RELEASES_URL: &str = "https://github.com/GitNewIt/TileStart/releases";
/// 随每个版本发布的更新信息文件（由 `build.ps1` 生成），字段与 GitHub API 的发布信息一致。
/// 走普通下载地址，不受 GitHub API 每个 IP 每小时 60 次的限制
const LATEST_MANIFEST: &str =
    "https://github.com/GitNewIt/TileStart/releases/latest/download/latest.json";
/// 更新信息文件缺失或无法读取时的后备接口
const LATEST_API: &str = "https://api.github.com/repos/GitNewIt/TileStart/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/GitNewIt/TileStart/releases/download/";
const SETUP_SUFFIX: &str = "-win-x64-setup.exe";

/// 当前版本号（三段 `major.minor.patch`）
pub fn current_version() -> (u32, u32, u32) {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((2, 0, 0))
}

pub fn current_version_str() -> String {
    let (a, b, c) = current_version();
    format!("{a}.{b}.{c}")
}

pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.').map(|p| {
        let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok()
    });
    let major = parts.next()??;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 是否为安装包安装（同目录存在 Inno Setup 生成的 `unins*.exe`）；便携版返回 `false`
pub fn is_installed() -> bool {
    let dir = exe_dir();
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("unins") && name.ends_with(".exe") {
            return true;
        }
    }
    false
}

/// 是否为所有用户安装（HKLM 存在安装记录且路径匹配）
pub fn is_all_users_install() -> bool {
    let sub = to_wide(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C1E7F0A-3B52-4E8D-9A41-2F7D5C8B1E93}_is1",
    );
    let val = to_wide("InstallLocation");
    unsafe {
        let mut size = 0u32;
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_err()
            || size < 2
        {
            return false;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
        .is_err()
        {
            return false;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let reg_dir = String::from_utf16_lossy(&buf[..end])
            .trim_end_matches(['\\', '/'])
            .to_string();
        let cur_dir = exe_dir()
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        reg_dir.eq_ignore_ascii_case(&cur_dir)
    }
}

fn download_dir() -> PathBuf {
    std::env::temp_dir().join("TileStart-Update")
}

/// 清理上次更新遗留的临时安装包
pub fn clean_up_downloads() {
    let dir = download_dir();
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Installing,
    Failed,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: (u32, u32, u32),
    pub version_str: String,
    pub page_url: String,
    pub setup_url: Option<String>,
    pub sha256: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct UpdaterSnapshot {
    pub state: UpdateState,
    pub latest: Option<UpdateInfo>,
    pub progress: f32,
    pub error: Option<String>,
}

impl Default for UpdaterSnapshot {
    fn default() -> Self {
        Self {
            state: UpdateState::Idle,
            latest: None,
            progress: 0.0,
            error: None,
        }
    }
}

impl UpdaterSnapshot {
    pub fn is_busy(&self) -> bool {
        matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading | UpdateState::Installing
        )
    }

    pub fn can_install(&self) -> bool {
        is_installed()
            && self
                .latest
                .as_ref()
                .is_some_and(|i| i.setup_url.is_some() && i.sha256.is_some())
    }
}

/// 线程安全共享更新器
#[derive(Clone)]
pub struct Updater {
    inner: Arc<Mutex<UpdaterSnapshot>>,
    cancel_flag: Arc<AtomicBool>,
}

impl Updater {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(UpdaterSnapshot::default())),
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> UpdaterSnapshot {
        self.inner.lock().clone()
    }

    /// 异步检查 GitHub 最新版本（`silent=true` 时失败保持原状态，不报错）
    pub fn check_async(&self, silent: bool, on_available: Option<Box<dyn FnOnce(UpdateInfo) + Send>>) {
        let before = {
            let mut st = self.inner.lock();
            if st.is_busy() {
                return;
            }
            let b = st.state;
            st.error = None;
            st.state = UpdateState::Checking;
            b
        };
        let inner = Arc::clone(&self.inner);
        let _ = thread::Builder::new()
            .name("UpdateChecker".to_string())
            .spawn(move || match fetch_latest_release() {
                Ok(info) => {
                    let newer = info.version > current_version();
                    let mut st = inner.lock();
                    if newer {
                        st.latest = Some(info.clone());
                        st.state = UpdateState::Available;
                        drop(st);
                        if let Some(cb) = on_available {
                            cb(info);
                        }
                    } else {
                        st.latest = None;
                        st.state = UpdateState::UpToDate;
                    }
                }
                Err(err) => {
                    let mut st = inner.lock();
                    if silent {
                        st.state = before;
                    } else {
                        log_error(&format!("检查更新失败: {err}"));
                        st.error = Some(err);
                        st.state = UpdateState::Failed;
                    }
                }
            });
    }

    /// 异步下载安装包、校验 SHA-256 并以 Inno Setup 静默覆写安装
    pub fn install_async(&self, before_install: Box<dyn FnOnce() + Send>) {
        let info = {
            let mut st = self.inner.lock();
            if st.is_busy() || !st.can_install() {
                return;
            }
            let Some(latest) = st.latest.clone() else {
                return;
            };
            st.error = None;
            st.progress = 0.0;
            st.state = UpdateState::Downloading;
            latest
        };
        self.cancel_flag.store(false, Ordering::SeqCst);

        let inner = Arc::clone(&self.inner);
        let cancel = Arc::clone(&self.cancel_flag);
        let _ = thread::Builder::new()
            .name("UpdateInstaller".to_string())
            .spawn(move || {
                let downloaded = download_and_verify(&info, &cancel, |pct| {
                    let mut st = inner.lock();
                    st.progress = pct;
                });

                let setup_path = match downloaded {
                    Ok(p) => p,
                    Err(err) => {
                        let mut st = inner.lock();
                        if !cancel.load(Ordering::SeqCst) {
                            log_error(&format!("下载更新失败: {err}"));
                            st.error = Some(err);
                        }
                        st.state = UpdateState::Available;
                        return;
                    }
                };

                {
                    let mut st = inner.lock();
                    st.state = UpdateState::Installing;
                    st.progress = 100.0;
                }
                before_install();

                let scope_flag = if is_all_users_install() {
                    "/ALLUSERS"
                } else {
                    "/CURRENTUSER"
                };
                let install_dir = exe_dir().to_string_lossy().trim_end_matches(['\\', '/']).to_string();
                let args = format!(
                    "/SILENT /SP- /NORESTART /UPDATE=1 /MERGETASKS=\"!autostart\" {scope_flag} /DIR=\"{install_dir}\""
                );
                if let Some(p_str) = setup_path.to_str() {
                    launch(p_str, Some(&args), is_all_users_install());
                } else {
                    let mut st = inner.lock();
                    st.error = Some(tr::installer_path().to_string());
                    st.state = UpdateState::Available;
                }
            });
    }

    pub fn cancel_download(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }
}

// ==================== WinHTTP 实现（零外部依赖） ====================

struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
    secure: bool,
}

fn crack_url(url: &str) -> Result<ParsedUrl, String> {
    let url_w = to_wide(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|e| tr::invalid_url(&e))?;
    }
    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let secure = comps.nScheme == windows::Win32::Networking::WinHttp::WINHTTP_INTERNET_SCHEME(2); // INTERNET_SCHEME_HTTPS = 2
    let port = comps.nPort;
    Ok(ParsedUrl {
        host,
        port,
        path: if path.is_empty() { "/".to_string() } else { path },
        secure,
    })
}

/// 查询最新版本：优先读取更新信息文件，不可用时再请求 GitHub API
fn fetch_latest_release() -> Result<UpdateInfo, String> {
    match fetch_release(LATEST_MANIFEST, None) {
        // 缺少安装包地址或校验值就无法一键更新，此时同样改用 API
        Ok(info) if info.setup_url.is_some() && info.sha256.is_some() => return Ok(info),
        Ok(_) => log_error("更新信息文件不完整，改用 GitHub API"),
        Err(err) => log_error(&format!("读取更新信息文件失败，改用 GitHub API: {err}")),
    }
    fetch_release(LATEST_API, Some("Accept: application/vnd.github+json\r\n"))
}

fn fetch_release(url: &str, extra_headers: Option<&str>) -> Result<UpdateInfo, String> {
    let body = winhttp_get_bytes(url, extra_headers)?;
    let json_text = String::from_utf8(body).map_err(|_| tr::invalid_encoding().to_string())?;
    parse_release_json(&json_text)
}

fn parse_release_json(json: &str) -> Result<UpdateInfo, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| tr::release_parse(&e))?;
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| tr::missing_tag().to_string())?;
    let version = parse_version(tag).ok_or_else(|| tr::invalid_version(&tag))?;
    let version_str = format!("{}.{}.{}", version.0, version.1, version.2);

    let mut setup_url = None;
    let mut sha256 = None;
    let mut size = 0u64;

    if let Some(assets) = v.get("assets").and_then(|a| a.as_array()) {
        for asset in assets {
            let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !name.to_ascii_lowercase().ends_with(SETUP_SUFFIX) {
                continue;
            }
            let link = asset
                .get("browser_download_url")
                .and_then(|u| u.as_str())
                .unwrap_or("");
            if !link
                .to_ascii_lowercase()
                .starts_with(&DOWNLOAD_PREFIX.to_ascii_lowercase())
            {
                continue;
            }
            setup_url = Some(link.to_string());
            size = asset.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
            if let Some(digest) = asset.get("digest").and_then(|d| d.as_str()) {
                if let Some(hex) = digest.strip_prefix("sha256:") {
                    sha256 = Some(hex.to_string());
                }
            }
            break;
        }
    }

    Ok(UpdateInfo {
        version,
        version_str,
        page_url: format!("{RELEASES_URL}/tag/{tag}"),
        setup_url,
        sha256,
        size,
    })
}

/// 读取数值型响应头，不存在时返回 `None`
unsafe fn query_number_header(req: *mut c_void, name: PCWSTR) -> Option<u32> {
    let mut value: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CUSTOM | WINHTTP_QUERY_FLAG_NUMBER,
            name,
            Some(&mut value as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()?;
    }
    Some(value)
}

/// GitHub API 次数用完时返回恢复时间（Unix 秒），其他错误返回 `None`
unsafe fn rate_limit_reset(req: *mut c_void, status: u32) -> Option<u32> {
    unsafe {
        if !matches!(status, 403 | 429)
            || query_number_header(req, w!("X-RateLimit-Remaining")) != Some(0)
        {
            return None;
        }
        query_number_header(req, w!("X-RateLimit-Reset"))
    }
}

/// 请求失败时显示给用户的说明；限流时给出本地时间的恢复时刻
fn http_error_message(status: u32, reset: Option<u32>) -> String {
    match reset.and_then(|secs| chrono::DateTime::from_timestamp(secs as i64, 0)) {
        // 恢复时刻带秒，向后取整到分钟，避免用户按提示时间重试时仍未恢复
        Some(at) => {
            let at = at + chrono::Duration::seconds(59);
            tr::rate_limited(&at.with_timezone(&chrono::Local).format("%H:%M"))
        }
        None => tr::http_error(&status),
    }
}

fn winhttp_get_bytes(url: &str, extra_headers: Option<&str>) -> Result<Vec<u8>, String> {
    let parsed = crack_url(url)?;
    let ua = to_wide(&format!("TileStart/{}", current_version_str()));
    let host_w = to_wide(&parsed.host);
    let path_w = to_wide(&parsed.path);
    let headers_w = extra_headers.map(to_wide);

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(tr::http_init().to_string());
        }
        let _ = WinHttpSetTimeouts(session, 15_000, 15_000, 30_000, 30_000);
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(session),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );

        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), parsed.port, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(tr::connect_failed().to_string());
        }

        let flags = if parsed.secure {
            WINHTTP_FLAG_SECURE
        } else {
            Default::default()
        };
        let req = WinHttpOpenRequest(
            conn,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(tr::request_init().to_string());
        }

        let headers_slice = headers_w
            .as_ref()
            .map(|h| &h[..h.len().saturating_sub(1)]);
        let send_res = WinHttpSendRequest(req, headers_slice, None, 0, 0, 0)
            .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()));
        if let Err(e) = send_res {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(tr::request_failed(&e));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if status >= 400 {
            let reset = rate_limit_reset(req, status);
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(http_error_message(status, reset));
        }

        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                break;
            }
            let mut chunk = vec![0u8; avail.min(64 * 1024) as usize];
            let mut read = 0u32;
            if WinHttpReadData(
                req,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut read,
            )
            .is_err()
                || read == 0
            {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
        Ok(out)
    }
}

fn download_and_verify<F>(
    info: &UpdateInfo,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(f32),
{
    let setup_url = info
        .setup_url
        .as_deref()
        .ok_or_else(|| tr::missing_url().to_string())?;
    let expected_sha = info
        .sha256
        .as_deref()
        .ok_or_else(|| tr::missing_hash().to_string())?;

    let dir = download_dir();
    fs::create_dir_all(&dir).map_err(|e| tr::download_dir(&e))?;
    let final_path = dir.join(format!("TileStart-{}-setup.exe", info.version_str));

    // 若之前已下载完成且校验通过则直接复用（例如用户上次取消了 UAC）
    if final_path.exists() && file_sha256_matches(&final_path, expected_sha).unwrap_or(false) {
        on_progress(100.0);
        return Ok(final_path);
    }

    let part_path = dir.join(format!("TileStart-{}-setup.exe.part", info.version_str));
    let parsed = crack_url(setup_url)?;
    let ua = to_wide(&format!("TileStart/{}", current_version_str()));
    let host_w = to_wide(&parsed.host);
    let path_w = to_wide(&parsed.path);

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(tr::download_init().to_string());
        }
        let _ = WinHttpSetTimeouts(session, 15_000, 15_000, 30_000, 30_000);
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(session),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );

        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), parsed.port, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(tr::download_server().to_string());
        }

        let flags = if parsed.secure {
            WINHTTP_FLAG_SECURE
        } else {
            Default::default()
        };
        let req = WinHttpOpenRequest(
            conn,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(tr::download_request().to_string());
        }

        let send_res = WinHttpSendRequest(req, None, None, 0, 0, 0)
            .and_then(|_| WinHttpReceiveResponse(req, std::ptr::null_mut()));
        if let Err(e) = send_res {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(tr::download_connection(&e));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if status >= 400 {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(tr::download_failed(&status));
        }

        let mut content_len: u32 = 0;
        let mut cl_size = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut c_void),
            &mut cl_size,
            std::ptr::null_mut(),
        );
        let total = if info.size > 0 {
            info.size
        } else {
            content_len as u64
        };

        let mut file = File::create(&part_path).map_err(|e| {
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            tr::temp_file(&e)
        })?;

        let mut done: u64 = 0;
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(file);
                let _ = fs::remove_file(&part_path);
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err(tr::download_cancelled().to_string());
            }
            let mut read = 0u32;
            if WinHttpReadData(
                req,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
            )
            .is_err()
            {
                drop(file);
                let _ = fs::remove_file(&part_path);
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err(tr::download_interrupted().to_string());
            }
            if read == 0 {
                break;
            }
            if let Err(e) = file.write_all(&buf[..read as usize]) {
                drop(file);
                let _ = fs::remove_file(&part_path);
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err(tr::write_failed(&e));
            }
            done += read as u64;
            if info.size > 0 && done > info.size {
                drop(file);
                let _ = fs::remove_file(&part_path);
                let _ = WinHttpCloseHandle(req);
                let _ = WinHttpCloseHandle(conn);
                let _ = WinHttpCloseHandle(session);
                return Err(tr::size_mismatch().to_string());
            }
            if total > 0 {
                on_progress(((done as f64 / total as f64) * 100.0).min(100.0) as f32);
            }
        }

        let _ = file.flush();
        drop(file);
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
    }

    if !file_sha256_matches(&part_path, expected_sha)? {
        let _ = fs::remove_file(&part_path);
        return Err(tr::hash_mismatch().to_string());
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path).map_err(|e| tr::save_failed(&e))?;
    on_progress(100.0);
    Ok(final_path)
}

/// 使用 Windows 原生 `BCrypt` 计算文件 SHA-256 并与期望十六进制字符串比对
fn file_sha256_matches(path: &Path, expected_hex: &str) -> Result<bool, String> {
    let mut f = File::open(path).map_err(|e| tr::verify_open(&e))?;
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, PCWSTR::null(), Default::default())
            .ok()
            .map_err(|e| tr::hash_init(&e))?;
        let mut hash = BCRYPT_HASH_HANDLE::default();
        let create_res = BCryptCreateHash(alg, &mut hash, None, None, 0).ok();
        if let Err(e) = create_res {
            let _ = BCryptCloseAlgorithmProvider(alg, 0);
            return Err(tr::hash_handle(&e));
        }

        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let n = match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = BCryptDestroyHash(hash);
                    let _ = BCryptCloseAlgorithmProvider(alg, 0);
                    return Err(tr::read_failed(&e));
                }
            };
            if let Err(e) = BCryptHashData(hash, &buf[..n], 0).ok() {
                let _ = BCryptDestroyHash(hash);
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
                return Err(tr::hash_failed(&e));
            }
        }

        let mut digest = [0u8; 32];
        let fin = BCryptFinishHash(hash, &mut digest, 0).ok();
        let _ = BCryptDestroyHash(hash);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        fin.map_err(|e| tr::hash_finish(&e))?;

        let mut actual_hex = String::with_capacity(64);
        for b in digest {
            actual_hex.push_str(&format!("{b:02x}"));
        }
        Ok(actual_hex.eq_ignore_ascii_case(expected_hex.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_parse_and_compare() {
        assert_eq!(parse_version("v1.3.2"), Some((1, 3, 2)));
        assert_eq!(parse_version("1.4"), Some((1, 4, 0)));
        assert!(parse_version("v1.4.0") > parse_version("1.3.2"));
    }

    #[test]
    fn manifest_provides_everything_needed_to_install() {
        // 与 build.ps1 生成的内容保持一致
        let info = parse_release_json(
            r#"{"tag_name":"v9.8.7","assets":[{"name":"TileStart-9.8.7-win-x64-setup.exe",
            "browser_download_url":"https://github.com/GitNewIt/TileStart/releases/download/v9.8.7/TileStart-9.8.7-win-x64-setup.exe",
            "size":123,"digest":"sha256:abc"}]}"#,
        )
        .unwrap();
        assert_eq!(info.version, (9, 8, 7));
        assert!(info.setup_url.unwrap().ends_with("/v9.8.7/TileStart-9.8.7-win-x64-setup.exe"));
        assert_eq!(info.sha256.as_deref(), Some("abc"));
        assert_eq!(info.size, 123);
    }

    #[test]
    fn rate_limit_message_rounds_reset_time_up() {
        let time = |secs: i64| {
            let at = chrono::DateTime::from_timestamp(secs, 0).unwrap();
            at.with_timezone(&chrono::Local).format("%H:%M").to_string()
        };
        // 12:00:41 恢复时提示 12:01，整分恢复时不多加一分钟
        assert!(http_error_message(403, Some(1_700_006_441)).contains(&time(1_700_006_460)));
        assert!(http_error_message(403, Some(1_700_006_460)).contains(&time(1_700_006_460)));
        assert!(http_error_message(403, None).contains("403"));
    }

    /// 访问真实的 GitHub，需手动运行：`cargo test online -- --ignored --nocapture`
    #[test]
    #[ignore = "需要联网"]
    fn online_latest_release_is_installable() {
        let manifest = fetch_release(LATEST_MANIFEST, None);
        println!("更新信息文件: {manifest:?}");
        let info = fetch_latest_release().unwrap();
        println!("最终结果: {info:?}");
        assert!(info.sha256.is_some());
        // 用同类地址下载安装包，确认能跟随 latest/download 的多次跳转
        let name = info.setup_url.unwrap().rsplit('/').next().unwrap().to_string();
        let url = format!("{RELEASES_URL}/latest/download/{name}");
        assert_eq!(winhttp_get_bytes(&url, None).unwrap().len() as u64, info.size);
    }

    #[test]
    fn test_bcrypt_sha256_empty_and_known() {
        let tmp = std::env::temp_dir().join("tilestart_sha_test.bin");
        fs::write(&tmp, b"hello world").unwrap();
        // sha256("hello world") = b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9
        let ok = file_sha256_matches(
            &tmp,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9",
        )
        .unwrap();
        let _ = fs::remove_file(&tmp);
        assert!(ok);
    }
}
