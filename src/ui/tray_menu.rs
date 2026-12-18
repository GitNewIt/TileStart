//! 现代系统托盘右键菜单窗口（GPUI 独立无边框浮窗）
//!
//! 视觉完全对齐开始屏幕内部右键菜单与 C# 原版：
//! - 自动跟随配置与系统深浅色模式、Win11 圆角 / Win10 直角与主题色
//! - 统一使用 Fluent Icons 矢量图标，发现新版本时在「关于与更新…」项高亮提示版本号
//! - 支持多屏异构 DPI 精准定位防裁切，失焦 / 点击外部 / 按 Esc 自动关闭

use crate::i18n as tr;
use crate::config::AppConfig;
use crate::ui::start_view::fluent_icon;
use crate::ui::theme::ThemePalette;
use crate::updater::Updater;
use crate::win32::SystemEvent;
use crate::win32::monitors::{self, Rect32};
use crate::win32::window_fx;
use crossbeam_channel::Sender;
use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Render, SharedString, Size, StatefulInteractiveElement, Styled,
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowHandle, WindowKind, WindowOptions, div, prelude::*, px,
};
use parking_lot::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};

/// 托盘菜单逻辑宽度（DIP）
const MENU_WIDTH: f32 = 208.0;
/// 托盘菜单逻辑高度（DIP）：6 项×32 + 2 条分隔线×7 + 7 个间隙×1 + 上下内边距 10 + 边框 2 = 225，取 226 留余量
const MENU_HEIGHT: f32 = 226.0;

static TRAY_MENU_WINDOW: OnceLock<Mutex<Option<WindowHandle<TrayMenuView>>>> = OnceLock::new();
static TRAY_MENU_HWND: AtomicIsize = AtomicIsize::new(0);

fn window_slot() -> &'static Mutex<Option<WindowHandle<TrayMenuView>>> {
    TRAY_MENU_WINDOW.get_or_init(|| Mutex::new(None))
}

/// 托盘菜单当前是否已打开；若打开返回其原生句柄
pub fn tray_menu_hwnd() -> Option<HWND> {
    match TRAY_MENU_HWND.load(Ordering::Relaxed) {
        0 => None,
        raw => Some(HWND(raw as *mut std::ffi::c_void)),
    }
}

/// 若托盘菜单正处于打开状态且全局点击坐标 `(x, y)` 落在菜单矩形之外，则立即关闭菜单
pub fn close_if_outside(x: i32, y: i32, cx: &mut App) {
    let Some(hwnd) = tray_menu_hwnd() else {
        return;
    };
    if let Some(rect) = window_fx::window_rect(hwnd) {
        if rect.contains(x, y) {
            return;
        }
    }
    close_tray_menu(cx);
}

/// 立即关闭当前已打开的托盘菜单窗口（若存在）
pub fn close_tray_menu(cx: &mut App) {
    let handle = window_slot().lock().take();
    TRAY_MENU_HWND.store(0, Ordering::Relaxed);
    if let Some(h) = handle {
        let _ = h.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
}

/// 在鼠标物理坐标 `(cursor_x, cursor_y)` 附近切换/弹出 GPUI 现代托盘右键菜单
pub fn toggle_or_open_tray_menu(
    cursor_x: i32,
    cursor_y: i32,
    cfg: AppConfig,
    event_tx: Sender<SystemEvent>,
    updater: Updater,
    cx: &mut App,
) {
    // 已打开时再次右键直接收起，与原版行为一致
    if let Some(existing) = window_slot().lock().take() {
        TRAY_MENU_HWND.store(0, Ordering::Relaxed);
        let closed = existing
            .update(cx, |_, window, _| {
                window.remove_window();
            })
            .is_ok();
        if closed {
            return;
        }
    }

    let theme = ThemePalette::from_config(&cfg);
    let monitor = unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: cursor_x,
                y: cursor_y,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        monitors::from_handle(hmon)
    };
    let target_rect = compute_tray_menu_rect(cursor_x, cursor_y, monitor.bounds, monitor.scale);
    let latest_version = updater.snapshot().latest.map(|info| info.version_str);

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            Size::new(px(MENU_WIDTH), px(MENU_HEIGHT)),
            cx,
        ))),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    };

    let open_task = cx.open_window(options, move |window, cx| {
        cx.new(|cx| {
            TrayMenuView::new(
                theme,
                event_tx,
                latest_version,
                target_rect,
                monitor.scale,
                window,
                cx,
            )
        })
    });

    cx.spawn(async move |cx| {
        if let Ok(handle) = open_task.await {
            *window_slot().lock() = Some(handle);
            let hwnd_opt = cx.update(|app| {
                handle
                    .update(app, |view, _, _| view.hwnd)
                    .ok()
                    .flatten()
            });

            // 脱离 GPUI 借用后执行原生窗口定位、圆角与强抢前台，避免 WM_ACTIVATE 重入
            if let Some(hwnd) = hwnd_opt {
                window_fx::configure_start_window(hwnd);
                window_fx::place_and_show(
                    hwnd,
                    target_rect,
                    monitor.scale,
                    theme.win11_round,
                    false,
                    0,
                    false,
                );
            }
        }
    })
    .detach();
}

