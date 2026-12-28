//! 独立设置中心窗口（方案 B：Win11 左侧导航分类 + 右侧卡片区 + 底部固定操作栏）
//!
//! 完整覆盖 C# 版 `SettingsWindow` 的全部配置项：
//! - 常规：开机自启、资源管理器右键菜单、固定后自动打开、托盘图标、Win 键与开始按钮接管、全局快捷键录制
//! - 位置：对齐方式、Win 键目标显示器、与任务栏间距
//! - 外观：Win11/Win10 风格、颜色模式、背景色板与自定义 HEX、不透明度、左侧栏按钮、亚克力模糊、
//!   背景图片（选择/清除/填充/不透明度）、磁贴样式、磁贴大小、图标布局、标题显隐、磁贴默认色板
//! - 关于：版本与安装方式、开源仓库链接、完整应用内更新（检查/下载进度/取消/SHA-256 校验安装/自动检查）

use crate::i18n as tr;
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
const BG_COLOR_SWATCHES: &[(fn() -> &'static str, &str)] = &[
    (tr::black, "#202020"),
    (tr::mica, "#2B2B2B"),
    (tr::midnight, "#162436"),
    (tr::pine, "#172A26"),
    (tr::plum, "#291D30"),
    (tr::cloud, "#F3F3F3"),
    (tr::white, "#FFFFFF"),
    (tr::ice, "#EAF2FA"),
    (tr::ivory, "#F7F3EC"),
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
            SettingsTab::General => tr::general(),
            SettingsTab::Position => tr::position(),
            SettingsTab::Appearance => tr::appearance(),
            SettingsTab::About => tr::about(),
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
            title: Some(tr::settings_title().into()),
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
    title_dirty: bool,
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
            let mut inp = SearchInput::with_placeholder(tr::hex_hint, theme, blink_active, cx);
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
            title_dirty: false,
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
            tr::record_keys().to_string()
        } else if self.cfg.hotkey.trim().is_empty() {
            tr::no_keys().to_string()
        } else if hk_ok {
            tr::keys_active().to_string()
        } else {
            tr::keys_taken().to_string()
        };

        let hk_display = if self.recording_hotkey {
            tr::waiting().to_string()
        } else if self.cfg.hotkey.trim().is_empty() {
            tr::unset().to_string()
        } else {
            self.cfg.hotkey.clone()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.choice_row(
                "st-language",
                tr::language(),
                None,
                &[
                    (tr::system(), "System"),
                    ("简体中文", "zh-CN"),
                    ("繁體中文", "zh-TW"),
                    ("English", "en"),
                ],
                &self.cfg.language,
                |this, language, cx| {
                    this.cfg.language = language;
                    tr::activate(&this.cfg.language);
                    this.title_dirty = true;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-autostart",
                tr::autostart(),
                Some(tr::autostart_help()),
                self.autostart_on,
                |this, cx| {
                    this.autostart_on = !this.autostart_on;
                    set_autostart_enabled(this.autostart_on);
                    cx.notify();
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-run-as-admin",
                tr::run_as_admin(),
                Some(tr::run_as_admin_help()),
                self.cfg.run_as_admin,
                |this, cx| {
                    let enabled = !this.cfg.run_as_admin;
                    if enabled == crate::win32::privilege::is_admin() {
                        // 手动以管理员身份启动，或上次取消过授权，可能已经是目标权限。
                        this.cfg.run_as_admin = enabled;
                        this.emit_config_changed(cx);
                    } else {
                        crate::win32::privilege::restart(enabled, this.event_tx.clone());
                    }
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-ctxmenu",
                tr::context_menu(),
                Some(tr::context_help()),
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
                tr::open_after_pin(),
                Some(tr::open_after_help()),
                self.cfg.show_after_pin,
                |this, cx| {
                    this.cfg.show_after_pin = !this.cfg.show_after_pin;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-keep-open-after-launch",
                tr::stay_open(),
                Some(tr::stay_help()),
                self.cfg.keep_open_after_launch,
                |this, cx| {
                    this.cfg.keep_open_after_launch = !this.cfg.keep_open_after_launch;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-tray",
                tr::show_tray(),
                Some(tr::tray_help()),
                self.cfg.show_tray_icon,
                |this, cx| {
                    this.cfg.show_tray_icon = !this.cfg.show_tray_icon;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-winkey",
                tr::win_key(),
                Some(tr::win_help()),
                self.cfg.take_over_win_key,
                |this, cx| {
                    this.cfg.take_over_win_key = !this.cfg.take_over_win_key;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-startbtn",
                tr::start_button(),
                Some(tr::button_help()),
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
                    .child(self.row_header(tr::shortcut(), Some(&hk_status)))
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
                                        .child(tr::clear()),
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
                tr::alignment(),
                Some(tr::alignment_help()),
                &[
                    (tr::taskbar(), "Auto"),
                    (tr::button(), "Button"),
                    (tr::left(), "Left"),
                    (tr::center(), "Center"),
                    (tr::right(), "Right"),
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
                tr::monitor(),
                Some(tr::monitor_help()),
                &[(tr::pointer_monitor(), "Mouse"), (tr::primary_monitor(), "Primary")],
                &self.cfg.win_key_monitor,
                |this, val, cx| {
                    this.cfg.win_key_monitor = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.slider_row(
                "st-margin",
                tr::gap(),
                Some(tr::gap_help()),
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
            .child(self.slider_row(
                "st-app-list-width",
                tr::app_list_width(),
                Some(tr::app_list_width_help()),
                self.cfg.expanded_list_width(),
                AppConfig::MIN_APP_LIST_WIDTH,
                AppConfig::MAX_APP_LIST_WIDTH,
                10.0,
                " px",
                |this, val, cx| {
                    // 窗口宽度由主视图在接收配置时同步增减
                    this.cfg.app_list_width = val;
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
                .child(tr::auto()),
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
                    .child(div().size_full().id(SharedString::from(name()))),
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
                .child(tr::default_color()),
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
            .unwrap_or(tr::unset())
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
                tr::style(),
                Some(tr::style_help()),
                &[(tr::rounded(), "Win11"), (tr::square(), "Win10")],
                &self.cfg.style,
                |this, val, cx| {
                    this.cfg.style = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.choice_row(
                "st-theme",
                tr::mode(),
                Some(tr::mode_help()),
                &[(tr::system(), "System"), (tr::light(), "Light"), (tr::dark(), "Dark")],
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
                                tr::background(),
                                Some(tr::background_help()),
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
                tr::opacity(),
                Some(tr::opacity_help()),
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
                tr::acrylic(),
                Some(tr::acrylic_help()),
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
                        tr::sidebar(),
                        Some(tr::sidebar_help()),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(make_rail_chip(
                                "st-rail-user",
                                tr::user_folder(),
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
                                tr::documents(),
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
                                tr::pictures(),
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
                                tr::windows_settings(),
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
                                tr::always_power(),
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
                            .child(self.row_header(tr::background_image(), Some(&bg_img_desc)))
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
                                                    tr::choose_background(),
                                                    Some(pictures_dir()),
                                                    move |p| {
                                                        let _ = tx.try_send(p);
                                                    },
                                                );
                                            }))
                                            .child(tr::pick_image()),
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
                                                .child(tr::clear()),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(12.5)).text_color(t.fg_muted).child(tr::fit_mode()))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(5.0))
                                    .children(
                                        [
                                            (tr::fill(), "Fill"),
                                            (tr::fit(), "Fit"),
                                            (tr::stretch(), "Stretch"),
                                            (tr::tile_image(), "Tile"),
                                            (tr::center(), "Center"),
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
                tr::image_opacity(),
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
                tr::tile_style(),
                Some(tr::tile_style_help()),
                &[
                    (tr::transparent(), "Transparent"),
                    (tr::glass(), "Translucent"),
                    (tr::solid(), "Solid"),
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
                tr::tile_size(),
                Some(tr::size_help()),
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
                tr::layout(),
                Some(tr::layout_help()),
                &[(tr::stacked(), "Stacked"), (tr::fill_title(), "Fill")],
                &self.cfg.tile_content_layout,
                |this, val, cx| {
                    this.cfg.tile_content_layout = val;
                    this.emit_config_changed(cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "st-tile-titles",
                tr::show_titles(),
                Some(tr::titles_help()),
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
                        tr::default_tile(),
                        Some(tr::default_help()),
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
                tr::check_updates().to_string(),
                if installed {
                    tr::installed_help().to_string()
                } else {
                    tr::portable_help().to_string()
                },
                tr::check_updates(),
            ),
            UpdateState::Checking => (
                tr::checking_updates().to_string(),
                tr::connecting().to_string(),
                tr::checking(),
            ),
            UpdateState::UpToDate => (
                tr::latest().to_string(),
                tr::latest_help(&current_version_str()),
                tr::check_again(),
            ),
            UpdateState::Available => {
                let ver = snap
                    .latest
                    .as_ref()
                    .map(|i| i.version_str.as_str())
                    .unwrap_or(tr::new_version());
                let err_hint = snap
                    .error
                    .as_deref()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                let desc = if snap.can_install() {
                    tr::update_ready(&ver, &err_hint)
                } else {
                    tr::manual_update(&ver, &err_hint)
                };
                (
                    tr::available(&ver),
                    desc,
                    if snap.can_install() {
                        tr::update_now()
                    } else {
                        tr::download()
                    },
                )
            }
            UpdateState::Downloading => (
                tr::progress(&snap.progress),
                tr::progress_help().to_string(),
                tr::cancel_download(),
            ),
            UpdateState::Installing => (
                tr::launch_installer().to_string(),
                tr::install_help().to_string(),
                tr::installing(),
            ),
            UpdateState::Failed => (
                tr::check_failed().to_string(),
                snap.error
                    .clone()
                    .unwrap_or_else(|| tr::network_error().to_string()),
                tr::retry(),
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
                                        tr::version(
                                            current_version_str(),
                                            if installed { tr::installed() } else { tr::portable() }
                                        ),
                                    )),
                            ),
                    )
                    .child(div().text_size(px(12.5)).text_color(t.fg_muted).child(
                        tr::description(),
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
                                    .child(tr::repository(&REPO_URL)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::license()),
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
                                            .child(tr::release_notes()),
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
                    tr::auto_updates(),
                    Some(tr::auto_help()),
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
                    .child(tr::config_help()),
            )
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.title_dirty) {
            window.set_window_title(tr::settings_title());
        }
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
                    .child(tr::settings()),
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
                                tr::preview_on()
                            } else {
                                tr::preview()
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
                            .child(tr::reset_style()),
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
                            .child(tr::config_folder()),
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
                    .child(tr::close()),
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
