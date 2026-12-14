//! 低级键盘 / 鼠标钩子与任务栏开始按钮定位
//!
//! 移植自 C# 版 `LowLevelHook.cs`、`WinKeyHook`、`StartButtonHook.cs`：
//! 1. 键盘钩子（WH_KEYBOARD_LL）和鼠标钩子（WH_MOUSE_LL）运行在独立高优先级消息循环线程上，
//!    避免 UI 渲染卡顿触发系统 `LowLevelHooksTimeout` 导致钩子被静默摘除，并每 10 秒热重挂一次。
//! 2. 单击 Win 键时注入未分配虚拟键 `0xE8` 打断系统开始菜单，同时放行 Win+E/Win+D 等组合键和 Shift+Win。
//! 3. 通过后台 MTA 线程调用 Windows UI Automation 查找所有显示器任务栏中的 `StartButton` 坐标并缓存，
//!    鼠标钩子回调中仅做 O(N) 矩形命中判断，绝不阻塞鼠标移动。

use crate::config::log_error;
use crate::win32::SystemEvent;
use crate::win32::monitors::{Rect32, handle_from_rect};
use crossbeam_channel::Sender;
use parking_lot::RwLock;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
    TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId,
    UIA_NamePropertyId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LWIN, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, FindWindowExW, GetMessageW, GetWindowThreadProcessId,
    HHOOK, IsWindow, IsWindowVisible, KBDLLHOOKSTRUCT, KillTimer, MSLLHOOKSTRUCT,
    MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{PCWSTR, w};

const VK_MASK: u16 = 0xE8;
/// `"TSKH"`：仅标识本程序自身 `SendInput` 注入的虚拟按键，兼容远程桌面注入的 Win 键
const SELF_INJECT_TAG: usize = 0x5453_4B48;
const REFRESH_MS: u32 = 10_000;

/// 全局钩子共享状态（Win32 钩子回调无用户数据指针，需通过静态上下文访问）
struct HookState {
    tx: Sender<SystemEvent>,
    take_over_win: AtomicBool,
    take_over_start_btn: AtomicBool,
    buttons: RwLock<Vec<Rect32>>,
    // 键盘状态机（仅在键盘钩子单线程内读写）
    win_down: AtomicBool,
    other_pressed: AtomicBool,
    // 鼠标状态机（仅在鼠标钩子单线程内读写）
    swallow_up: AtomicBool,
    // 钩子线程 ID 与当前 HHOOK 句柄（用于退出或 panic 时瞬间强制摘除钩子，绝不卡死鼠标）
    kb_thread_id: AtomicU32,
    mouse_thread_id: AtomicU32,
    kb_hook: AtomicIsize,
    mouse_hook: AtomicIsize,
    stop: AtomicBool,
}

static STATE: OnceLock<HookState> = OnceLock::new();

/// 启动键盘钩子、鼠标钩子与开始按钮定位后台线程
pub fn start_hooks(
    tx: Sender<SystemEvent>,
    take_over_win: bool,
    take_over_start_btn: bool,
) {
    let state = STATE.get_or_init(|| HookState {
        tx,
        take_over_win: AtomicBool::new(take_over_win),
        take_over_start_btn: AtomicBool::new(take_over_start_btn),
        buttons: RwLock::new(Vec::new()),
        win_down: AtomicBool::new(false),
        other_pressed: AtomicBool::new(false),
        swallow_up: AtomicBool::new(false),
        kb_thread_id: AtomicU32::new(0),
        mouse_thread_id: AtomicU32::new(0),
        kb_hook: AtomicIsize::new(0),
        mouse_hook: AtomicIsize::new(0),
        stop: AtomicBool::new(false),
    });
    state.take_over_win.store(take_over_win, Ordering::Relaxed);
    state
        .take_over_start_btn
        .store(take_over_start_btn, Ordering::Relaxed);

    // 1. 专用键盘钩子线程
    let _ = thread::Builder::new()
        .name("WinKeyHook".to_string())
        .spawn(|| run_hook_loop(WH_KEYBOARD_LL.0, keyboard_proc, true));

    // 2. 专用鼠标钩子线程
    let _ = thread::Builder::new()
        .name("StartButtonHook".to_string())
        .spawn(|| run_hook_loop(WH_MOUSE_LL.0, mouse_proc, false));

    // 3. 后台开始按钮定位线程（UI Automation）
    let _ = thread::Builder::new()
        .name("StartButtonLocator".to_string())
        .spawn(run_start_button_locator);
}