/// 根据鼠标点击物理坐标、所在显示器边界与 DPI 缩放比，计算不越界的菜单物理像素矩形
///
/// 托盘通常位于任务栏右下角，因此优先在鼠标左上方展开；若左侧或上方空间不足则自动翻转到右侧或下方。
fn compute_tray_menu_rect(cursor_x: i32, cursor_y: i32, bounds: Rect32, scale: f64) -> Rect32 {
    let s = scale.max(0.5);
    let pw = (MENU_WIDTH as f64 * s).round() as i32;
    let ph = (MENU_HEIGHT as f64 * s).round() as i32;
    let margin = (6.0 * s).round() as i32;

    let min_x = bounds.l + margin;
    let max_x = (bounds.r - margin - pw).max(min_x);
    let raw_x = if cursor_x - pw >= min_x {
        cursor_x - pw
    } else {
        cursor_x
    };
    let x = raw_x.clamp(min_x, max_x);

    let min_y = bounds.t + margin;
    let max_y = (bounds.b - margin - ph).max(min_y);
    let raw_y = if cursor_y - ph >= min_y {
        cursor_y - ph
    } else {
        cursor_y
    };
    let y = raw_y.clamp(min_y, max_y);

    Rect32::new(x, y, x + pw, y + ph)
}

struct TrayMenuView {
    theme: ThemePalette,
    event_tx: Sender<SystemEvent>,
    latest_version: Option<String>,
    focus_handle: FocusHandle,
    hwnd: Option<HWND>,
    opened_at: Instant,
    _activation_sub: Subscription,
    _target_rect: Rect32,
    _scale: f64,
}

