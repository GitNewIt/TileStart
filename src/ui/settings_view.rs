//! 独立设置中心窗口（方案 B：Win11 左侧导航分类 + 右侧卡片区 + 底部固定操作栏）
//!
//! 完整覆盖 C# 版 `SettingsWindow` 的全部配置项：
//! - 常规：开机自启、资源管理器右键菜单、固定后自动打开、托盘图标、Win 键与开始按钮接管、全局快捷键录制
//! - 位置：对齐方式、Win 键目标显示器、与任务栏间距
//! - 外观：Win11/Win10 风格、颜色模式、背景色板与自定义 HEX、不透明度、左侧栏按钮、亚克力模糊、
//!   背景图片（选择/清除/填充/不透明度）、磁贴样式、磁贴大小、图标布局、标题显隐、磁贴默认色板
//! - 关于：版本与安装方式、开源仓库链接、完整应用内更新（检查/下载进度/取消/SHA-256 校验安装/自动检查）

use crate::config::{AppConfig, ConfigStore, TileMetrics};
use crate::ui::search_input::{SearchInput, SearchInputEvent};
use crate::ui::start_view::{TILE_COLOR_SWATCHES, fluent_icon};
use crate::ui::theme::{ThemePalette, parse_hex_rgba, parse_hex_rgb};
use crate::updater::{
    REPO_URL, RELEASES_URL, UpdateState, Updater, current_version_str, is_installed,
};
use crate::win32::SystemEvent;
use crate::win32::integration::{
    is_autostart_enabled, is_context_menu_enabled, set_autostart_enabled, set_context_menu_enabled,
};
use crate::win32::shell::{
    is_hotkey_registered, launch, pick_image_async, pictures_dir,
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::{
    AnyElement, App, Bounds, Context, Div, DragMoveEvent, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, SharedString, Size,
    StatefulInteractiveElement, Styled, Subscription, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, div, prelude::*, px, relative, rgba,
};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// 预设背景色板（对齐 C# 版设置中心）
const BG_COLOR_SWATCHES: &[(&str, &str)] = &[
    ("深邃黑", "#202020"),
    ("云母灰", "#2B2B2B"),
    ("午夜蓝", "#162436"),
    ("松柏绿", "#172A26"),
    ("绛紫灰", "#291D30"),
    ("浅云灰", "#F3F3F3"),
    ("纯白", "#FFFFFF"),
    ("冰蓝白", "#EAF2FA"),
    ("暖米白", "#F7F3EC"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Position,
    Appearance,
    About,
}

impl SettingsTab {
    fn title(self) -> &'static str {
        match self {
            SettingsTab::General => "常规",
            SettingsTab::Position => "位置",
            SettingsTab::Appearance => "外观",
            SettingsTab::About => "关于",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            SettingsTab::General => "\u{E713}",
            SettingsTab::Position => "\u{E7F4}",
            SettingsTab::Appearance => "\u{E790}",
            SettingsTab::About => "\u{E946}",
        }
    }
}

static SETTINGS_WINDOW: OnceLock<Mutex<Option<WindowHandle<SettingsView>>>> = OnceLock::new();

fn window_slot() -> &'static Mutex<Option<WindowHandle<SettingsView>>> {
    SETTINGS_WINDOW.get_or_init(|| Mutex::new(None))
}

/// 当前打开的设置窗口原生句柄（0 表示未打开），供开始屏幕调整其置顶层级
static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);

/// 设置窗口已打开时返回其 `HWND`
pub fn settings_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    match SETTINGS_HWND.load(Ordering::Relaxed) {
        0 => None,
        raw => Some(windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void)),
    }
}