#[allow(dead_code)]
/// 动态开关 Win 键与开始按钮接管
pub fn set_enabled(take_over_win: bool, take_over_start_btn: bool) {
    if let Some(s) = STATE.get() {
        s.take_over_win.store(take_over_win, Ordering::Relaxed);
        s.take_over_start_btn
            .store(take_over_start_btn, Ordering::Relaxed);
    }
}

/// 查找指定显示器上缓存的任务栏开始按钮矩形
pub fn button_on_monitor(hmon: isize) -> Option<Rect32> {
    let s = STATE.get()?;
    let guard = s.buttons.read();
    for &r in guard.iter() {
        if handle_from_rect(r).0 as isize == hmon {
            return Some(r);
        }
    }
    None
}

/// 通知钩子线程退出并立即摘除所有低级钩子（可在 panic hook 中安全调用）
pub fn stop_hooks() {
    if let Some(s) = STATE.get() {
        s.stop.store(true, Ordering::Relaxed);
        unsafe {
            let kb_h = s.kb_hook.swap(0, Ordering::SeqCst);
            if kb_h != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(kb_h as *mut c_void));
            }
            let ms_h = s.mouse_hook.swap(0, Ordering::SeqCst);
            if ms_h != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(ms_h as *mut c_void));
            }
            let kb = s.kb_thread_id.load(Ordering::Relaxed);
            if kb != 0 {
                let _ = PostThreadMessageW(kb, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let ms = s.mouse_thread_id.load(Ordering::Relaxed);
            if ms != 0 {
                let _ = PostThreadMessageW(ms, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn run_hook_loop(
    hook_id: i32,
    proc: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT,
    is_kb: bool,
) {
    unsafe {
        let tid = GetCurrentThreadId();
        if let Some(s) = STATE.get() {
            if is_kb {
                s.kb_thread_id.store(tid, Ordering::Relaxed);
            } else {
                s.mouse_thread_id.store(tid, Ordering::Relaxed);
            }
        }
        // 建立消息队列，确保 WM_QUIT 能送达
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

        let install = |old: HHOOK| -> HHOOK {
            let hmod = GetModuleHandleW(None).ok().map(|h| h.into());
            let new_h = SetWindowsHookExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOWS_HOOK_ID(hook_id),
                Some(proc),
                hmod,
                0,
            );
            match new_h {
                Ok(h) if !h.0.is_null() => {
                    if let Some(s) = STATE.get() {
                        if is_kb {
                            s.kb_hook.store(h.0 as isize, Ordering::SeqCst);
                        } else {
                            s.mouse_hook.store(h.0 as isize, Ordering::SeqCst);
                        }
                    }
                    if !old.0.is_null() {
                        let _ = UnhookWindowsHookEx(old);
                    }
                    h
                }
                Err(e) => {
                    log_error(&format!("安装底层钩子({hook_id})失败: {e}"));
                    old
                }
                _ => old,
            }
        };

        let mut hhook = install(HHOOK::default());
        let timer = SetTimer(None, 0, REFRESH_MS, None);

        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
                hhook = install(hhook);
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        if !hhook.0.is_null() {
            let _ = UnhookWindowsHookEx(hhook);
        }
    }
}

unsafe extern "system" fn keyboard_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if n_code >= 0 {
        if let Some(s) = STATE.get() {
            let k = unsafe { *(l_param.0 as *const KBDLLHOOKSTRUCT) };
            // 仅放行本程序自身 SendInput 注入的按键，保留远程桌面等软件注入的 Win 键
            if k.dwExtraInfo != SELF_INJECT_TAG {
                let msg = w_param.0 as u32;
                let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
                let is_win = k.vkCode == VK_LWIN.0 as u32 || k.vkCode == VK_RWIN.0 as u32;

                if is_win {
                    if down && !s.win_down.load(Ordering::Relaxed) {
                        s.win_down.store(true, Ordering::Relaxed);
                        s.other_pressed.store(false, Ordering::Relaxed);
                    } else if up {
                        let tap = s.win_down.swap(false, Ordering::Relaxed)
                            && !s.other_pressed.load(Ordering::Relaxed);
                        let shift = unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) & 0x8000u16 as i16) != 0 };
                        if tap
                            && s.take_over_win.load(Ordering::Relaxed)
                            && !shift
                            && !is_system_start_menu_open()
                        {
                            // 注入掩码键 0xE8 按下+抬起，再补发 Win 抬起，阻止系统自带开始菜单弹出
                            let inputs = [
                                key_input(VK_MASK, false, false),
                                key_input(VK_MASK, true, false),
                                key_input(k.vkCode as u16, true, true),
                            ];
                            unsafe {
                                SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                            }
                            let _ = s.tx.try_send(SystemEvent::WinTapped);
                            return LRESULT(1);
                        }
                    }
                } else if down && s.win_down.load(Ordering::Relaxed) {
                    s.other_pressed.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, n_code, w_param, l_param) }
}

fn key_input(vk: u16, up: bool, extended: bool) -> INPUT {
    let mut flags = windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SELF_INJECT_TAG,
            },
        },
    }
}

