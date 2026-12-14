//! 窗口 Win32 特效与生命周期控制
//!
//! 负责从 GPUI `Window` 提取原生 `HWND`，并施加：
//! - `WS_EX_TOOLWINDOW`（不在任务栏和 Alt+Tab 显示）
//! - `SetWindowCompositionAttribute` 亚克力毛玻璃背景
//! - Win11 原生圆角 / Win10 直角（`DWMWA_WINDOW_CORNER_PREFERENCE`）
//! - `ForceForeground` 强抢前台、精准物理像素定位与显隐切换

use crate::win32::monitors::Rect32;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_CLOAK, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, InvalidateRect, SetWindowRgn};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HICON, HWND_NOTOPMOST,
    HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDI_APPLICATION, IMAGE_ICON, IsWindowVisible,
    LR_DEFAULTCOLOR, LR_SHARED, LoadIconW, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON,
    SM_CYSMICON, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, ShowWindowAsync, WM_SETICON, WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{PCWSTR, s, w};

/// 进程启动时兜底声明 Per-Monitor V2 DPI 感知，确保多屏异构 DPI 下坐标与尺寸不被虚拟化
pub fn enable_per_monitor_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 从 GPUI `Window`（实现 `HasWindowHandle`）提取原生 Win32 `HWND`
pub fn hwnd_from_handle<W: HasWindowHandle>(w: &W) -> Option<HWND> {
    let handle = w.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// 从当前可执行文件内嵌资源（ID=1，由 `build.rs` 编译 `assets/app.ico` 嵌入）加载应用图标
///
/// `small = true` 按系统小图标尺寸（标题栏/托盘）加载，`false` 按大图标尺寸（任务栏/Alt+Tab）加载。
/// 使用 `LR_SHARED` 标志，返回的共享图标句柄无需手动销毁；若资源不可用（如单元测试）则回退默认图标。
pub fn load_app_icon(small: bool) -> HICON {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let (cx, cy) = if small {
            (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
        } else {
            (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
        };
        if let Ok(handle) = LoadImageW(
            Some(hinst),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            if !handle.0.is_null() {
                return HICON(handle.0);
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

/// 为原生窗口设置大小应用图标（同时生效于标题栏左上角、任务栏与 Alt+Tab 切换器）
pub fn apply_window_icon(hwnd: HWND) {
    unsafe {
        let small = load_app_icon(true);
        let big = load_app_icon(false);
        if !small.0.is_null() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
        if !big.0.is_null() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
        }
    }
}

/// 将窗口配置为无边框弹出工具窗（隐藏任务栏图标、去除标题栏、始终置顶）
pub fn configure_start_window(hwnd: HWND) {
    apply_window_icon(hwnd);
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let new_style = (style
            & !(WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0))
            | WS_POPUP.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let new_ex = (ex & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// 设置 Win11 圆角或 Win10 直角（同时设置 DWM 圆角属性与按目标尺寸和显示器 DPI 缩放的窗口区域，
/// 避免跨 DPI 切换或改变窗口宽度后亚克力毛玻璃按旧矩形溢出或裁切边缘）
pub fn set_corner_style(hwnd: HWND, win11_round: bool, scale: f64, width: i32, height: i32) {
    unsafe {
        let pref: DWM_WINDOW_CORNER_PREFERENCE = if win11_round {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        if !win11_round {
            let _ = SetWindowRgn(hwnd, None, true);
            return;
        }
        if width > 0 && height > 0 {
            let d = (16.0 * scale.max(0.5)).round() as i32;
            let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, d, d);
            if !rgn.0.is_null() {
                // SetWindowRgn 成功后区域句柄归系统所有；仅失败时手动释放
                if SetWindowRgn(hwnd, Some(rgn), true) == 0 {
                    let _ = DeleteObject(rgn.into());
                }
            }
        }
    }
}

/// DWM 隐身：窗口照常完成跨屏 DPI 切换与渲染，但不合成到屏幕上，消除跨屏闪动
pub fn set_cloaked(hwnd: HWND, cloaked: bool) {
    unsafe {
        let val: i32 = if cloaked { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            &val as *const _ as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

#[repr(C)]
struct AccentPolicy {
    accent_state: i32,
    accent_flags: i32,
    gradient_color: u32,
    animation_id: i32,
}

#[repr(C)]
struct WindowCompositionAttributeData {
    attribute: i32,
    data: *mut c_void,
    size_of_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttributeData) -> i32;

/// 开启或关闭窗口亚克力毛玻璃效果（`tint_abgr` 为 `0xAABBGGRR`）
pub fn set_acrylic(hwnd: HWND, enabled: bool, tint_abgr: u32) {
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        let Some(proc) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else {
            return;
        };
        let func: SetWindowCompositionAttributeFn = std::mem::transmute(proc);
        let mut policy = AccentPolicy {
            accent_state: if enabled { 4 } else { 0 }, // 4 = ACCENT_ENABLE_ACRYLICBLURBEHIND
            accent_flags: 2,
            gradient_color: tint_abgr,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttributeData {
            attribute: 19, // WCA_ACCENT_POLICY
            data: &mut policy as *mut _ as *mut c_void,
            size_of_data: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = func(hwnd, &mut data);
    }
}

/// 将窗口移动并缩放到目标显示器的指定物理像素矩形，显示、应用圆角/亚克力并置顶
///
/// 关键多屏跨 DPI 适配（对齐 C# `StartWindow.Place`）：
/// 窗口跨越不同 DPI 显示器（如 1.5x ↔ 1.0x）时，`gpui_platform_windows` 会在 `WM_DPICHANGED`
/// 中按系统建议矩形再次调用 `SetWindowPos` 改写窗口宽高和坐标。
/// 因此先 `DWMWA_CLOAK` 隐身 + `ShowWindow(SW_SHOW)` 触发 DPI 同步，再循环校验 `GetWindowRect`
/// 最多 3 次把精确矩形钉死，最后刷新圆角与亚克力并取消隐身。
pub fn place_and_show(
    hwnd: HWND,
    rect: Rect32,
    scale: f64,
    win11_round: bool,
    blur: bool,
    tint_abgr: u32,
    keep_cloaked: bool,
) {
    unsafe {
        set_cloaked(hwnd, true);
        let _ = ShowWindow(hwnd, SW_SHOW);

        for _ in 0..3 {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.l,
                rect.t,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if let Some(actual) = window_rect(hwnd) {
                if actual == rect {
                    break;
                }
            }
        }

        set_corner_style(hwnd, win11_round, scale, rect.width(), rect.height());
        set_acrylic(hwnd, blur, tint_abgr);
        let _ = InvalidateRect(Some(hwnd), None, false);
        // 跨 DPI 显示器时 GPUI 要在下一帧才按新缩放重新排版绘制：保持隐身，
        // 由调用方确认新缩放的一帧已绘制后再取消隐身，避免先露出旧缩放画面再重排
        if !keep_cloaked {
            set_cloaked(hwnd, false);
        }
        force_foreground(hwnd);
    }
}

/// 仅调整位置与大小（调用点已在 GPUI App 借用之外，同步定位并按目标尺寸刷新圆角）
pub fn place_only(hwnd: HWND, rect: Rect32, scale: f64, win11_round: bool) {
    unsafe {
        for _ in 0..2 {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.l,
                rect.t,
                rect.width(),
                rect.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Some(actual) = window_rect(hwnd) {
                if actual == rect {
                    break;
                }
            }
        }
        set_corner_style(hwnd, win11_round, scale, rect.width(), rect.height());
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 切换窗口置顶状态（置顶时排到所有置顶窗口最上方），不激活、不移动窗口
pub fn set_topmost(hwnd: HWND, on: bool) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// 异步隐藏开始屏幕窗口（避免 `ShowWindow` 同步触发 `WM_ACTIVATE`/`WM_KILLFOCUS` 导致 GPUI RefCell 重入）
pub fn hide_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

#[allow(dead_code)]
/// 窗口当前是否可见
pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// 获取窗口当前屏幕物理像素矩形
pub fn window_rect(hwnd: HWND) -> Option<Rect32> {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            Some(Rect32::new(r.left, r.top, r.right, r.bottom))
        } else {
            None
        }
    }
}

/// 强制将窗口设为前台（通过 AttachThreadInput 绕过 Windows 前台锁限制）
pub fn force_foreground(hwnd: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return;
        }
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return;
        }
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != me {
            let _ = AttachThreadInput(me, fg_thread, true);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(me, fg_thread, false);
        }
    }
}

/// 闲置时裁剪进程工作集内存
pub fn empty_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}