impl Drop for TrayMenuView {
    fn drop(&mut self) {
        if let Some(h) = self.hwnd {
            let _ = TRAY_MENU_HWND.compare_exchange(
                h.0 as isize,
                0,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        *window_slot().lock() = None;
    }
}

impl TrayMenuView {
    fn new(
        theme: ThemePalette,
        event_tx: Sender<SystemEvent>,
        latest_version: Option<String>,
        target_rect: Rect32,
        scale: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = window_fx::hwnd_from_handle(window);
        if let Some(h) = hwnd {
            TRAY_MENU_HWND.store(h.0 as isize, Ordering::Relaxed);
        }
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        // 失去窗口焦点后自动关闭（留 120ms 保护窗，避免刚弹出切前台瞬间误关）
        let activation_sub = cx.observe_window_activation(window, |this, window, _cx| {
            if !window.is_window_active() && this.opened_at.elapsed() > Duration::from_millis(120) {
                window.remove_window();
            }
        });

        Self {
            theme,
            event_tx,
            latest_version,
            focus_handle,
            hwnd,
            opened_at: Instant::now(),
            _activation_sub: activation_sub,
            _target_rect: target_rect,
            _scale: scale,
        }
    }

    fn trigger(&self, event: SystemEvent, window: &mut Window) {
        window.remove_window();
        let _ = self.event_tx.try_send(event);
    }

    fn render_item(
        &self,
        id: &'static str,
        glyph: &'static str,
        label: impl Into<SharedString>,
        accent_icon: bool,
        event: SystemEvent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let item_radius = if t.win11_round { 5.0 } else { 0.0 };
        let icon_color = if accent_icon { t.accent } else { t.fg };

        div()
            .id(id)
            .w_full()
            .h(px(32.0))
            .px(px(10.0))
            .rounded(px(item_radius))
            .flex()
            .items_center()
            .gap(px(10.0))
            .text_size(px(13.0))
            .text_color(t.fg)
            .cursor_pointer()
            .hover(move |s| s.bg(t.menu_hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, _| {
                this.trigger(event.clone(), window);
            }))
            .child(
                div()
                    .w(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(fluent_icon(glyph, 14.0, icon_color)),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label.into()),
            )
    }

    fn render_sep(&self) -> impl IntoElement {
        div()
            .w_full()
            .h(px(1.0))
            .my(px(3.0))
            .mx(px(6.0))
            .bg(self.theme.menu_border)
    }
}

impl Focusable for TrayMenuView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TrayMenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let radius = if t.win11_round { 8.0 } else { 0.0 };
        let (about_glyph, about_label, has_update) = match &self.latest_version {
            Some(ver) => ("\u{E896}", tr::tray_update(&ver), true),
            None => ("\u{E946}", tr::about_updates().to_string(), false),
        };

        div()
            .id("tray-menu-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .p(px(5.0))
            .rounded(px(radius))
            .bg(t.menu_bg)
            .border_1()
            .border_color(t.menu_border)
            .flex()
            .flex_col()
            .gap(px(1.0))
            .font_family("Microsoft YaHei UI")
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, _| {
                if ev.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .child(self.render_item(
                "tray-open",
                "\u{ECA5}",
                tr::open_start(),
                false,
                SystemEvent::TrayOpen,
                cx,
            ))
            .child(self.render_sep())
            .child(self.render_item(
                "tray-settings",
                "\u{E713}",
                tr::open_settings(),
                false,
                SystemEvent::OpenSettings,
                cx,
            ))
            .child(self.render_item(
                "tray-refresh",
                "\u{E72C}",
                tr::refresh_apps(),
                false,
                SystemEvent::TrayRefresh,
                cx,
            ))
            .child(self.render_item(
                "tray-cfg-dir",
                "\u{E838}",
                tr::config_folder(),
                false,
                SystemEvent::TrayOpenConfigDir,
                cx,
            ))
            .child(self.render_item(
                "tray-about",
                about_glyph,
                about_label,
                has_update,
                SystemEvent::OpenAbout,
                cx,
            ))
            .child(self.render_sep())
            .child(self.render_item(
                "tray-exit",
                "\u{E7E8}",
                tr::exit(),
                false,
                SystemEvent::TrayExit,
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_tray_menu_rect_clamps_in_bounds() {
        // 常规右下角托盘：2560x1600, 1.5x DPI，鼠标在 (2400, 1560)
        let bounds = Rect32::new(0, 0, 2560, 1600);
        let r = compute_tray_menu_rect(2400, 1560, bounds, 1.5);
        assert_eq!(r.width(), (MENU_WIDTH as f64 * 1.5).round() as i32);
        assert_eq!(r.height(), (MENU_HEIGHT as f64 * 1.5).round() as i32);
        assert!(r.l >= bounds.l && r.r <= bounds.r);
        assert!(r.t >= bounds.t && r.b <= bounds.b);
        // 应向左上展开，右边缘贴鼠标横坐标
        assert_eq!(r.r, 2400);
        assert_eq!(r.b, 1560);

        // 左上角极端坐标：自动向右下方翻转不越界
        let r_tl = compute_tray_menu_rect(10, 10, bounds, 1.0);
        assert!(r_tl.l >= bounds.l + 6);
        assert!(r_tl.t >= bounds.t + 6);
        assert!(r_tl.r <= bounds.r - 6);
        assert!(r_tl.b <= bounds.b - 6);
    }
}