unsafe extern "system" fn mouse_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    // 鼠标移动事件高频触发：零开销直接放行，绝不拖慢指针移动
    let msg = w_param.0 as u32;
    if n_code < 0 || msg == WM_MOUSEMOVE {
        return unsafe { CallNextHookEx(None, n_code, w_param, l_param) };
    }
    if let Some(s) = STATE.get() {
        if !s.stop.load(Ordering::Relaxed) {
            let m = unsafe { *(l_param.0 as *const MSLLHOOKSTRUCT) };

            // 不过滤 LLMHF_INJECTED：本程序不注入鼠标事件，保留注入点击以兼容远程桌面控制（如 UU 远程等）
            if msg == WM_LBUTTONDOWN {
                if s.take_over_start_btn.load(Ordering::Relaxed) {
                    let hit = {
                        let guard = s.buttons.read();
                        guard.iter().copied().find(|r| r.contains(m.pt.x, m.pt.y))
                    };
                    let shift =
                        unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) & 0x8000u16 as i16) != 0 };
                    if let Some(btn_rect) = hit {
                        if !shift && !is_system_start_menu_open() {
                            s.swallow_up.store(true, Ordering::Relaxed);
                            let _ = s.tx.try_send(SystemEvent::StartButtonClicked(btn_rect));
                            return LRESULT(1);
                        }
                    }
                }
                let _ = s.tx.try_send(SystemEvent::GlobalMouseDown(m.pt.x, m.pt.y));
            } else if msg == WM_LBUTTONUP && s.swallow_up.swap(false, Ordering::Relaxed) {
                return LRESULT(1);
            } else if msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN {
                let _ = s.tx.try_send(SystemEvent::GlobalMouseDown(m.pt.x, m.pt.y));
            }
        }
    }
    unsafe { CallNextHookEx(None, n_code, w_param, l_param) }
}

/// 判断 Windows 原生开始菜单当前是否处于打开状态
///
/// Win11 开始菜单是 `StartMenuExperienceHost.exe` 的 `Windows.UI.Core.CoreWindow`，
/// 平时被 DWM 隐身（cloaked != 0），打开时才取消隐身。
pub fn is_system_start_menu_open() -> bool {
    unsafe {
        let mut h = HWND::default();
        while let Ok(next) = FindWindowExW(
            None,
            if h.0.is_null() { None } else { Some(h) },
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        ) {
            if next.0.is_null() {
                break;
            }
            h = next;
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && process_exe_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("StartMenuExperienceHost.exe")) {
                if IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() {
                    let mut cloaked: i32 = 0;
                    let hr = DwmGetWindowAttribute(
                        h,
                        DWMWA_CLOAKED,
                        &mut cloaked as *mut _ as *mut c_void,
                        std::mem::size_of::<i32>() as u32,
                    );
                    if hr.is_ok() && cloaked == 0 {
                        return true;
                    }
                }
                return false;
            }
        }
        false
    }
}