/// 打开独立设置中心窗口；若已打开则直接激活置前（可选指定要切换的标签页）
pub fn open_or_focus_settings(
    cfg: AppConfig,
    event_tx: Sender<SystemEvent>,
    updater: Updater,
    initial_tab: Option<SettingsTab>,
    cx: &mut App,
) {
    if let Some(existing) = *window_slot().lock() {
        let activated = existing
            .update(cx, |view, window, cx| {
                if let Some(tab) = initial_tab {
                    view.tab = tab;
                    cx.notify();
                }
                window.activate_window();
            })
            .is_ok();
        if activated {
            return;
        }
        *window_slot().lock() = None;
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            Size::new(px(780.0), px(680.0)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("TileStart 设置".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        ..WindowOptions::default()
    };

    let tab = initial_tab.unwrap_or(SettingsTab::General);
    let open_task = cx.open_window(options, move |window, cx| {
        cx.new(|cx| SettingsView::new(cfg, event_tx, updater, tab, window, cx))
    });
    cx.spawn(async move |_| {
        if let Ok(handle) = open_task.await {
            *window_slot().lock() = Some(handle);
        }
    })
    .detach();
}

pub struct SettingsView {
    cfg: AppConfig,
    theme: ThemePalette,
    tab: SettingsTab,
    focus_handle: FocusHandle,
    event_tx: Sender<SystemEvent>,
    updater: Updater,
    preview_on: bool,
    recording_hotkey: bool,
    autostart_on: bool,
    context_menu_on: bool,
    bg_hex_input: Entity<SearchInput>,
    _bg_hex_sub: Subscription,
    local_tx: Sender<String>,
    _local_rx_guard: Option<()>,
    /// 每个滑块轨道在上一帧的窗口坐标范围（按下时据此换算点击位置对应的数值）
    slider_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
}

/// 滑块拖拽载荷：携带滑块 id，`on_drag_move` 据此只响应自己的拖拽
struct SliderDrag(&'static str);

/// 滑块拖拽不需要跟随鼠标的幽灵元素，用空视图占位
struct SliderDragGhost;

impl Render for SliderDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// 滑块拇指直径（轨道两端各留半个拇指，保证拇指不越出轨道）
const SLIDER_THUMB: f32 = 18.0;
/// 滑块轨道宽度
const SLIDER_WIDTH: f32 = 220.0;

/// 把鼠标横坐标换算为按步长对齐、限制在范围内的数值
fn slider_value_at(x: Pixels, bounds: Bounds<Pixels>, min: f64, max: f64, step: f64) -> f64 {
    let half = SLIDER_THUMB / 2.0;
    let usable = (f32::from(bounds.size.width) - SLIDER_THUMB).max(1.0);
    let ratio = ((f32::from(x - bounds.origin.x) - half) / usable).clamp(0.0, 1.0) as f64;
    let step = if step > 0.0 { step } else { 1.0 };
    (min + (ratio * (max - min) / step).round() * step).clamp(min, max)
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        if self.preview_on {
            let _ = self.event_tx.try_send(SystemEvent::PreviewModeChanged(false));
        }
        *window_slot().lock() = None;
        SETTINGS_HWND.store(0, Ordering::Relaxed);
    }
}

impl SettingsView {
    fn new(
        cfg: AppConfig,
        event_tx: Sender<SystemEvent>,
        updater: Updater,
        initial_tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(h) = crate::win32::window_fx::hwnd_from_handle(window) {
            SETTINGS_HWND.store(h.0 as isize, Ordering::Relaxed);
            crate::win32::window_fx::apply_window_icon(h);
        }
        let theme = ThemePalette::from_config(&cfg);
        let focus_handle = cx.focus_handle();
        let blink_active = Arc::new(AtomicBool::new(true));
        let bg_hex_input = cx.new(|cx| {
            let mut inp = SearchInput::with_placeholder("#RRGGBB 或留空自动", theme, blink_active, cx);
            if let Some(ref c) = cfg.background_color {
                inp.set_text(c.clone(), false, cx);
            }
            inp
        });
        let _bg_hex_sub =
            cx.subscribe(&bg_hex_input, |this: &mut Self, _, ev: &SearchInputEvent, cx| {
                if let SearchInputEvent::Changed(txt) = ev {
                    let trimmed = txt.trim();
                    if trimmed.is_empty() {
                        this.cfg.background_color = None;
                        this.emit_config_changed(cx);
                    } else if parse_hex_rgb(trimmed).is_some() {
                        let normalized = if trimmed.starts_with('#') {
                            trimmed.to_uppercase()
                        } else {
                            format!("#{}", trimmed.to_uppercase())
                        };
                        this.cfg.background_color = Some(normalized);
                        this.emit_config_changed(cx);
                    }
                }
            });

        let (local_tx, local_rx): (Sender<String>, Receiver<String>) = unbounded();

        // 轻量后台轮询：刷新更新进度与异步图片选择结果
        cx.spawn(async move |this, cx| {
            let mut last_state = None;
            let mut last_prog: i32 = -1;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let picked = local_rx.try_recv().ok();
                let res = this.update(cx, |view, cx| {
                    let mut dirty = false;
                    if let Some(img_path) = picked {
                        view.cfg.background_image = Some(img_path);
                        view.emit_config_changed(cx);
                        dirty = true;
                    }
                    let snap = view.updater.snapshot();
                    let prog_i = snap.progress.round() as i32;
                    if last_state != Some(snap.state) || last_prog != prog_i {
                        last_state = Some(snap.state);
                        last_prog = prog_i;
                        dirty = true;
                    }
                    if dirty {
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            autostart_on: is_autostart_enabled(),
            context_menu_on: is_context_menu_enabled(),
            cfg,
            theme,
            tab: initial_tab,
            focus_handle,
            event_tx,
            updater,
            preview_on: false,
            recording_hotkey: false,
            bg_hex_input,
            _bg_hex_sub,
            local_tx,
            _local_rx_guard: None,
            slider_bounds: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// 每次修改配置项时立即刷新本地主题并同步给主视图（同时保存）
    fn emit_config_changed(&mut self, cx: &mut Context<Self>) {
        self.theme = ThemePalette::from_config(&self.cfg);
        let theme = self.theme;
        self.bg_hex_input.update(cx, |inp, _| inp.update_theme(theme));
        let _ = self
            .event_tx
            .try_send(SystemEvent::SettingsUpdated(self.cfg.clone()));
        cx.notify();
    }

    /// 恢复默认外观（保留用户的分组、磁贴与常规设置）
    fn reset_appearance(&mut self, cx: &mut Context<Self>) {
        let def = AppConfig::default();
        self.cfg.style = def.style;
        self.cfg.theme = def.theme;
        self.cfg.background_color = None;
        self.cfg.background_opacity = def.background_opacity;
        self.cfg.blur_background = def.blur_background;
        self.cfg.background_image = None;
        self.cfg.background_image_opacity = def.background_image_opacity;
        self.cfg.background_image_fit = def.background_image_fit;
        self.cfg.tile_style = def.tile_style;
        self.cfg.tile_cell = def.tile_cell;
        self.cfg.tile_content_layout = def.tile_content_layout;
        self.cfg.show_tile_titles = def.show_tile_titles;
        self.cfg.tile_color = None;
        self.cfg.rail_user = true;
        self.cfg.rail_docs = true;
        self.cfg.rail_pics = true;
        self.cfg.rail_settings = true;
        self.bg_hex_input.update(cx, |inp, cx| inp.set_text("", false, cx));
        self.emit_config_changed(cx);
    }

    /// 录制全局快捷键按键处理
    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.recording_hotkey {
            return;
        }
        let key_lower = event.keystroke.key.as_str();
        if key_lower == "escape" {
            self.recording_hotkey = false;
            cx.notify();
            return;
        }
        if key_lower == "backspace" || key_lower == "delete" {
            self.cfg.hotkey.clear();
            self.recording_hotkey = false;
            self.emit_config_changed(cx);
            return;
        }
        // 忽略单独按修饰键
        if matches!(
            key_lower,
            "control" | "shift" | "alt" | "platform" | "function" | "super"
        ) {
            return;
        }
        let m = event.keystroke.modifiers;
        if !m.control && !m.alt && !m.shift && !m.platform {
            // 避免把单字母录成全局热键
            return;
        }
        let mut parts: Vec<String> = Vec::new();
        if m.control {
            parts.push("Ctrl".to_string());
        }
        if m.alt {
            parts.push("Alt".to_string());
        }
        if m.shift {
            parts.push("Shift".to_string());
        }
        if m.platform {
            parts.push("Win".to_string());
        }
        let formatted_key = format_key_token(key_lower);
        parts.push(formatted_key);
        self.cfg.hotkey = parts.join("+");
        self.recording_hotkey = false;
        self.emit_config_changed(cx);
    }

    // ==================== 通用 Win11 风格卡片控件 ====================

    fn card_colors(&self) -> (gpui::Rgba, gpui::Rgba, gpui::Rgba) {
        let is_light = self.theme.fg.r < 0.5;
        if is_light {
            (
                rgba(0xF3F3F3FF), // page bg
                rgba(0xFFFFFFFF), // card bg
                rgba(0x00000018), // card border
            )
        } else {
            (
                rgba(0x202020FF), // page bg
                rgba(0x2B2B2BFF), // card bg
                rgba(0xFFFFFF18), // card border
            )
        }
    }

    fn card(&self, child: impl IntoElement) -> Div {
        let (_, card_bg, card_border) = self.card_colors();
        div()
            .w_full()
            .min_w(px(0.0))
            .px(px(16.0))
            .py(px(12.0))
            .rounded(px(6.0))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .child(child)
    }

    fn row_header(&self, title: &str, desc: Option<&str>) -> Div {
        let t = self.theme;
        div()
            .flex_1()
            .min_w(px(0.0))
            .pr(px(14.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().text_size(px(13.5)).text_color(t.fg).child(title.to_string()))
            .when_some(desc, |el, d| {
                el.child(div().text_size(px(12.0)).text_color(t.fg_muted).child(d.to_string()))
            })
    }

    /// Win11 胶囊开关
    fn toggle_row(
        &self,
        id: &'static str,
        title: &str,
        desc: Option<&str>,
        checked: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let track_bg = if checked { t.accent } else { t.hover_fill };
        let track_border = if checked { t.accent } else { t.field_border };

        self.card(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(self.row_header(title, desc))
                .child(
                    div()
                        .id(id)
                        .flex_shrink_0()
                        .w(px(42.0))
                        .h(px(22.0))
                        .px(px(3.0))
                        .rounded(px(11.0))
                        .bg(track_bg)
                        .border_1()
                        .border_color(track_border)
                        .flex()
                        .items_center()
                        .when(checked, |el| el.justify_end())
                        .when(!checked, |el| el.justify_start())
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            on_toggle(this, cx);
                        }))
                        .child(
                            div()
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded(px(7.0))
                                .bg(if checked {
                                    rgba(0xFFFFFFFF)
                                } else {
                                    t.fg_muted
                                }),
                        ),
                ),
        )
    }

    /// 分段芯片选择行（免弹出下拉框，所见即所得）
    fn choice_row(
        &self,
        id_prefix: &'static str,
        title: &str,
        desc: Option<&str>,
        options: &[(&str, &str)],
        current: &str,
        on_select: impl Fn(&mut Self, String, &mut Context<Self>) + 'static + Clone,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let mut chips = div().flex().flex_wrap().gap(px(6.0)).mt(px(8.0));
        for (idx, (label, val)) in options.iter().enumerate() {
            let active = current.eq_ignore_ascii_case(val);
            let val_owned = (*val).to_string();
            let cb = on_select.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-{idx}")))
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(if active { t.accent } else { t.hover_fill })
                    .border_1()
                    .border_color(if active { t.accent } else { t.field_border })
                    .text_size(px(12.5))
                    .text_color(if active { rgba(0xFFFFFFFF) } else { t.fg })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cb(this, val_owned.clone(), cx);
                    }))
                    .child((*label).to_string()),
            );
        }

        self.card(
            div()
                .flex()
                .flex_col()
                .child(self.row_header(title, desc))
                .child(chips),
        )
    }

    /// 滑块数值调节行（Win11 风格：可拖动拇指、点击轨道直接跳转，右侧显示当前值）
    #[allow(clippy::too_many_arguments)]
    fn slider_row(
        &self,
        id: &'static str,
        title: &str,
        desc: Option<&str>,
        value: f64,
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
        on_change: impl Fn(&mut Self, f64, &mut Context<Self>) + 'static + Clone,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let (_, card_bg, _) = self.card_colors();
        let ratio = ((value - min) / (max - min).max(f64::EPSILON)).clamp(0.0, 1.0) as f32;
        let half = SLIDER_THUMB / 2.0;
        // 拇指圆心距轨道左端的距离，填充条宽度与之对齐
        let center = half + ratio * (SLIDER_WIDTH - SLIDER_THUMB);
        let rail_h = 4.0;
        let rail_top = (SLIDER_THUMB - rail_h) / 2.0;

        let bounds_map = self.slider_bounds.clone();
        let bounds_for_click = self.slider_bounds.clone();
        let cb_click = on_change.clone();
        let cb_drag = on_change;

        let track = div()
            .id(id)
            .relative()
            .w(px(SLIDER_WIDTH))
            .h(px(SLIDER_THUMB))
            .cursor_pointer()
            .group(id)
            // 轨道底色
            .child(
                div()
                    .absolute()
                    .left(px(half))
                    .right(px(half))
                    .top(px(rail_top))
                    .h(px(rail_h))
                    .rounded(px(rail_h / 2.0))
                    .bg(t.field_border),
            )
            // 已填充部分
            .child(
                div()
                    .absolute()
                    .left(px(half))
                    .top(px(rail_top))
                    .w(px((center - half).max(0.0)))
                    .h(px(rail_h))
                    .rounded(px(rail_h / 2.0))
                    .bg(t.accent),
            )
            // 拇指：外圈卡片底色 + 描边，内圈强调色圆点（悬停放大）
            .child(
                div()
                    .absolute()
                    .left(px(center - half))
                    .top_0()
                    .size(px(SLIDER_THUMB))
                    .rounded_full()
                    .bg(card_bg)
                    .border_1()
                    .border_color(t.field_border)
                    .shadow_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(px(10.0))
                            .rounded_full()
                            .bg(t.accent)
                            .group_hover(id, |s| s.size(px(12.0))),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let Some(b) = bounds_for_click.borrow().get(id).copied() else {
                        return;
                    };
                    let v = slider_value_at(ev.position.x, b, min, max, step);
                    if (v - value).abs() > f64::EPSILON {
                        cb_click(this, v, cx);
                    }
                }),
            )
            .on_drag(SliderDrag(id), |_, _, _, cx| cx.new(|_| SliderDragGhost))
            .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<SliderDrag>, _, cx| {
                if ev.drag(cx).0 != id {
                    return;
                }
                let v = slider_value_at(ev.event.position.x, ev.bounds, min, max, step);
                if (v - value).abs() > f64::EPSILON {
                    cb_drag(this, v, cx);
                }
            }));

        let controls = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                // 记录轨道本帧的窗口坐标，供按下时换算数值
                div()
                    .on_children_prepainted(move |b, _, _| {
                        if let Some(first) = b.first() {
                            bounds_map.borrow_mut().insert(id, *first);
                        }
                    })
                    .child(track),
            )
            .child(
                div()
                    .min_w(px(48.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .bg(t.hover_fill)
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(t.fg)
                    .child(format!("{:.0}{unit}", value)),
            );

        self.card(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(div().flex_1().min_w(px(0.0)).child(self.row_header(title, desc)))
                .child(controls),
        )
    }

    // ==================== 4 个分类页面内容 ====================

    fn render_general_tab(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let hk_ok = is_hotkey_registered();
        let hk_status = if self.recording_hotkey {
            "请按下组合键（如 Ctrl+Alt+Z），按 Backspace 清除，Esc 取消…".to_string()
        } else if self.cfg.hotkey.trim().is_empty() {
            "未设置全局快捷键（点击右侧框可录制）".to_string()
        } else if hk_ok {
            "全局快捷键已生效（点击右侧框可重新录制）".to_string()
        } else {
            "当前快捷键注册失败，可能已被其他程序占用，请更换".to_string()
        };

        let hk_display = if self.recording_hotkey {
            "等待按键…".to_string()
        } else if self.cfg.hotkey.trim().is_empty() {
            "未设置".to_string()
        } else {
            self.cfg.hotkey.clone()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.toggle_row(
                "st-autostart",
                "开机自动启动",
                Some("登录 Windows 后通过登录计划任务与启动项快速后台启动 TileStart"),
                self.autostart_on,
                |this, cx| {
                    this.autostart_on = !this.autostart_on;
                    set_autostart_enabled(this.autostart_on);
                    cx.notify();
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-ctxmenu",
                "添加到右键菜单（固定到开始屏幕）",
                Some("在快捷方式（.lnk）、程序（.exe）和文件夹右键菜单添加「固定到 TileStart 开始屏幕」（无需管理员）"),
                self.context_menu_on,
                |this, cx| {
                    let next = !this.context_menu_on;
                    if set_context_menu_enabled(next) {
                        this.context_menu_on = next;
                    }
                    cx.notify();
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-show-after-pin",
                "从右键菜单固定后打开开始屏幕",
                Some("固定完成后自动弹出开始屏幕并高亮新磁贴；关闭时在后台静默固定"),
                self.cfg.show_after_pin,
                |this, cx| {
                    this.cfg.show_after_pin = !this.cfg.show_after_pin;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-keep-open-after-launch",
                "启动应用后保持开始屏幕打开",
                Some("默认关闭。开启后点击磁贴或应用列表启动程序时不会自动隐藏开始屏幕，方便连续启动多个应用"),
                self.cfg.keep_open_after_launch,
                |this, cx| {
                    this.cfg.keep_open_after_launch = !this.cfg.keep_open_after_launch;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-tray",
                "显示托盘图标",
                Some("隐藏后仍可在开始屏幕空白处右键打开设置或退出 TileStart"),
                self.cfg.show_tray_icon,
                |this, cx| {
                    this.cfg.show_tray_icon = !this.cfg.show_tray_icon;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-winkey",
                "单击 Win 键打开磁贴开始屏幕",
                Some("按住 Shift 再单击 Win 键仍打开系统原始开始菜单；Win+E / Win+D 等组合键不受影响"),
                self.cfg.take_over_win_key,
                |this, cx| {
                    this.cfg.take_over_win_key = !this.cfg.take_over_win_key;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-startbtn",
                "点击任务栏开始按钮打开磁贴开始屏幕",
                Some("支持每块显示器上的任务栏；按住 Shift 点击仍打开系统原始开始菜单"),
                self.cfg.take_over_start_button,
                |this, cx| {
                    this.cfg.take_over_start_button = !this.cfg.take_over_start_button;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.card(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.row_header("打开 / 关闭的快捷键", Some(&hk_status)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("st-hotkey-box")
                                    .w(px(164.0))
                                    .h(px(32.0))
                                    .px(px(10.0))
                                    .rounded(px(5.0))
                                    .bg(t.field_bg)
                                    .border_1()
                                    .border_color(if self.recording_hotkey {
                                        t.accent
                                    } else {
                                        t.field_border
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.5))
                                    .text_color(if self.recording_hotkey {
                                        t.accent
                                    } else {
                                        t.fg
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.recording_hotkey = !this.recording_hotkey;
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .child(hk_display),
                            )
                            .when(!self.cfg.hotkey.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .id("st-hotkey-clear")
                                        .px(px(8.0))
                                        .h(px(32.0))
                                        .rounded(px(5.0))
                                        .bg(t.hover_fill)
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(t.fg_muted)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.recording_hotkey = false;
                                            this.cfg.hotkey.clear();
                                            this.emit_config_changed(cx);
                                        }))
                                        .child("清除"),
                                )
                            }),
                    ),
            ))
    }

    fn render_position_tab(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.choice_row(
                "st-align",
                "开始屏幕出现位置",
                Some("总是贴着目标显示器的任务栏弹出；这里控制沿任务栏方向的对齐方式"),
                &[
                    ("跟随任务栏", "Auto"),
                    ("对齐开始按钮", "Button"),
                    ("靠左", "Left"),
                    ("居中", "Center"),
                    ("靠右", "Right"),
                ],
                &self.cfg.alignment,
                |this, val, cx| {
                    this.cfg.alignment = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.choice_row(
                "st-monitor",
                "Win 键 / 快捷键在哪块显示器打开",
                Some("点击任务栏开始按钮时，总是在该按钮所在的显示器打开"),
                &[("鼠标所在的显示器", "Mouse"), ("主显示器", "Primary")],
                &self.cfg.win_key_monitor,
                |this, val, cx| {
                    this.cfg.win_key_monitor = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.slider_row(
                "st-margin",
                "与任务栏的间距",
                Some("设置开始屏幕边缘与任务栏之间的像素间距"),
                self.cfg.margin,
                0.0,
                48.0,
                2.0,
                " px",
                |this, val, cx| {
                    this.cfg.margin = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
    }

    fn render_appearance_tab(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;

        // 背景色色板
        let mut bg_swatches = div().flex().flex_wrap().gap(px(6.0)).mt(px(10.0));
        let bg_auto = self.cfg.background_color.is_none();
        bg_swatches = bg_swatches.child(
            div()
                .id("st-bg-auto")
                .px(px(10.0))
                .h(px(26.0))
                .rounded(px(5.0))
                .bg(if bg_auto { t.accent } else { t.hover_fill })
                .text_size(px(12.0))
                .text_color(if bg_auto { rgba(0xFFFFFFFF) } else { t.fg })
                .flex()
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cfg.background_color = None;
                    this.bg_hex_input.update(cx, |inp, cx| inp.set_text("", false, cx));
                    this.emit_config_changed(cx);
                }))
                .child("自动"),
        );
        for (idx, (name, hex)) in BG_COLOR_SWATCHES.iter().enumerate() {
            let selected = self
                .cfg
                .background_color
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(hex));
            let swatch_c = parse_hex_rgba(hex).unwrap_or(t.accent);
            let hex_owned = (*hex).to_string();
            bg_swatches = bg_swatches.child(
                div()
                    .id(SharedString::from(format!("st-bg-sw-{idx}")))
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(5.0))
                    .bg(swatch_c)
                    .border_2()
                    .border_color(if selected { t.accent } else { t.field_border })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.background_color = Some(hex_owned.clone());
                        this.bg_hex_input
                            .update(cx, |inp, cx| inp.set_text(hex_owned.clone(), false, cx));
                        this.emit_config_changed(cx);
                    }))
                    .child(div().size_full().id(SharedString::from(*name))),
            );
        }

        // 磁贴默认颜色板
        let mut tile_swatches = div().flex().flex_wrap().gap(px(6.0)).mt(px(10.0));
        let tile_auto = self.cfg.tile_color.is_none();
        tile_swatches = tile_swatches.child(
            div()
                .id("st-tile-col-auto")
                .px(px(10.0))
                .h(px(26.0))
                .rounded(px(5.0))
                .bg(if tile_auto { t.accent } else { t.hover_fill })
                .text_size(px(12.0))
                .text_color(if tile_auto { rgba(0xFFFFFFFF) } else { t.fg })
                .flex()
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cfg.tile_color = None;
                    this.emit_config_changed(cx);
                }))
                .child("默认"),
        );
        for (idx, (_, hex)) in TILE_COLOR_SWATCHES.iter().enumerate() {
            let selected = self
                .cfg
                .tile_color
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(hex));
            let swatch_c = parse_hex_rgba(hex).unwrap_or(t.accent);
            let hex_owned = (*hex).to_string();
            tile_swatches = tile_swatches.child(
                div()
                    .id(SharedString::from(format!("st-tile-sw-{idx}")))
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(5.0))
                    .bg(swatch_c)
                    .border_2()
                    .border_color(if selected {
                        rgba(0xFFFFFFFF)
                    } else {
                        rgba(0x00000033)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.tile_color = Some(hex_owned.clone());
                        this.emit_config_changed(cx);
                    })),
            );
        }

        // 左侧栏按钮复选芯片（以函数形式传 cx，避免闭包跨行借用冲突）
        let make_rail_chip = |id: &'static str,
                              label: &'static str,
                              checked: bool,
                              disabled: bool,
                              on_click_fn: Box<dyn Fn(&mut SettingsView, &mut Context<SettingsView>)>,
                              cx: &mut Context<Self>| {
            div()
                .id(id)
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(5.0))
                .bg(if checked { t.accent } else { t.hover_fill })
                .opacity(if disabled { 0.55 } else { 1.0 })
                .text_size(px(12.0))
                .text_color(if checked { rgba(0xFFFFFFFF) } else { t.fg })
                .when(!disabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        on_click_fn(this, cx);
                    }))
                })
                .child(label)
        };

        let bg_img_desc = self
            .cfg
            .background_image
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("未设置")
            .to_string();

        let bg_preview_color = self
            .cfg
            .background_color
            .as_deref()
            .and_then(parse_hex_rgba)
            .unwrap_or(t.window_bg);

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.choice_row(
                "st-style",
                "窗口风格",
                Some("Windows 11：窗口、磁贴、列表项均为圆角；Windows 10：全部直角"),
                &[("Windows 11（圆角）", "Win11"), ("Windows 10（直角）", "Win10")],
                &self.cfg.style,
                |this, val, cx| {
                    this.cfg.style = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.choice_row(
                "st-theme",
                "颜色模式",
                Some("跟随系统时，切换 Windows 浅色 / 深色模式会立即生效"),
                &[("跟随系统", "System"), ("浅色", "Light"), ("深色", "Dark")],
                &self.cfg.theme,
                |this, val, cx| {
                    this.cfg.theme = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(self.row_header(
                                "背景色",
                                Some("选「自动」跟随颜色模式，或点色板 / 输入 #RRGGBB"),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded(px(5.0))
                                            .bg(bg_preview_color)
                                            .border_1()
                                            .border_color(t.field_border),
                                    )
                                    .child(
                                        div()
                                            .w(px(124.0))
                                            .h(px(30.0))
                                            .px(px(8.0))
                                            .rounded(px(5.0))
                                            .bg(t.field_bg)
                                            .border_1()
                                            .border_color(t.field_border)
                                            .flex()
                                            .items_center()
                                            .child(self.bg_hex_input.clone()),
                                    ),
                            ),
                    )
                    .child(bg_swatches),
            ))
            .child(self.slider_row(
                "st-bg-op",
                "背景不透明度",
                Some("越低越透明"),
                (self.cfg.background_opacity * 100.0).round(),
                5.0,
                100.0,
                5.0,
                "%",
                |this, val, cx| {
                    this.cfg.background_opacity = (val / 100.0).clamp(0.05, 1.0);
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-blur",
                "亚克力模糊",
                Some("模糊窗口后面的桌面与其他应用内容（Win10 风格毛玻璃）"),
                self.cfg.blur_background,
                |this, cx| {
                    this.cfg.blur_background = !this.cfg.blur_background;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(self.row_header(
                        "左侧栏按钮",
                        Some("选择在左侧栏底部显示哪些按钮；电源按钮始终显示"),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(make_rail_chip(
                                "st-rail-user",
                                "用户文件夹",
                                self.cfg.rail_user,
                                false,
                                Box::new(|this, cx| {
                                    this.cfg.rail_user = !this.cfg.rail_user;
                                    this.emit_config_changed(cx);
                                }),
                                cx,
                            ))
                            .child(make_rail_chip(
                                "st-rail-docs",
                                "文档",
                                self.cfg.rail_docs,
                                false,
                                Box::new(|this, cx| {
                                    this.cfg.rail_docs = !this.cfg.rail_docs;
                                    this.emit_config_changed(cx);
                                }),
                                cx,
                            ))
                            .child(make_rail_chip(
                                "st-rail-pics",
                                "图片",
                                self.cfg.rail_pics,
                                false,
                                Box::new(|this, cx| {
                                    this.cfg.rail_pics = !this.cfg.rail_pics;
                                    this.emit_config_changed(cx);
                                }),
                                cx,
                            ))
                            .child(make_rail_chip(
                                "st-rail-settings",
                                "Windows 设置",
                                self.cfg.rail_settings,
                                false,
                                Box::new(|this, cx| {
                                    this.cfg.rail_settings = !this.cfg.rail_settings;
                                    this.emit_config_changed(cx);
                                }),
                                cx,
                            ))
                            .child(make_rail_chip(
                                "st-rail-power",
                                "电源（始终显示）",
                                true,
                                true,
                                Box::new(|_, _| {}),
                                cx,
                            )),
                    ),
            ))
            // 背景图片卡片
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(self.row_header("背景图片", Some(&bg_img_desc)))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("st-pick-bg-img")
                                            .px(px(12.0))
                                            .py(px(6.0))
                                            .rounded(px(5.0))
                                            .bg(t.accent)
                                            .text_size(px(12.5))
                                            .text_color(rgba(0xFFFFFFFF))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, _| {
                                                let tx = this.local_tx.clone();
                                                pick_image_async(
                                                    "选择开始屏幕背景图片",
                                                    Some(pictures_dir()),
                                                    move |p| {
                                                        let _ = tx.try_send(p);
                                                    },
                                                );
                                            }))
                                            .child("选择图片…"),
                                    )
                                    .when(self.cfg.background_image.is_some(), |el| {
                                        el.child(
                                            div()
                                                .id("st-clear-bg-img")
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(5.0))
                                                .bg(t.hover_fill)
                                                .text_size(px(12.5))
                                                .text_color(t.fg)
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cfg.background_image = None;
                                                    this.emit_config_changed(cx);
                                                }))
                                                .child("清除"),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(12.5)).text_color(t.fg_muted).child("图片填充方式"))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(5.0))
                                    .children(
                                        [
                                            ("填充", "Fill"),
                                            ("适应", "Fit"),
                                            ("拉伸", "Stretch"),
                                            ("平铺", "Tile"),
                                            ("居中", "Center"),
                                        ]
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, (lbl, v))| {
                                            let active = self.cfg.background_image_fit.eq_ignore_ascii_case(v);
                                            let val = v.to_string();
                                            div()
                                                .id(SharedString::from(format!("st-img-fit-{i}")))
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(4.0))
                                                .bg(if active { t.accent } else { t.hover_fill })
                                                .text_size(px(12.0))
                                                .text_color(if active {
                                                    rgba(0xFFFFFFFF)
                                                } else {
                                                    t.fg
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.cfg.background_image_fit = val.clone();
                                                    this.emit_config_changed(cx);
                                                }))
                                                .child(lbl)
                                        }),
                                    ),
                            ),
                    ),
            ))
            .child(self.slider_row(
                "st-bg-img-op",
                "背景图片不透明度",
                None,
                (self.cfg.background_image_opacity * 100.0).round(),
                0.0,
                100.0,
                5.0,
                "%",
                |this, val, cx| {
                    this.cfg.background_image_opacity = (val / 100.0).clamp(0.0, 1.0);
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.choice_row(
                "st-tile-style",
                "磁贴样式",
                Some("透明：只显示图标，悬停出现背景；半透明：玻璃卡片；纯色：经典 Win10 磁贴"),
                &[
                    ("透明（Win11）", "Transparent"),
                    ("半透明玻璃", "Translucent"),
                    ("纯色（Win10）", "Solid"),
                ],
                &self.cfg.tile_style,
                |this, val, cx| {
                    this.cfg.tile_style = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.slider_row(
                "st-tile-cell",
                "磁贴大小",
                Some("小磁贴的边长（30~60 px 偶数，默认 48）；图标与其他尺寸磁贴按比例联动"),
                self.cfg.tile_cell,
                TileMetrics::MIN_CELL as f64,
                TileMetrics::MAX_CELL as f64,
                2.0,
                " px",
                |this, val, cx| {
                    this.cfg.tile_cell = TileMetrics::normalize_cell(val as f32) as f64;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.choice_row(
                "st-tile-layout",
                "图标与标题布局",
                Some("铺满：图标放大撑满磁贴，悬停时在底部显示标题；堆叠：经典图标在上、标题在下"),
                &[("图标在上，标题在下", "Stacked"), ("图标铺满，悬停显示标题", "Fill")],
                &self.cfg.tile_content_layout,
                |this, val, cx| {
                    this.cfg.tile_content_layout = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-tile-titles",
                "显示磁贴标题",
                Some("关闭后隐藏所有磁贴的标题；开启时仍可在磁贴右键菜单中单独隐藏"),
                self.cfg.show_tile_titles,
                |this, cx| {
                    this.cfg.show_tile_titles = !this.cfg.show_tile_titles;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .child(self.row_header(
                        "磁贴默认颜色",
                        Some("作用于未单独设置颜色的磁贴；选「默认」时纯色用系统主题色、半透明为中性玻璃"),
                    ))
                    .child(tile_swatches),
            ))
    }

    fn render_about_tab(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let installed = is_installed();
        let snap = self.updater.snapshot();

        let (upd_title, upd_desc, btn_label): (String, String, &'static str) = match snap.state {
            UpdateState::Idle => (
                "检查更新".to_string(),
                if installed {
                    "点击检查 GitHub Releases 是否有新版本，支持应用内校验并静默更新".to_string()
                } else {
                    "当前为便携版（未检测到安装程序），可检查新版本后前往 GitHub 下载".to_string()
                },
                "检查更新",
            ),
            UpdateState::Checking => (
                "正在检查更新…".to_string(),
                "正在连接 GitHub Releases 获取最新版本信息".to_string(),
                "检查中…",
            ),
            UpdateState::UpToDate => (
                "已是最新版本".to_string(),
                format!("当前版本 v{} 已是最新", current_version_str()),
                "重新检查",
            ),
            UpdateState::Available => {
                let ver = snap
                    .latest
                    .as_ref()
                    .map(|i| i.version_str.as_str())
                    .unwrap_or("新版本");
                let err_hint = snap
                    .error
                    .as_deref()
                    .map(|e| format!("（{e}）"))
                    .unwrap_or_default();
                let desc = if snap.can_install() {
                    format!("发现新版本 v{ver}，可一键下载并校验 SHA-256 后自动覆写安装{err_hint}")
                } else {
                    format!("发现新版本 v{ver}，请前往 GitHub Releases 页面下载{err_hint}")
                };
                (
                    format!("有可用更新：v{ver}"),
                    desc,
                    if snap.can_install() {
                        "立即更新"
                    } else {
                        "前往下载"
                    },
                )
            }
            UpdateState::Downloading => (
                format!("正在下载更新… {:.0}%", snap.progress),
                "关闭设置窗口不会中断后台下载，完成后将自动校验 SHA-256".to_string(),
                "取消下载",
            ),
            UpdateState::Installing => (
                "正在启动安装程序…".to_string(),
                "校验通过，安装程序将自动静默更新并重启 TileStart".to_string(),
                "安装中…",
            ),
            UpdateState::Failed => (
                "检查更新失败".to_string(),
                snap.error
                    .clone()
                    .unwrap_or_else(|| "网络请求失败，请稍后重试".to_string()),
                "重试",
            ),
        };

        let notes_url = snap
            .latest
            .as_ref()
            .map(|i| i.page_url.clone())
            .unwrap_or_else(|| RELEASES_URL.to_string());

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(44.0))
                                    .h(px(44.0))
                                    .rounded(px(8.0))
                                    .bg(t.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(fluent_icon("\u{F0E2}", 22.0, rgba(0xFFFFFFFF))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(17.0))
                                            .text_color(t.fg)
                                            .child("TileStart (Rust + GPUI)"),
                                    )
                                    .child(div().text_size(px(12.0)).text_color(t.fg_muted).child(
                                        format!(
                                            "版本 v{} · {}",
                                            current_version_str(),
                                            if installed { "安装版" } else { "便携版" }
                                        ),
                                    )),
                            ),
                    )
                    .child(div().text_size(px(12.5)).text_color(t.fg_muted).child(
                        "在 Windows 11 上还原 Windows 10 风格的磁贴开始屏幕。单击 Win 键或任务栏开始按钮即可打开，支持四种磁贴尺寸、分组与拖放排列、时钟 / 日历 / 系统监视 / 照片动态磁贴、拼音首字母搜索和多显示器异构 DPI，完全兼容 C# 版配置文件。",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .id("st-repo-link")
                                    .text_size(px(12.5))
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .on_click(|_, _, _| {
                                        launch(REPO_URL, None, false);
                                    })
                                    .child(format!("开源地址：{REPO_URL}")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child("· MIT 许可证"),
                            ),
                    ),
            ))
            // 更新卡片
            .child(self.card(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(self.row_header(&upd_title, Some(&upd_desc)))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("st-upd-notes")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(5.0))
                                            .bg(t.hover_fill)
                                            .text_size(px(12.5))
                                            .text_color(t.fg)
                                            .cursor_pointer()
                                            .on_click(move |_, _, _| {
                                                launch(&notes_url, None, false);
                                            })
                                            .child("更新内容"),
                                    )
                                    .child(
                                        div()
                                            .id("st-upd-action")
                                            .px(px(12.0))
                                            .py(px(6.0))
                                            .rounded(px(5.0))
                                            .bg(t.accent)
                                            .text_size(px(12.5))
                                            .text_color(rgba(0xFFFFFFFF))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let s = this.updater.snapshot();
                                                match s.state {
                                                    UpdateState::Downloading => {
                                                        this.updater.cancel_download();
                                                    }
                                                    UpdateState::Available => {
                                                        if s.can_install() {
                                                            let cfg_save = this.cfg.clone();
                                                            this.updater.install_async(Box::new(
                                                                move || {
                                                                    ConfigStore::save(&cfg_save);
                                                                },
                                                            ));
                                                        } else if let Some(info) = s.latest {
                                                            launch(&info.page_url, None, false);
                                                        }
                                                    }
                                                    UpdateState::Checking
                                                    | UpdateState::Installing => {}
                                                    _ => {
                                                        this.updater.check_async(false, None);
                                                    }
                                                }
                                                cx.notify();
                                            }))
                                            .child(btn_label),
                                    ),
                            ),
                    )
                    .when(
                        matches!(
                            snap.state,
                            UpdateState::Downloading | UpdateState::Installing
                        ),
                        |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .h(px(6.0))
                                    .rounded(px(3.0))
                                    .bg(t.hover_fill)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative((snap.progress / 100.0).clamp(0.0, 1.0)))
                                            .bg(t.accent),
                                    ),
                            )
                        },
                    ),
            ))
            .when(installed, |el| {
                el.child(self.toggle_row(
                    "st-auto-update",
                    "自动检查更新",
                    Some("默认关闭。开启后每天在后台检查一次，有新版本时通过托盘气泡提醒，不会自动安装"),
                    self.cfg.auto_check_update,
                    |this, cx| {
                        this.cfg.auto_check_update = !this.cfg.auto_check_update;
                        this.emit_config_changed(cx);
                    },
                    cx,
                ))
            })
            .child(
                div()
                    .px(px(4.0))
                    .pt(px(4.0))
                    .text_size(px(11.5))
                    .text_color(t.fg_muted)
                    .child("配置文件：%APPDATA%\\TileStart\\config.json  ·  支持 --settings / --pin <路径> / --background"),
            )
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let (page_bg, card_bg, card_border) = self.card_colors();

        // 左侧 Win11 导航栏（方案 B）
        let mut sidebar = div()
            .flex_shrink_0()
            .w(px(176.0))
            .h_full()
            .p(px(12.0))
            .bg(card_bg)
            .border_r_1()
            .border_color(card_border)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .px(px(10.0))
                    .pt(px(4.0))
                    .pb(px(12.0))
                    .text_size(px(18.0))
                    .text_color(t.fg)
                    .child("设置"),
            );

        for tab in [
            SettingsTab::General,
            SettingsTab::Position,
            SettingsTab::Appearance,
            SettingsTab::About,
        ] {
            let active = self.tab == tab;
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("nav-{tab:?}")))
                    .h(px(36.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .bg(if active {
                        t.selected_fill
                    } else {
                        rgba(0x00000000)
                    })
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover_fill))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        this.recording_hotkey = false;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(3.0))
                            .h(px(16.0))
                            .rounded(px(2.0))
                            .bg(if active { t.accent } else { rgba(0x00000000) }),
                    )
                    .child(fluent_icon(tab.glyph(), 14.5, t.fg))
                    .child(div().text_size(px(13.5)).text_color(t.fg).child(tab.title())),
            );
        }

        // 右侧滚动内容区
        let body: AnyElement = match self.tab {
            SettingsTab::General => self.render_general_tab(cx).into_any_element(),
            SettingsTab::Position => self.render_position_tab(cx).into_any_element(),
            SettingsTab::Appearance => self.render_appearance_tab(cx).into_any_element(),
            SettingsTab::About => self.render_about_tab(cx).into_any_element(),
        };

        let right_pane = div()
            .id("settings-content-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .px(px(22.0))
            .py(px(18.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(px(20.0))
                    .text_color(t.fg)
                    .child(self.tab.title()),
            )
            .child(body);

        // 底部固定操作栏
        let footer = div()
            .w_full()
            .px(px(20.0))
            .py(px(10.0))
            .bg(card_bg)
            .border_t_1()
            .border_color(card_border)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("st-preview-btn")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .bg(if self.preview_on {
                                t.accent
                            } else {
                                t.hover_fill
                            })
                            .text_size(px(12.5))
                            .text_color(if self.preview_on {
                                rgba(0xFFFFFFFF)
                            } else {
                                t.fg
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.preview_on = !this.preview_on;
                                let _ = this
                                    .event_tx
                                    .try_send(SystemEvent::PreviewModeChanged(this.preview_on));
                                cx.notify();
                            }))
                            .child(if self.preview_on {
                                "预览开始屏幕：开启"
                            } else {
                                "预览开始屏幕"
                            }),
                    )
                    .child(
                        div()
                            .id("st-reset-app")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .bg(t.hover_fill)
                            .text_size(px(12.5))
                            .text_color(t.fg)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reset_appearance(cx);
                            }))
                            .child("恢复默认外观"),
                    )
                    .child(
                        div()
                            .id("st-open-cfg-dir")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(5.0))
                            .bg(t.hover_fill)
                            .text_size(px(12.5))
                            .text_color(t.fg)
                            .cursor_pointer()
                            .on_click(|_, _, _| {
                                let dir = ConfigStore::dir();
                                let _ = std::fs::create_dir_all(&dir);
                                if let Some(s) = dir.to_str() {
                                    launch(s, None, false);
                                }
                            })
                            .child("打开配置文件夹"),
                    ),
            )
            .child(
                div()
                    .id("st-close-btn")
                    .px(px(18.0))
                    .py(px(6.0))
                    .rounded(px(5.0))
                    .bg(t.hover_fill)
                    .text_size(px(12.5))
                    .text_color(t.fg)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, _| {
                        if this.preview_on {
                            this.preview_on = false;
                            let _ = this
                                .event_tx
                                .try_send(SystemEvent::PreviewModeChanged(false));
                        }
                        window.remove_window();
                    }))
                    .child("关闭"),
            );

        div()
            .id("settings-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .bg(page_bg)
            .font_family("Microsoft YaHei UI")
            .text_color(t.fg)
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(sidebar)
                    .child(right_pane),
            )
            .child(footer)
    }
}

fn format_key_token(k: &str) -> String {
    match k {
        "space" => "Space".to_string(),
        "tab" => "Tab".to_string(),
        "enter" => "Enter".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        other => other.to_ascii_uppercase(),
    }
}