fn process_exe_name(pid: u32) -> Option<String> {
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().map(|s| s.to_string())
    }
}

/// 后台定时扫描所有显示器任务栏（主屏 + 副屏）的 StartButton 坐标并写入缓存
///
/// 复用已缓存的 UIA 元素减少跨进程 COM 代理开销；若某任务栏的 AutomationId 不是 `"StartButton"`
///（例如部分 Win10/Win11 副屏任务栏差异），自动按 ClassName/Name 兜底查找。
fn run_start_button_locator() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let fast_until = Instant::now() + Duration::from_secs(120);

    let automation: Option<IUIAutomation> = unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    };

    if let Some(uia) = automation {
        let conds = build_start_button_conditions(&uia);
        let mut cache: std::collections::HashMap<isize, IUIAutomationElement> =
            std::collections::HashMap::new();

        while let Some(s) = STATE.get() {
            if s.stop.load(Ordering::Relaxed) {
                break;
            }
            let trays = taskbar_windows();
            let mut alive = std::collections::HashSet::new();
            let mut found = Vec::new();

            for tray in trays {
                let key = tray.0 as isize;
                alive.insert(key);
                unsafe {
                    if !IsWindowVisible(tray).as_bool() {
                        continue;
                    }
                }
                let rect = if let Some(el) = cache.get(&key) {
                    read_element_rect(el)
                } else {
                    None
                };

                let rect = match rect {
                    Some(r) => Some(r),
                    None => {
                        cache.remove(&key);
                        if let Some(el) = find_start_button(&uia, tray, &conds) {
                            let r = read_element_rect(&el);
                            cache.insert(key, el);
                            r
                        } else {
                            None
                        }
                    }
                };
                if let Some(r) = rect {
                    found.push(r);
                }
            }
            cache.retain(|k, _| alive.contains(k));

            {
                let mut guard = s.buttons.write();
                if *guard != found {
                    *guard = found;
                }
            }
            let empty = s.buttons.read().is_empty();
            let wait = if empty && Instant::now() < fast_until {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(2)
            };
            thread::sleep(wait);
        }
    }

    unsafe {
        CoUninitialize();
    }
}

fn build_start_button_conditions(uia: &IUIAutomation) -> Vec<IUIAutomationCondition> {
    let mut conds = Vec::new();
    unsafe {
        if let Ok(c) =
            uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("StartButton"))
        {
            conds.push(c);
        }
        if let Ok(c) = uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from("Start"))
        {
            conds.push(c);
        }
        if let Ok(c) = uia.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from("开始")) {
            conds.push(c);
        }
        if let Ok(c) = uia.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from("Start")) {
            conds.push(c);
        }
    }
    conds
}

fn find_start_button(
    uia: &IUIAutomation,
    tray: HWND,
    conds: &[IUIAutomationCondition],
) -> Option<IUIAutomationElement> {
    unsafe {
        let root = uia.ElementFromHandle(tray).ok()?;
        for cond in conds {
            if let Ok(el) = root.FindFirst(TreeScope_Descendants, cond) {
                if read_element_rect(&el).is_some() {
                    return Some(el);
                }
            }
        }
    }
    None
}

fn read_element_rect(el: &IUIAutomationElement) -> Option<Rect32> {
    unsafe {
        let r = el.CurrentBoundingRectangle().ok()?;
        if r.right > r.left && r.bottom > r.top {
            Some(Rect32::new(r.left, r.top, r.right, r.bottom))
        } else {
            None
        }
    }
}

fn taskbar_windows() -> Vec<HWND> {
    let mut list = Vec::new();
    unsafe {
        if let Ok(main) = FindWindowExW(None, None, w!("Shell_TrayWnd"), PCWSTR::null()) {
            if !main.0.is_null() {
                list.push(main);
            }
        }
        let mut prev = HWND::default();
        while let Ok(next) = FindWindowExW(
            None,
            if prev.0.is_null() { None } else { Some(prev) },
            w!("Shell_SecondaryTrayWnd"),
            PCWSTR::null(),
        ) {
            if next.0.is_null() {
                break;
            }
            list.push(next);
            prev = next;
        }
    }
    list
}
