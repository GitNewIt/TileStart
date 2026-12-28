//! TileStart 主视图（开始屏幕三栏界面 + 全部交互与动态磁贴）
//!
//! 布局结构：
//! - 左侧 48px 功能栏（展开/收起列表、用户文件夹、文档、图片、系统设置、电源菜单）
//! - 中间 250px 应用列表（IME 搜索框、拼音首字母排序与搜索、可展开文件夹、字母快速跳转面板）
//! - 右侧自适应磁贴画布（多栏分组、4 种尺寸、时钟/日历/系统监视/照片动态磁贴、
//!   磁贴与分组拖拽换位、外部文件拖入固定、右键菜单、居中内联弹窗、撤销提示条、边缘拖拽缩放）

use crate::i18n as tr;
use crate::catalog::{AppNode, AppNodeKind, CatalogResult, matches_query, scan_catalog};
use crate::config::{AppConfig, ConfigStore, Tile, TileGroup, TileKind, TileMetrics, TileSize};
use crate::icon::IconCache;
use crate::layout::{
    append_tiles_after_last_row, compact_empty_rows, layout_group_tiles, layout_groups_canvas, lift_groups_after_change,
    lift_groups_below_shrunk, natural_column_widths, normalize_group_widths, snap_board_width,
};
use crate::live::{LiveTileManager, weekday_label};
use crate::shortcut::{persist_target, resolve_target};
use crate::ui::drag::{
    ActiveDrag, PendingDrag, finish_drag, start_drag, tick_drag_timers, update_drag,
};
use crate::ui::search_input::{SearchInput, SearchInputEvent};
use crate::ui::theme::ThemePalette;
use crate::updater::Updater;
use crate::win32::{ModalPickField, SystemEvent};
use crate::win32::hook::{self, button_on_monitor};
use crate::win32::monitors::{Rect32, ShowAnchor, at_cursor, compute_window_rect, from_handle, handle_from_rect, primary};
use crate::win32::shell::{
    cursor_pos, documents_dir, foreground_process_id, is_lbutton_down, is_point_in_own_process, launch,
    launch_with_options, move_to_recycle_bin, open_location, pick_file_async, pick_folder_async,
    pictures_dir, power_lock, power_restart, power_shutdown, power_sign_out, power_sleep,
    update_hotkey, update_tray_visible, user_profile_dir,
};
use crate::win32::window_fx;
use chrono::Datelike;
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::{
    Anchor, AnyElement, AnyView, App, Bounds, Context, CursorStyle, Div, Entity, ExternalPaths, FocusHandle,
    Focusable, ImageSource, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, img,
    anchored, linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgba, size,
};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

const RAIL_WIDTH: f32 = 48.0;
/// 磁贴区左右内边距合计
const BOARD_PADDING: f32 = 32.0;
const MIN_WIN_WIDTH: f64 = 420.0;
const MIN_WIN_HEIGHT: f64 = 380.0;
/// 开始屏幕界面字体
const UI_FONT: &str = "Microsoft YaHei UI";
/// 应用列表项名称字号
const APP_NAME_SIZE: f32 = 14.0;

/// 经典 Win10/11 磁贴色板（与 C# 版一致）
pub const TILE_COLOR_SWATCHES: &[(fn() -> &'static str, &str)] = &[
    (tr::sky, "#0078D7"),
    (tr::teal, "#008272"),
    (tr::green, "#107C10"),
    (tr::amber, "#D83B01"),
    (tr::red, "#E81123"),
    (tr::rose, "#C30052"),
    (tr::violet, "#881798"),
    (tr::indigo, "#5C2D91"),
    (tr::blue, "#004E8C"),
    (tr::ocean, "#0063B1"),
    (tr::slate, "#4C4A48"),
    (tr::charcoal, "#2B2B2B"),
];

/// 使用 Windows 11 原生 `Segoe Fluent Icons`（回退 `Segoe MDL2 Assets`）渲染线性图标
pub fn fluent_icon(glyph: &'static str, size: f32, color: gpui::Rgba) -> Div {
    div()
        .font_family("Segoe Fluent Icons")
        .text_size(px(size))
        .line_height(px(size))
        .text_color(color)
        .flex()
        .items_center()
        .justify_center()
        .child(glyph)
}

/// 原生风格工具提示视图
struct TipView {
    text: SharedString,
    bg: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
    radius: f32,
    rail_anchor: Option<Point<Pixels>>,
}

impl Render for TipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let card = div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(self.radius))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_md()
            .text_size(px(12.0))
            .text_color(self.fg)
            .child(self.text.clone());
        if let Some(position) = self.rail_anchor {
            anchored()
                .anchor(Anchor::LeftCenter)
                .position(position)
                .snap_to_window()
                .child(card)
                .into_any_element()
        } else {
            card.into_any_element()
        }
    }
}

fn build_tooltip(
    text: impl Into<SharedString>,
    t: ThemePalette,
) -> impl Fn(&mut Window, &mut App) -> AnyView {
    tooltip_at(text.into(), t, || None)
}

fn tooltip_at(
    text: SharedString,
    t: ThemePalette,
    anchor: impl Fn() -> Option<Point<Pixels>>,
) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |_window, cx| {
        cx.new(|_| TipView {
            rail_anchor: anchor(),
            text: text.clone(),
            bg: t.menu_bg,
            border: t.menu_border,
            fg: t.fg,
            radius: if t.win11_round { 6.0 } else { 0.0 },
        })
        .into()
    }
}

/// 保留 GPUI 的悬停延迟和离开隐藏行为，仅将提示定位到按钮右侧。
fn rail_button(id: &'static str, label: &'static str, t: ThemePalette) -> gpui::Stateful<Div> {
    const BUTTON_SIZE: f32 = 36.0;
    let anchor = std::rc::Rc::new(std::cell::Cell::new(None));
    let measured = anchor.clone();
    div()
        .on_children_prepainted(move |children, _, _| {
            // 唯一子元素是居中的图标。用按钮半宽计算右边缘，避免不同字形影响间距。
            if let Some(icon) = children.first() {
                let offset = point(px(BUTTON_SIZE / 2.0 + 8.0), px(0.0));
                measured.set(Some(icon.center() + offset));
            }
        })
        .id(id)
        .w(px(BUTTON_SIZE))
        .h(px(BUTTON_SIZE))
        .rounded(px(t.item_radius))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(t.hover_fill))
        .tooltip_show_delay(Duration::from_millis(250))
        .tooltip(tooltip_at(label.into(), t, move || anchor.get()))
}

/// 应用列表中应用与文件夹共用的行容器。
/// 子元素须依次为图标、名称，之后可带一个尾部图标；名称显示不全时，悬停会在该行右侧提示完整名称。
fn app_list_row(
    id: String,
    name: SharedString,
    show_tip: bool,
    t: ThemePalette,
) -> gpui::Stateful<Div> {
    const PADDING_RIGHT: f32 = 10.0;
    // 每次布局后记录（名称可用宽度，提示框左侧中点），供悬停时使用
    let layout = std::rc::Rc::new(std::cell::Cell::new(None));
    let measured = layout.clone();
    div()
        .on_children_prepainted(move |children, _, _| {
            if let (Some(label), Some(last)) = (children.get(1), children.last()) {
                let anchor = point(last.right() + px(PADDING_RIGHT + 14.0), label.center().y);
                measured.set(Some((label.size.width, anchor)));
            }
        })
        .id(SharedString::from(id))
        .h(px(40.0))
        .px(px(PADDING_RIGHT))
        .rounded(px(t.item_radius))
        .flex()
        .items_center()
        .gap(px(12.0))
        .cursor_pointer()
        .hover(move |s| s.bg(t.hover_fill))
        .when(show_tip, |el| {
            el.tooltip_show_delay(Duration::from_millis(350))
                .tooltip(move |window, cx| {
                    // 提示框在界面根容器之外构建，需指定与列表相同的字体，才能量出名称的真实宽度
                    let mut style = window.text_style();
                    style.font_family = UI_FONT.into();
                    let full_width = window
                        .text_system()
                        .layout_line(
                            name.as_ref(),
                            px(APP_NAME_SIZE),
                            &[style.to_run(name.len())],
                            None,
                        )
                        .width;
                    match layout.get() {
                        Some((available, anchor)) if full_width > available => {
                            tooltip_at(name.clone(), t, move || Some(anchor))(window, cx)
                        }
                        // 名称已完整显示，不需要提示
                        _ => cx.new(|_| gpui::Empty).into(),
                    }
                })
        })
}

/// 应用列表项的名称，放不下时末尾显示省略号
fn app_list_name(name: SharedString, t: ThemePalette) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .truncate()
        .text_size(px(APP_NAME_SIZE))
        .text_color(t.fg)
        .child(name)
}

/// 弹出菜单类型
#[derive(Debug, Clone)]
enum PopupMenu {
    Power,
    Tile {
        group_idx: usize,
        tile_idx: usize,
        pos: Point<Pixels>,
    },
    App {
        name: String,
        target: String,
        pos: Point<Pixels>,
    },
    /// 应用列表中的文件夹
    Folder {
        name: String,
        /// 文件夹目录路径（无法取得时为 `None`，不提供固定与打开位置）
        target: Option<String>,
        pos: Point<Pixels>,
    },
    Canvas {
        pos: Point<Pixels>,
    },
}

/// 删除分组时其中磁贴的去向
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileFate {
    /// 移入指定分组（删除前的分组索引）
    MoveTo(usize),
    /// 没有其他分组可移入时：保留磁贴，原分组改为未命名分组
    KeepUnnamed,
    /// 连同磁贴一起删除
    Delete,
}

/// 分组显示名称（未命名时给出占位文字）
fn group_display_name(g: &TileGroup) -> String {
    let n = g.name.trim();
    if n.is_empty() { tr::unnamed().to_string() } else { n.to_string() }
}

/// 居中内联模态对话框（全程 `.occlude()` 渲染，不创建阻塞式 OS 弹窗）
#[derive(Debug, Clone)]
enum ModalDialog {
    /// 重命名磁贴
    RenameTile { group_idx: usize, tile_idx: usize },
    /// 一站式磁贴启动设置（目标路径/网址、启动参数、工作目录、自定义图标、始终以管理员身份运行）
    TileLaunchSettings {
        group_idx: usize,
        tile_idx: usize,
        run_as_admin: bool,
    },
    /// 空白处右键「添加网址 / 路径…」
    AddUrlOrPath,
    /// 删除含磁贴分组的确认对话框（`fate` 为当前选中的磁贴去向）
    DeleteGroup { group_idx: usize, fate: TileFate },
    /// 删除开始菜单快捷方式确认对话框（移入回收站）
    DeleteShortcut { name: String, target: String },
}

/// 底部 Toast / 撤销条状态
#[derive(Clone)]
struct ToastState {
    message: String,
    undo_groups: Option<Vec<TileGroup>>,
    created_at: Instant,
    duration: Duration,
}

/// 窗口八方向边缘拖拽缩放方向
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeDir {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// 正在进行的窗口边缘拖拽会话（在 16ms 协程中脱离 GPUI 借用执行 `place_only`）
#[derive(Debug, Clone, Copy)]
struct ResizeSession {
    dir: ResizeDir,
    start_cursor: (i32, i32),
    start_rect: Rect32,
    anchor: ShowAnchor,
}

/// 带自绘滚动条的滚动区域
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollArea {
    /// 左侧应用列表
    Apps,
    /// 右侧磁贴画布
    Tiles,
}

/// 滚动条滑块拖拽会话
#[derive(Debug, Clone, Copy)]
struct ScrollbarDrag {
    /// 正在滚动的区域
    area: ScrollArea,
    /// 按下滑块时的窗口逻辑 Y 坐标
    start_mouse_y: f32,
    /// 按下滑块时的正向滚动偏移（0..=max_off）
    start_scroll_y: f32,
}

/// 展平后的应用列表行（便于渲染与按索引滚动定位）
enum ListRow {
    Header(String),
    Folder {
        name: String,
        target: Option<String>,
        expanded: bool,
    },
    App {
        name: String,
        target: String,
        indented: bool,
        pinned: bool,
    },
}

/// 延迟到 GPUI `App` 可变借用释放后再执行的 Win32 窗口操作
///
/// 避免在 `on_click` / `this.update` 借用期内同步触发 `WM_ACTIVATE` / `WM_SIZE` 等 `WndProc` 回调导致 `RefCell already borrowed` panic。
enum PendingWinOp {
    Show {
        hwnd: HWND,
        rect: Rect32,
        scale: f64,
        win11_round: bool,
        blur: bool,
        tint_abgr: u32,
        /// 换到另一台显示器显示：保持 DWM 隐身，待按新缩放绘制一帧后再显现
        keep_cloaked: bool,
    },
    Hide {
        hwnd: HWND,
    },
    Resize {
        hwnd: HWND,
        rect: Rect32,
        scale: f64,
        win11_round: bool,
    },
    RefreshAppearance {
        hwnd: HWND,
        rect: Rect32,
        scale: f64,
        win11_round: bool,
        blur: bool,
        tint_abgr: u32,
    },
    RefreshAcrylic {
        hwnd: HWND,
        blur: bool,
        tint_abgr: u32,
    },
}

/// 列表状态（展开收起、宽度）和目标宽度在同一次更新中改变，Win32 调整窗口则要等 GPUI 释放借用。
/// 这期间视口仍是旧尺寸，不能用它覆盖目标宽度，否则展开列表时会临时少一列。
fn layout_window_width(cached: f32, viewport: f32, pending: Option<&PendingWinOp>) -> f32 {
    let resizing = matches!(
        pending,
        Some(PendingWinOp::Resize { .. } | PendingWinOp::RefreshAppearance { .. })
    );
    if viewport > 100.0 && !resizing {
        viewport
    } else {
        cached
    }
}

fn exec_win_op(op: PendingWinOp) -> bool {
    match op {
        PendingWinOp::Show {
            hwnd,
            rect,
            scale,
            win11_round,
            blur,
            tint_abgr,
            keep_cloaked,
        } => {
            window_fx::place_and_show(hwnd, rect, scale, win11_round, blur, tint_abgr, keep_cloaked);
            true
        }
        PendingWinOp::Hide { hwnd } => {
            window_fx::hide_window(hwnd);
            window_fx::empty_working_set();
            false
        }
        PendingWinOp::Resize {
            hwnd,
            rect,
            scale,
            win11_round,
        } => {
            window_fx::place_only(hwnd, rect, scale, win11_round);
            true
        }
        PendingWinOp::RefreshAppearance {
            hwnd,
            rect,
            scale,
            win11_round,
            blur,
            tint_abgr,
        } => {
            window_fx::place_only(hwnd, rect, scale, win11_round);
            window_fx::set_acrylic(hwnd, blur, tint_abgr);
            true
        }
        PendingWinOp::RefreshAcrylic {
            hwnd,
            blur,
            tint_abgr,
        } => {
            window_fx::set_acrylic(hwnd, blur, tint_abgr);
            false
        }
    }
}

/// 只响应实际的前台切换。Windows 可能拒绝激活置顶窗口，不能因为打开时
/// 仍是原应用在前台就立即收起。切换中短暂的空句柄也不能覆盖上次有效记录。
fn switched_to_other_app(previous: &mut Option<u32>, current: Option<u32>) -> bool {
    let Some(pid) = current else {
        return false;
    };
    let old = previous.replace(pid);
    pid != std::process::id() && old.is_some_and(|last| last != pid)
}

/// 开始屏幕核心视图实体
pub struct StartView {
    cfg: AppConfig,
    theme: ThemePalette,
    focus_handle: FocusHandle,
    hwnd: Option<HWND>,
    current_anchor: Option<ShowAnchor>,
    visible: bool,
    visible_flag: Arc<AtomicBool>,
    keep_open: bool,
    foreground_pid: Option<u32>,
    last_show_at: Instant,
    /// 上次显示所在显示器句柄（换屏显示时需等新缩放绘制完成再显现）
    last_shown_monitor: Option<isize>,
    /// 等待显现的隐身窗口：(hwnd, 目标缩放, 开始时刻, 已按目标缩放绘制的帧数)
    reveal_pending: Option<(HWND, f64, Instant, u8)>,
    hidden_since: Option<Instant>,
    idle_trimmed: bool,
    pending_win_op: Option<PendingWinOp>,
    event_tx: Sender<SystemEvent>,
    updater: Updater,

    // 应用目录与搜索状态
    catalog: CatalogResult,
    catalog_rx: Option<Receiver<CatalogResult>>,
    expanded_folders: HashSet<String>,
    search_input: Entity<SearchInput>,
    _search_sub: Subscription,
    search_query: String,
    selected_search_idx: usize,
    app_scroll: ScrollHandle,
    tiles_scroll: ScrollHandle,
    letter_overlay: bool,

    // 实时拖拽状态（磁贴 / 应用列表 / 分组）
    pending_drag: Option<PendingDrag>,
    active_drag: Option<ActiveDrag>,
    /// 拖拽到下边缘顶底时按需推进的临时内容高度（初始为 0，平时不增加任何高度，避免滚动条跳动）
    drag_scroll_target_h: f32,

    // 图标与动态磁贴/背景图缓存
    icons: IconCache,
    live: LiveTileManager,

    // 弹出菜单、分组标题就地编辑与居中对话框
    popup: Option<PopupMenu>,
    editing_group: Option<usize>,
    modal: Option<ModalDialog>,
    inline_input: Entity<SearchInput>,
    _inline_sub: Subscription,
    // 一站式磁贴启动设置 / 添加路径表单输入框
    form_target_input: Entity<SearchInput>,
    form_args_input: Entity<SearchInput>,
    form_workdir_input: Entity<SearchInput>,
    form_icon_input: Entity<SearchInput>,
    _form_subs: Vec<Subscription>,

    // 悬停高亮状态
    hovered_tile: Option<(usize, usize)>,
    hovered_group: Option<usize>,
    /// 鼠标当前所在的滚动区域（用于控制浅色滚动条显隐）
    scroll_area_hovered: Option<ScrollArea>,
    /// 鼠标当前悬停在哪个区域的滚动条上
    scrollbar_hovered: Option<ScrollArea>,
    /// 正在按住滚动条滑块拖动
    scrollbar_drag: Option<ScrollbarDrag>,
    /// 上次检查时应用列表与磁贴画布各自的 `(滚动偏移, 最大可滚动距离)`，变化时重绘以同步滚动条
    last_scroll_state: [(f32, f32); 2],
    /// 外部固定后短暂高亮的磁贴 ID
    highlight_tile_id: Option<(String, Instant)>,

    // 窗口边缘拖拽缩放状态
    resize_session: Option<ResizeSession>,

    // 底部操作反馈（含撤销快照）
    toast: Option<ToastState>,

    // 缓存窗口宽度与最近一次渲染 DPI 缩放，用于跨屏切换时自动同步布局与 IME 坐标
    last_window_width: f32,
    last_scale_factor: f32,
}

impl StartView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: AppConfig,
        event_tx: Sender<SystemEvent>,
        event_rx: Receiver<SystemEvent>,
        updater: Updater,
        initial_show: bool,
        initial_pin: Option<String>,
        initial_open_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = ThemePalette::from_config(&cfg);
        let focus_handle = cx.focus_handle();
        let hwnd = window_fx::hwnd_from_handle(window);

        if let Some(h) = hwnd {
            window_fx::configure_start_window(h);
            let mon = if cfg.win_key_monitor == "Primary" {
                primary()
            } else {
                at_cursor()
            };
            let init_rect = compute_window_rect(
                &cfg,
                ShowAnchor {
                    monitor: mon,
                    button: button_on_monitor(mon.handle),
                },
                cfg.window_width().max(380.0),
            );
            window_fx::set_corner_style(
                h,
                theme.win11_round,
                mon.scale,
                init_rect.width(),
                init_rect.height(),
            );
            window_fx::set_acrylic(h, cfg.blur_background, theme.acrylic_tint_abgr);
        }

        // 异步扫描开始菜单与应用目录
        let (cat_tx, cat_rx) = unbounded();
        std::thread::Builder::new()
            .name("AppCatalog".to_string())
            .spawn(move || {
                let res = scan_catalog();
                let _ = cat_tx.send(res);
            })
            .ok();

        let last_window_width = cfg.width as f32;
        let visible_flag = Arc::new(AtomicBool::new(initial_show));
        let search_input = cx.new(|cx| SearchInput::new(theme, Arc::clone(&visible_flag), cx));
        let _search_sub =
            cx.subscribe(&search_input, |this: &mut Self, _, ev: &SearchInputEvent, cx| {
                match ev {
                    SearchInputEvent::Changed(text) => {
                        this.search_query = text.clone();
                        this.selected_search_idx = 0;
                        this.letter_overlay = false;
                        cx.notify();
                    }
                    SearchInputEvent::MoveDown => {
                        if !this.search_query.is_empty() {
                            let count = this.filtered_apps().len();
                            if count > 0 {
                                this.selected_search_idx = (this.selected_search_idx + 1) % count;
                                cx.notify();
                            }
                        }
                    }
                    SearchInputEvent::MoveUp => {
                        if !this.search_query.is_empty() {
                            let count = this.filtered_apps().len();
                            if count > 0 {
                                this.selected_search_idx =
                                    (this.selected_search_idx + count - 1) % count;
                                cx.notify();
                            }
                        }
                    }
                    SearchInputEvent::Submit => {
                        if !this.search_query.is_empty() {
                            let target_opt = {
                                let apps = this.filtered_apps();
                                apps.get(this.selected_search_idx)
                                    .or_else(|| apps.first())
                                    .and_then(|app| app.target.clone())
                            };
                            if let Some(target) = target_opt {
                                this.launch_app_item(&target, None, None, false);
                                cx.notify();
                            }
                        }
                    }
                    SearchInputEvent::Cancel => {
                        if this.letter_overlay {
                            this.letter_overlay = false;
                        } else if this.popup.is_some() {
                            this.popup = None;
                        } else {
                            this.hide_start();
                        }
                        cx.notify();
                    }
                }
            });

        // 复用原生 IME 单行输入框作为分组重命名与模态框输入
        let inline_input = cx.new(|cx| {
            SearchInput::with_placeholder(tr::name_hint, theme, Arc::clone(&visible_flag), cx)
        });
        let _inline_sub =
            cx.subscribe(&inline_input, |this: &mut Self, _, ev: &SearchInputEvent, cx| {
                match ev {
                    SearchInputEvent::Submit => {
                        this.commit_inline_edit(cx);
                        cx.notify();
                    }
                    SearchInputEvent::Cancel => {
                        this.editing_group = None;
                        this.modal = None;
                        cx.notify();
                    }
                    _ => {}
                }
            });

        // 一站式磁贴启动设置 / 添加路径表单的 4 个原生 IME 输入框
        let form_target_input = cx.new(|cx| {
            SearchInput::with_placeholder(
                tr::path_hint,
                theme,
                Arc::clone(&visible_flag),
                cx,
            )
        });
        let form_args_input = cx.new(|cx| {
            SearchInput::with_placeholder(tr::args_hint, theme, Arc::clone(&visible_flag), cx)
        });
        let form_workdir_input = cx.new(|cx| {
            SearchInput::with_placeholder(tr::workdir_hint, theme, Arc::clone(&visible_flag), cx)
        });
        let form_icon_input = cx.new(|cx| {
            SearchInput::with_placeholder(tr::icon_hint, theme, Arc::clone(&visible_flag), cx)
        });
        let mut _form_subs = Vec::new();
        for inp_ent in [
            &form_target_input,
            &form_args_input,
            &form_workdir_input,
            &form_icon_input,
        ] {
            _form_subs.push(cx.subscribe(
                inp_ent,
                |this: &mut Self, _, ev: &SearchInputEvent, cx| match ev {
                    SearchInputEvent::Submit => {
                        this.commit_modal_form(cx);
                        cx.notify();
                    }
                    SearchInputEvent::Cancel => {
                        this.modal = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
        }

        let mut live = LiveTileManager::new();
        live.sync_background_image(cfg.background_image.as_deref());

        let mut view = Self {
            cfg,
            theme,
            focus_handle,
            hwnd,
            current_anchor: None,
            visible: initial_show,
            visible_flag,
            keep_open: false,
            foreground_pid: None,
            last_show_at: Instant::now(),
            last_shown_monitor: None,
            reveal_pending: None,
            hidden_since: if initial_show {
                None
            } else {
                Some(Instant::now())
            },
            idle_trimmed: false,
            pending_win_op: None,
            event_tx: event_tx.clone(),
            updater,
            catalog: CatalogResult::default(),
            catalog_rx: Some(cat_rx),
            expanded_folders: HashSet::new(),
            search_input,
            _search_sub,
            search_query: String::new(),
            selected_search_idx: 0,
            app_scroll: ScrollHandle::new(),
            tiles_scroll: ScrollHandle::new(),
            letter_overlay: false,
            pending_drag: None,
            active_drag: None,
            drag_scroll_target_h: 0.0,
            icons: IconCache::new(),
            live,
            popup: None,
            editing_group: None,
            modal: None,
            inline_input,
            _inline_sub,
            form_target_input,
            form_args_input,
            form_workdir_input,
            form_icon_input,
            _form_subs,
            hovered_tile: None,
            hovered_group: None,
            scroll_area_hovered: None,
            scrollbar_hovered: None,
            scrollbar_drag: None,
            last_scroll_state: [(0.0, 0.0); 2],
            highlight_tile_id: None,
            resize_session: None,
            toast: None,
            last_window_width,
            last_scale_factor: window.scale_factor(),
        };

        view.compact_all_groups();

        if let Some(pin_path) = initial_pin {
            view.pin_from_external(&pin_path, cx);
        } else if initial_open_settings {
            view.hide_start();
            let _ = event_tx.try_send(SystemEvent::OpenSettings);
        } else if initial_show {
            let init_anchor = view.keyboard_anchor();
            view.show_start(init_anchor, cx);
        } else if let Some(h) = hwnd {
            view.pending_win_op = Some(PendingWinOp::Hide { hwnd: h });
        }

        // 后台协程：以 16ms 间隔消费 Win32 Hook/托盘/设置事件、图标与照片就绪通知、窗口缩放与待执行窗口操作
        cx.spawn(async move |this, cx| {
            let mut tick_count: u64 = 0;
            // 已置顶的设置窗口句柄及当时开始屏幕的显示时刻（开始屏幕重新显示后需再次压到其上方）
            let mut settings_raised: Option<(isize, Instant)> = None;
            loop {
                let mut events = Vec::new();
                while let Ok(ev) = event_rx.try_recv() {
                    events.push(ev);
                }

                // 在 `this.update` 借用期内仅更新纯内存状态并取出待执行的 Win32 操作
                let step_result = this.update(cx, |view, cx| {
                    let mut need_notify = false;
                    // None=不打开设置；Some(None)=打开默认页；Some(Some(tab))=直达指定页
                    let mut open_settings_tab: Option<Option<crate::ui::settings_view::SettingsTab>> =
                        None;
                    let mut tray_menu_pos: Option<(i32, i32)> = None;
                    let mut global_click_pos: Option<(i32, i32)> = None;

                    for ev in events {
                        match ev {
                            SystemEvent::OpenSettings => {
                                open_settings_tab = Some(None);
                            }
                            SystemEvent::OpenAbout => {
                                open_settings_tab =
                                    Some(Some(crate::ui::settings_view::SettingsTab::About));
                            }
                            SystemEvent::TrayContextMenu(x, y) => {
                                tray_menu_pos = Some((x, y));
                            }
                            SystemEvent::GlobalMouseDown(x, y) => {
                                global_click_pos = Some((x, y));
                                view.handle_system_event(SystemEvent::GlobalMouseDown(x, y), cx);
                                need_notify = true;
                            }
                            other => {
                                view.handle_system_event(other, cx);
                                need_notify = true;
                            }
                        }
                    }

                    // 部分启动器可能截走全局鼠标事件。复用现有消息循环检测前台切换，
                    // 在拖拽、预览和弹窗期间也更新记录，避免操作结束后补触发收起。
                    if view.visible
                        && !matches!(view.pending_win_op, Some(PendingWinOp::Show { .. }))
                        && switched_to_other_app(&mut view.foreground_pid, foreground_process_id())
                        && view.can_auto_hide()
                    {
                        view.hide_start();
                        need_notify = true;
                    }

                    // 处理正在进行的边缘拖拽缩放（脱离 GPUI 借用后执行 SetWindowPos）
                    let mut live_resize_op: Option<PendingWinOp> = None;
                    if let Some(sess) = view.resize_session {
                        if is_lbutton_down() {
                            if let Some(cur) = cursor_pos() {
                                let new_rect = compute_drag_resize_rect(sess, cur);
                                if let Some(h) = view.hwnd {
                                    view.last_window_width =
                                        (new_rect.width() as f64 / sess.anchor.monitor.scale.max(0.5))
                                            as f32;
                                    live_resize_op = Some(PendingWinOp::Resize {
                                        hwnd: h,
                                        rect: new_rect,
                                        scale: sess.anchor.monitor.scale,
                                        win11_round: view.theme.win11_round,
                                    });
                                    need_notify = true;
                                }
                            }
                        } else {
                            // 松开鼠标左键：贴齐宽度并持久化
                            if let Some(cur) = cursor_pos() {
                                let raw_rect = compute_drag_resize_rect(sess, cur);
                                view.finish_resize(sess, raw_rect);
                                need_notify = true;
                            } else {
                                view.resize_session = None;
                            }
                        }
                    }

                    // 拖拽期间驱动窗口外鼠标坐标同步、定时触发（400ms 右缘加宽 / 350ms 空白新建分组 / 250ms 分组新建右列）、上下边缘滚屏与防粘手松手兜底
                    if view.active_drag.is_some() {
                        if !is_lbutton_down() {
                            view.commit_active_drag();
                            need_notify = true;
                        } else {
                            // 鼠标移出开始屏幕窗口边界（例如向右拖出窗口新建分组列）时，GPUI 不再派发 MouseMoveEvent，
                            // 这里用 Win32 全局光标坐标换算窗口内逻辑坐标继续驱动拖拽。
                            if let (Some(hwnd), Some(anchor), Some(cur)) =
                                (view.hwnd, view.current_anchor, cursor_pos())
                            {
                                if let Some(wrect) = window_fx::window_rect(hwnd) {
                                    let scale = anchor.monitor.scale.max(0.5) as f32;
                                    let win_pos = (
                                        (cur.0 - wrect.l) as f32 / scale,
                                        (cur.1 - wrect.t) as f32 / scale,
                                    );
                                    let prev_pos = view
                                        .active_drag
                                        .as_ref()
                                        .map(|d| d.cursor_win())
                                        .unwrap_or(win_pos);
                                    let outside_win = cur.0 < wrect.l
                                        || cur.0 > wrect.r
                                        || cur.1 < wrect.t
                                        || cur.1 > wrect.b;
                                    if outside_win
                                        && ((win_pos.0 - prev_pos.0).abs() > 1.0
                                            || (win_pos.1 - prev_pos.1).abs() > 1.0)
                                    {
                                        let (cpos, in_board) = view.board_content_pos(win_pos);
                                        let avail_w = view.board_avail_width();
                                        let max_avail_w = view.max_board_avail_width();
                                        let metrics = TileMetrics::from_config(&view.cfg);
                                        if let Some(ref mut drag) = view.active_drag {
                                            drag.set_cursor_win(win_pos);
                                            if update_drag(
                                                drag,
                                                &mut view.cfg,
                                                avail_w,
                                                max_avail_w,
                                                metrics,
                                                cpos,
                                                in_board,
                                                false,
                                            ) {
                                                view.ensure_width_for_groups();
                                            }
                                            need_notify = true;
                                        }
                                    }
                                }
                            }

                            let avail_w = view.board_avail_width();
                            let max_avail_w = view.max_board_avail_width();
                            let metrics = TileMetrics::from_config(&view.cfg);
                            if let Some(ref mut drag) = view.active_drag {
                                if tick_drag_timers(
                                    drag,
                                    &mut view.cfg,
                                    avail_w,
                                    max_avail_w,
                                    metrics,
                                ) {
                                    view.ensure_width_for_groups();
                                    need_notify = true;
                                }
                            }
                            if view.auto_scroll_board_during_drag() {
                                need_notify = true;
                            }
                        }
                    } else if view.pending_drag.is_some() && !is_lbutton_down() {
                        view.pending_drag = None;
                    }

                    // 滚动条滑块拖拽：窗口外继续跟随与防粘手松手兜底
                    if view.scrollbar_drag.is_some() {
                        if !is_lbutton_down() {
                            view.scrollbar_drag = None;
                            need_notify = true;
                        } else if let (Some(hwnd), Some(anchor), Some(cur)) =
                            (view.hwnd, view.current_anchor, cursor_pos())
                        {
                            if let Some(wrect) = window_fx::window_rect(hwnd) {
                                let scale = anchor.monitor.scale.max(0.5) as f32;
                                let win_y = (cur.1 - wrect.t) as f32 / scale;
                                if view.update_scrollbar_drag(win_y) {
                                    need_notify = true;
                                }
                            }
                        }
                    }

                    // 监听滚动偏移与内容高度变化（滚轮、字母跳转、展开文件夹、搜索过滤后同步自绘滚动条）
                    if view.visible {
                        let state = [ScrollArea::Apps, ScrollArea::Tiles].map(|area| {
                            let handle = view.scroll_handle(area);
                            (f32::from(handle.offset().y), f32::from(handle.max_offset().y))
                        });
                        let changed = state.iter().zip(&view.last_scroll_state).any(|(a, b)| {
                            (a.0 - b.0).abs() > 0.5 || (a.1 - b.1).abs() > 0.5
                        });
                        if changed {
                            view.last_scroll_state = state;
                            need_notify = true;
                        }
                    }

                    // 检查应用目录扫描结果
                    if let Some(rx) = &view.catalog_rx {
                        if let Ok(res) = rx.try_recv() {
                            view.catalog = res;
                            view.catalog_rx = None;
                            need_notify = true;
                        }
                    }

                    // 检查新加载完成的图标与照片/背景图
                    if view.icons.poll_updates() {
                        need_notify = true;
                    }
                    if view.live.poll_updates(&view.cfg) {
                        need_notify = true;
                    }

                    // 清理过期 Toast 与新固定磁贴高亮
                    if let Some(toast) = &view.toast {
                        if toast.created_at.elapsed() > toast.duration {
                            view.toast = None;
                            need_notify = true;
                        }
                    }
                    if let Some((_, at)) = &view.highlight_tile_id {
                        if at.elapsed() > Duration::from_secs(3) {
                            view.highlight_tile_id = None;
                            need_notify = true;
                        }
                    }

                    // 窗口可见时每秒驱动一次动态磁贴采样与轮播
                    if view.visible && tick_count % 60 == 0 {
                        if view.live.tick_second(&view.cfg) {
                            need_notify = true;
                        }
                    }

                    // 窗口隐藏超过 30 秒后释放应用列表临时图标缓存与工作集内存
                    if !view.visible && !view.idle_trimmed {
                        if let Some(since) = view.hidden_since {
                            if since.elapsed() > Duration::from_secs(30) {
                                view.icons.clear_transient();
                                window_fx::empty_working_set();
                                view.idle_trimmed = true;
                            }
                        }
                    }

                    // 换屏显示：已按新缩放绘制过一帧（再隔一个周期确保已上屏）或等待超时后取消隐身
                    let reveal = match view.reveal_pending {
                        Some((hwnd, _, since, frames))
                            if !view.visible
                                || frames >= 2
                                || since.elapsed() > Duration::from_millis(400) =>
                        {
                            view.reveal_pending = None;
                            Some(hwnd)
                        }
                        Some(_) => {
                            need_notify = true;
                            None
                        }
                        None => None,
                    };

                    if need_notify {
                        cx.notify();
                    }

                    let op = live_resize_op.or_else(|| view.pending_win_op.take());
                    let cfg_snap = open_settings_tab.map(|tab| {
                        (
                            view.cfg.clone(),
                            view.event_tx.clone(),
                            view.updater.clone(),
                            tab,
                        )
                    });
                    let tray_payload = tray_menu_pos.map(|(x, y)| {
                        (
                            x,
                            y,
                            view.cfg.clone(),
                            view.event_tx.clone(),
                            view.updater.clone(),
                        )
                    });
                    let start_shown = view.visible.then_some(view.last_show_at);
                    (op, cfg_snap, tray_payload, global_click_pos, start_shown, reveal)
                });

                match step_result {
                    Ok((
                        op,
                        open_settings_payload,
                        tray_menu_payload,
                        global_click_pos,
                        start_shown,
                        reveal,
                    )) => {
                        if let Some(op) = op {
                            let showing = matches!(op, PendingWinOp::Show { .. });
                            if exec_win_op(op) {
                                let _ = this.update(cx, |view, cx| {
                                    // 激活后立即记录前台，避免漏掉下一轮消息循环前的快速切换。
                                    if showing {
                                        view.foreground_pid = foreground_process_id();
                                    }
                                    cx.notify();
                                });
                            }
                        }
                        if let Some(h) = reveal {
                            window_fx::set_cloaked(h, false);
                        }
                        // 开始屏幕是置顶窗口：显示期间把设置窗口一并置顶并压在其上方，
                        // 方便边调整设置边查看效果；开始屏幕隐藏后恢复为普通窗口
                        let settings = crate::ui::settings_view::settings_hwnd();
                        match (settings, start_shown) {
                            (Some(h), Some(shown_at)) => {
                                if settings_raised != Some((h.0 as isize, shown_at)) {
                                    window_fx::set_topmost(h, true);
                                    settings_raised = Some((h.0 as isize, shown_at));
                                }
                            }
                            _ => {
                                if let Some((raw, _)) = settings_raised.take() {
                                    if let Some(h) = settings.filter(|h| h.0 as isize == raw) {
                                        window_fx::set_topmost(h, false);
                                    }
                                }
                            }
                        }
                        if let Some((gx, gy)) = global_click_pos {
                            let _ = cx.update(|app| {
                                crate::ui::tray_menu::close_if_outside(gx, gy, app);
                            });
                        }
                        if let Some((tx_x, tx_y, cfg_snap, tx_clone, updater_clone)) =
                            tray_menu_payload
                        {
                            let _ = cx.update(|app| {
                                crate::ui::tray_menu::toggle_or_open_tray_menu(
                                    tx_x,
                                    tx_y,
                                    cfg_snap,
                                    tx_clone,
                                    updater_clone,
                                    app,
                                );
                            });
                        }
                        if let Some((cfg_snap, tx_clone, updater_clone, tab)) =
                            open_settings_payload
                        {
                            let _ = cx.update(|app| {
                                crate::ui::settings_view::open_or_focus_settings(
                                    cfg_snap,
                                    tx_clone,
                                    updater_clone,
                                    tab,
                                    app,
                                );
                            });
                        }
                    }
                    Err(_) => break,
                }

                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                tick_count = tick_count.wrapping_add(1);
            }
        })
        .detach();

        view
    }

    /// 键盘 / 快捷键 / 托盘触发时的默认锚点
    fn keyboard_anchor(&self) -> ShowAnchor {
        let mon = if self.cfg.win_key_monitor == "Primary" {
            primary()
        } else {
            at_cursor()
        };
        let btn = button_on_monitor(mon.handle);
        ShowAnchor {
            monitor: mon,
            button: btn,
        }
    }

    /// 计算当前有效窗口宽度（应用列表收起时减去列表宽）
    fn effective_dip_width(&self) -> f64 {
        self.cfg.window_width().max(MIN_WIN_WIDTH)
    }

    /// 点击按钮和打字自动展开都需要同步调整窗口，避免应用列表占用磁贴的空间。
    fn set_app_list_collapsed(&mut self, collapsed: bool) {
        self.cfg.app_list_collapsed = collapsed;
        if let (Some(hwnd), Some(anchor)) = (self.hwnd, self.current_anchor) {
            let rect = compute_window_rect(&self.cfg, anchor, self.effective_dip_width());
            self.last_window_width = (rect.width() as f64 / anchor.monitor.scale.max(0.5)) as f32;
            self.pending_win_op = Some(PendingWinOp::Resize {
                hwnd,
                rect,
                scale: anchor.monitor.scale,
                win11_round: self.theme.win11_round,
            });
        }
    }

    /// 拖动边缘/四角松手时贴齐宽度并保存（对齐 C# `EndResize` + `SnapWidthToGroups`）
    fn finish_resize(&mut self, sess: ResizeSession, raw_rect: Rect32) {
        self.resize_session = None;
        let scale = sess.anchor.monitor.scale.max(0.5);
        let raw_dip_w = (raw_rect.width() as f64 / scale).clamp(MIN_WIN_WIDTH, 2200.0);
        let raw_dip_h = (raw_rect.height() as f64 / scale).clamp(MIN_WIN_HEIGHT, 1600.0);

        let vertical_only = matches!(sess.dir, ResizeDir::Top | ResizeDir::Bottom);
        let list_w = self.cfg.visible_list_width();

        let snapped_dip_w = if vertical_only {
            self.effective_dip_width()
        } else {
            // 水平拖动时将右侧磁贴区贴齐到整栏（最少 1 栏），各栏按实际宽度计算
            let metrics = TileMetrics::from_config(&self.cfg);
            let chrome = RAIL_WIDTH as f64 + list_w + BOARD_PADDING as f64;
            let board_w =
                snap_board_width(&self.cfg.groups, metrics, (raw_dip_w - chrome) as f32) as f64;
            (chrome + board_w).ceil().clamp(MIN_WIN_WIDTH, 2200.0)
        };

        // 配置里的宽度始终按列表展开保存，列表收起时补上列表宽
        self.cfg.width = snapped_dip_w - list_w + self.cfg.expanded_list_width();
        self.cfg.height = raw_dip_h.round();
        self.save_config();

        if let Some(hwnd) = self.hwnd {
            let rect = compute_window_rect(&self.cfg, sess.anchor, self.effective_dip_width());
            self.last_window_width = (rect.width() as f64 / scale) as f32;
            self.pending_win_op = Some(PendingWinOp::Resize {
                hwnd,
                rect,
                scale,
                win11_round: self.theme.win11_round,
            });
        }
    }

    fn can_auto_hide(&self) -> bool {
        self.visible
            && !self.keep_open
            && self.resize_session.is_none()
            && self.active_drag.is_none()
            && self.scrollbar_drag.is_none()
            && self.modal.is_none()
    }

    /// 处理底层 Win32 事件与设置中心同步事件
    fn handle_system_event(&mut self, ev: SystemEvent, cx: &mut Context<Self>) {
        match ev {
            SystemEvent::WinTapped | SystemEvent::HotkeyPressed => {
                let anchor = self.keyboard_anchor();
                self.toggle_start(anchor, cx);
            }
            SystemEvent::StartButtonClicked(btn_rect) => {
                let mon = from_handle(handle_from_rect(btn_rect));
                self.toggle_start(
                    ShowAnchor {
                        monitor: mon,
                        button: Some(btn_rect),
                    },
                    cx,
                );
            }
            SystemEvent::GlobalMouseDown(x, y) => {
                // 开始按钮由钩子单独派发，只需避开尚未完成定位的窗口。
                if !self.can_auto_hide()
                    || matches!(self.pending_win_op, Some(PendingWinOp::Show { .. }))
                {
                    return;
                }
                // 点在本进程其他窗口（如设置中心窗口）内时不关闭开始屏幕
                if is_point_in_own_process(x, y) {
                    return;
                }
                if let Some(h) = self.hwnd {
                    if let Some(r) = window_fx::window_rect(h) {
                        if !r.contains(x, y) {
                            self.hide_start();
                        }
                    }
                }
            }
            SystemEvent::ShowRequested | SystemEvent::TrayOpen => {
                let anchor = self.keyboard_anchor();
                self.show_start(anchor, cx);
            }
            SystemEvent::TrayRefresh => {
                self.refresh_apps();
            }
            SystemEvent::TrayOpenConfigDir => {
                let dir = ConfigStore::dir();
                let _ = std::fs::create_dir_all(&dir);
                if let Some(s) = dir.to_str() {
                    launch(s, None, false);
                }
            }
            SystemEvent::AdminRestartReady(enabled) => {
                self.cfg.run_as_admin = enabled;
                ConfigStore::save(&self.cfg);
                hook::stop_hooks();
                cx.quit();
            }
            SystemEvent::TrayExit => {
                ConfigStore::save(&self.cfg);
                hook::stop_hooks();
                cx.quit();
            }
            SystemEvent::ThemeChanged => {
                self.apply_theme_refresh(cx);
            }
            SystemEvent::PinFromExternal(path) => {
                self.pin_from_external(&path, cx);
            }
            SystemEvent::PhotoFolderPicked { tile_id, folder } => {
                for g in &mut self.cfg.groups {
                    for t in &mut g.tiles {
                        if t.id == tile_id {
                            t.target = Some(folder.clone());
                            self.live.reset_photo_tile(&t.id, Some(&folder));
                            self.set_toast(tr::photo_folder(&short_folder_name(&folder)));
                            self.save_config();
                            return;
                        }
                    }
                }
            }
            SystemEvent::SettingsUpdated(new_cfg) => {
                self.apply_settings_from_window(new_cfg, cx);
            }
            SystemEvent::PreviewModeChanged(on) => {
                self.keep_open = on;
                if on {
                    let anchor = self.keyboard_anchor();
                    self.show_start(anchor, cx);
                } else {
                    self.hide_start();
                }
            }
            SystemEvent::ModalFieldPicked { field, path } => match field {
                ModalPickField::TileTarget => {
                    self.form_target_input
                        .update(cx, |inp, cx| inp.set_text(path, false, cx));
                }
                ModalPickField::TileWorkDir => {
                    self.form_workdir_input
                        .update(cx, |inp, cx| inp.set_text(path, false, cx));
                }
                ModalPickField::TileIcon => {
                    self.form_icon_input
                        .update(cx, |inp, cx| inp.set_text(path, false, cx));
                }
                ModalPickField::AddUrlTarget => {
                    let guessed = guess_title_from_target(&path);
                    self.form_target_input
                        .update(cx, |inp, cx| inp.set_text(path, false, cx));
                    if self.form_args_input.read(cx).text().trim().is_empty() {
                        self.form_args_input
                            .update(cx, |inp, cx| inp.set_text(guessed, false, cx));
                    }
                }
            },
            SystemEvent::LaunchFinished { shown_at, target, result } => {
                // 用户可能已经关闭并重新打开了菜单，旧请求不能关闭新菜单。
                if !self.visible || shown_at != self.last_show_at {
                    return;
                }
                match result {
                    Ok(()) if !self.cfg.keep_open_after_launch => self.hide_start(),
                    Ok(()) => {}
                    Err(reason) => {
                        let short = guess_title_from_target(&target);
                        self.toast = Some(ToastState {
                            message: tr::launch_error(&short, &reason),
                            undo_groups: None,
                            created_at: Instant::now(),
                            duration: Duration::from_secs(5),
                        });
                    }
                }
            }
            SystemEvent::OpenSettings
            | SystemEvent::OpenAbout
            | SystemEvent::TrayContextMenu(_, _) => {}
        }
    }

    fn apply_theme_refresh(&mut self, cx: &mut Context<Self>) {
        self.theme = ThemePalette::from_config(&self.cfg);
        let theme = self.theme;
        self.search_input
            .update(cx, |inp, _| inp.update_theme(theme));
        self.inline_input
            .update(cx, |inp, _| inp.update_theme(theme));
        for f in [
            &self.form_target_input,
            &self.form_args_input,
            &self.form_workdir_input,
            &self.form_icon_input,
        ] {
            f.update(cx, |inp, _| inp.update_theme(theme));
        }
        if let Some(hwnd) = self.hwnd {
            self.pending_win_op = Some(PendingWinOp::RefreshAcrylic {
                hwnd,
                blur: self.cfg.blur_background,
                tint_abgr: self.theme.acrylic_tint_abgr,
            });
        }
    }

    /// 接收设置中心发来的最新配置并立即生效（保持当前分组数据不被旧快照覆盖）
    fn apply_settings_from_window(&mut self, mut new_cfg: AppConfig, cx: &mut Context<Self>) {
        let admin_changed = self.cfg.run_as_admin != new_cfg.run_as_admin;
        let icon_reload_needed = (self.cfg.tile_cell - new_cfg.tile_cell).abs() > 0.5
            || self.cfg.tile_content_layout != new_cfg.tile_content_layout;
        // 磁贴尺寸或分组每行磁贴数变化会改变每栏宽度，窗口宽度需随之同步
        let (old_m, new_m) = (TileMetrics::from_config(&self.cfg), TileMetrics::from_config(&new_cfg));
        let column_width_changed =
            (old_m.cell - new_m.cell).abs() > 0.1 || old_m.group_cells != new_m.group_cells;

        // 保留主视图最新的分组磁贴与窗口尺寸（设置窗口不直接编辑磁贴）
        new_cfg.groups = self.cfg.groups.clone();
        new_cfg.width = self.cfg.width;
        new_cfg.height = self.cfg.height;
        new_cfg.app_list_collapsed = self.cfg.app_list_collapsed;
        // 列表宽度以设置窗口的为准：先还原成旧值再修改，使窗口宽度同步增减、磁贴区宽度不变
        let list_width = std::mem::replace(&mut new_cfg.app_list_width, self.cfg.app_list_width);
        new_cfg.set_app_list_width(list_width);

        // 实时同步底层钩子、托盘图标与全局快捷键
        hook::set_enabled(new_cfg.take_over_win_key, new_cfg.take_over_start_button);
        let language_changed = self.cfg.language != new_cfg.language;
        if language_changed {
            crate::win32::integration::refresh_context_label();
        }
        if language_changed || self.cfg.show_tray_icon != new_cfg.show_tray_icon {
            update_tray_visible(new_cfg.show_tray_icon);
        }
        if self.cfg.hotkey != new_cfg.hotkey {
            update_hotkey(&new_cfg.hotkey);
        }

        self.cfg = new_cfg;
        self.theme = ThemePalette::from_config(&self.cfg);
        let theme = self.theme;
        self.search_input
            .update(cx, |inp, _| inp.update_theme(theme));
        self.inline_input
            .update(cx, |inp, _| inp.update_theme(theme));
        self.live
            .sync_background_image(self.cfg.background_image.as_deref());
        if icon_reload_needed {
            self.icons.clear_all();
        }
        if column_width_changed {
            // 按分组已保存的栏位重算所需宽度（保持栏数不变），可见时随后的 RefreshAppearance 会按新宽度调整窗口
            let target = self.required_expanded_width();
            if self.visible {
                self.apply_expanded_width(target);
            } else {
                self.cfg.width = target.max(MIN_WIN_WIDTH);
            }
        }
        self.save_config();

        // 手动以管理员身份启动后直接开关设置时，不会发生进程交接，也需要更新自启任务。
        if admin_changed {
            crate::win32::integration::sync_logon_task_async();
        }

        if self.visible {
            if let (Some(hwnd), Some(anchor)) = (self.hwnd, self.current_anchor) {
                let rect = compute_window_rect(&self.cfg, anchor, self.effective_dip_width());
                self.last_window_width =
                    (rect.width() as f64 / anchor.monitor.scale.max(0.5)) as f32;
                self.pending_win_op = Some(PendingWinOp::RefreshAppearance {
                    hwnd,
                    rect,
                    scale: anchor.monitor.scale,
                    win11_round: self.theme.win11_round,
                    blur: self.cfg.blur_background,
                    tint_abgr: self.theme.acrylic_tint_abgr,
                });
            }
        }
    }

    /// 同显示器再次触发 → 隐藏；另一显示器触发 → 移过去显示
    fn toggle_start(&mut self, anchor: ShowAnchor, cx: &mut Context<Self>) {
        if self.visible
            && self
                .current_anchor
                .is_some_and(|a| a.monitor.handle == anchor.monitor.handle)
        {
            self.hide_start();
        } else {
            self.show_start(anchor, cx);
        }
    }

    fn show_start(&mut self, anchor: ShowAnchor, cx: &mut Context<Self>) {
        self.theme = ThemePalette::from_config(&self.cfg);
        self.popup = None;
        self.letter_overlay = false;
        self.editing_group = None;
        self.modal = None;
        self.current_anchor = Some(anchor);
        self.visible = true;
        self.foreground_pid = None;
        self.hidden_since = None;
        self.idle_trimmed = false;
        self.visible_flag.store(true, Ordering::Relaxed);
        self.last_show_at = Instant::now();
        self.search_query.clear();
        self.selected_search_idx = 0;
        let theme = self.theme;
        self.search_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.clear(cx);
            inp.reset_cursor_blink();
        });
        self.inline_input
            .update(cx, |inp, _| inp.update_theme(theme));

        // 快捷方式可能在隐藏期间更换了图标，后台检查并只更新有变化的
        self.icons.refresh_changed();

        // 显示瞬间先刷一次动态磁贴数据，确保秒开不显示旧数值
        let _ = self.live.tick_second(&self.cfg);

        // 旧版本可能保存了右侧留白的过大宽度，显示前收回到内容宽度；用户主动缩窄的宽度保持不变
        self.cfg.width = self.cfg.width.min(self.required_expanded_width());

        if let Some(hwnd) = self.hwnd {
            let rect = compute_window_rect(&self.cfg, anchor, self.effective_dip_width());
            self.last_window_width = (rect.width() as f64 / anchor.monitor.scale.max(0.5)) as f32;
            let monitor_changed = self.last_shown_monitor != Some(anchor.monitor.handle);
            self.last_shown_monitor = Some(anchor.monitor.handle);
            self.reveal_pending =
                monitor_changed.then(|| (hwnd, anchor.monitor.scale, Instant::now(), 0));
            self.pending_win_op = Some(PendingWinOp::Show {
                hwnd,
                rect,
                scale: anchor.monitor.scale,
                win11_round: self.theme.win11_round,
                blur: self.cfg.blur_background,
                tint_abgr: self.theme.acrylic_tint_abgr,
                keep_cloaked: monitor_changed,
            });
        }
    }

    fn hide_start(&mut self) {
        if !self.visible {
            return;
        }
        self.cancel_active_drag();
        self.visible = false;
        self.hidden_since = Some(Instant::now());
        self.idle_trimmed = false;
        self.visible_flag.store(false, Ordering::Relaxed);
        self.popup = None;
        self.letter_overlay = false;
        self.editing_group = None;
        self.modal = None;
        self.hovered_tile = None;
        self.hovered_group = None;
        self.scroll_area_hovered = None;
        self.scrollbar_hovered = None;
        self.scrollbar_drag = None;
        self.drag_scroll_target_h = 0.0;
        self.resize_session = None;
        if let Some(hwnd) = self.hwnd {
            self.pending_win_op = Some(PendingWinOp::Hide { hwnd });
        }
    }

    /// 用户手动刷新：重新扫描应用列表，并重新提取全部图标
    fn refresh_apps(&mut self) {
        self.refresh_catalog();
        self.icons.reload_all();
        self.set_toast(tr::refreshing());
    }

    fn refresh_catalog(&mut self) {
        let (cat_tx, cat_rx) = unbounded();
        self.catalog_rx = Some(cat_rx);
        std::thread::Builder::new()
            .name("AppCatalog".to_string())
            .spawn(move || {
                let res = scan_catalog();
                let _ = cat_tx.send(res);
            })
            .ok();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(ToastState {
            message: msg.into(),
            undo_groups: None,
            created_at: Instant::now(),
            duration: Duration::from_secs(3),
        });
    }

    fn set_undo_toast(&mut self, msg: impl Into<String>, snapshot: Vec<TileGroup>) {
        self.toast = Some(ToastState {
            message: msg.into(),
            undo_groups: Some(snapshot),
            created_at: Instant::now(),
            duration: Duration::from_secs(6),
        });
    }

    fn perform_undo(&mut self) {
        if let Some(toast) = self.toast.take() {
            if let Some(groups) = toast.undo_groups {
                self.cfg.groups = groups;
                self.save_config();
                self.set_toast(tr::undone());
            }
        }
    }

    fn save_config(&self) {
        ConfigStore::save(&self.cfg);
    }

    fn is_target_pinned(&self, target: &str) -> bool {
        self.cfg.groups.iter().any(|g| {
            g.tiles.iter().any(|t| {
                t.target
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(target))
            })
        })
    }

    /// 未指定分组时新磁贴的默认落点：当前画布右下角的分组（没有分组时返回 0）
    fn default_pin_group(&self) -> usize {
        let metrics = TileMetrics::from_config(&self.cfg);
        layout_groups_canvas(&self.cfg.groups, self.board_avail_width(), metrics, None, None)
            .bottom_right_group()
            .unwrap_or(0)
    }

    /// 固定应用到指定分组（未指定则为右下角的分组），返回新建磁贴 ID
    ///
    /// 桌面等位置的快捷方式会先存一份副本，避免原文件被删除后磁贴失效
    fn pin_app(&mut self, name: String, target: String, group_idx: Option<usize>) -> String {
        if self.cfg.groups.is_empty() {
            self.cfg.groups.push(TileGroup::new(tr::new_group()));
        }
        let gi = group_idx
            .filter(|&i| i < self.cfg.groups.len())
            .unwrap_or_else(|| self.default_pin_group());
        let tile = Tile::new_app(name.clone(), persist_target(target), TileSize::Medium);
        let id = tile.id.clone();
        self.cfg.groups[gi].tiles.push(tile);
        self.save_config();
        self.set_toast(tr::pinned_item(&name));
        id
    }

    /// 将应用列表文件夹内的全部应用固定为一个同名新分组。
    /// 一次会新增多个磁贴，因此提示中附带撤销，方便误点后恢复
    fn pin_folder_apps(&mut self, folder_name: &str) {
        let mut group = TileGroup::new(folder_name);
        if let Some(folder) = self
            .catalog
            .roots
            .iter()
            .find(|n| n.kind == AppNodeKind::Folder && n.name == folder_name)
        {
            group.tiles = folder
                .children
                .iter()
                .filter_map(|app| {
                    let target = persist_target(app.target.clone()?);
                    Some(Tile::new_app(app.name.clone(), target, TileSize::Medium))
                })
                .collect();
        }
        // 菜单打开期间应用列表可能已刷新，文件夹不存在时不创建空分组
        let Some(first) = group.tiles.first() else {
            return;
        };
        self.highlight_tile_id = Some((first.id.clone(), Instant::now()));
        let count = group.tiles.len();
        let snapshot = self.cfg.groups.clone();
        self.cfg.groups.push(group);
        self.save_config();
        self.set_undo_toast(tr::pinned_count(&count), snapshot);
    }

    /// 从资源管理器右键菜单（`--pin`）或外部拖放固定路径
    fn pin_from_external(&mut self, raw_path: &str, cx: &mut Context<Self>) {
        let p = Path::new(raw_path.trim());
        if !p.exists() {
            return;
        }
        let name = display_name_for_path(p);
        let id = self.pin_app(name, raw_path.trim().to_string(), None);
        self.highlight_tile_id = Some((id, Instant::now()));
        if self.cfg.show_after_pin {
            let anchor = self.keyboard_anchor();
            self.show_start(anchor, cx);
        }
    }

    /// 从外部资源管理器拖入多个文件/文件夹固定到指定分组（或新建分组）
    fn pin_external_paths(&mut self, paths: &[std::path::PathBuf], group_idx: Option<usize>) {
        let mut count = 0usize;
        let mut last_id = None;
        for p in paths {
            if !p.exists() {
                continue;
            }
            let Some(path_str) = p.to_str() else { continue };
            let name = display_name_for_path(p);
            let id = self.pin_app(name, path_str.to_string(), group_idx);
            last_id = Some(id);
            count += 1;
        }
        if count > 0 {
            if let Some(id) = last_id {
                self.highlight_tile_id = Some((id, Instant::now()));
            }
            if count > 1 {
                self.set_toast(tr::pinned_count(&count));
            }
        }
    }

    /// 添加动态磁贴（时钟 / 日历 / 系统监视 / 照片）到右下角的分组
    fn add_live_tile(&mut self, kind: TileKind) {
        if self.cfg.groups.is_empty() {
            self.cfg.groups.push(TileGroup::new(tr::new_group()));
        }
        let tile = Tile::new_live(kind);
        let id = tile.id.clone();
        let title = tile.display_title().to_owned();
        let gi = self.default_pin_group();
        self.cfg.groups[gi].tiles.push(tile);
        self.save_config();
        let _ = self.live.tick_second(&self.cfg);
        self.highlight_tile_id = Some((id, Instant::now()));
        self.set_toast(tr::added_live(&title));
    }

    /// 删除磁贴后收拢布局：压缩受影响分组中的空行，并让同栏下方的分组随之上移
    fn reflow_after_tile_removal(&mut self, before: &[TileGroup], affected: &[usize]) -> bool {
        let metrics = TileMetrics::from_config(&self.cfg);
        let avail_w = self.board_avail_width();
        let old_canvas = layout_groups_canvas(before, avail_w, metrics, None, None);
        let mut changed = false;
        for &gi in affected {
            if let Some(g) = self.cfg.groups.get_mut(gi) {
                changed |= compact_empty_rows(g, metrics.group_cells, metrics);
            }
        }
        changed |= normalize_group_widths(&mut self.cfg.groups, metrics.group_cells, metrics);
        let new_canvas = layout_groups_canvas(&self.cfg.groups, avail_w, metrics, None, None);
        changed |=
            lift_groups_below_shrunk(&old_canvas, &new_canvas, &mut self.cfg.groups, metrics.pitch());
        changed
    }

    /// 启动时收拢所有分组中遗留的空行（例如旧版本取消固定后留下的空白）
    fn compact_all_groups(&mut self) {
        let before = self.cfg.groups.clone();
        let all: Vec<usize> = (0..before.len()).collect();
        if self.reflow_after_tile_removal(&before, &all) {
            self.save_config();
        }
    }

    /// 取消固定磁贴（带 6 秒撤销条）
    fn unpin_tile(&mut self, group_idx: usize, tile_idx: usize) {
        let snapshot = self.cfg.groups.clone();
        if let Some(g) = self.cfg.groups.get_mut(group_idx) {
            if tile_idx < g.tiles.len() {
                let removed = g.tiles.remove(tile_idx);
                self.reflow_after_tile_removal(&snapshot, &[group_idx]);
                self.snap_width_to_groups();
                self.save_config();
                self.set_undo_toast(tr::unpinned(removed.display_title()), snapshot);
            }
        }
    }

    /// 按目标路径取消固定所有匹配的磁贴（供应用列表右键「取消固定」使用）
    fn unpin_by_target(&mut self, target: &str) {
        let snapshot = self.cfg.groups.clone();
        let mut removed_title = None;
        let mut affected = Vec::new();
        for (gi, g) in self.cfg.groups.iter_mut().enumerate() {
            let before = g.tiles.len();
            g.tiles.retain(|t| {
                let matched = t
                    .target
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(target));
                if matched && removed_title.is_none() {
                    removed_title = Some(t.display_title().to_owned());
                }
                !matched
            });
            if g.tiles.len() != before {
                affected.push(gi);
                break;
            }
        }
        if let Some(title) = removed_title {
            self.reflow_after_tile_removal(&snapshot, &affected);
            self.snap_width_to_groups();
            self.save_config();
            self.set_undo_toast(tr::unpinned(&title), snapshot);
        }
    }

    /// 打开删除分组对话框时默认的磁贴去向：优先移入上方相邻分组，其次下方，没有其他分组则保留为未命名分组
    fn default_tile_fate(&self, group_idx: usize) -> TileFate {
        let n = self.cfg.groups.len();
        if group_idx > 0 {
            TileFate::MoveTo(group_idx - 1)
        } else if n > 1 {
            TileFate::MoveTo(1)
        } else {
            TileFate::KeepUnnamed
        }
    }

    /// 删除分组，按 `fate` 处理其中的磁贴（均支持撤销）
    fn delete_group(&mut self, group_idx: usize, fate: TileFate) {
        if group_idx >= self.cfg.groups.len() {
            return;
        }
        let fate = match fate {
            TileFate::MoveTo(t) if t == group_idx || t >= self.cfg.groups.len() => {
                self.default_tile_fate(group_idx)
            }
            f => f,
        };
        let snapshot = self.cfg.groups.clone();
        let metrics = TileMetrics::from_config(&self.cfg);
        let avail_w = self.board_avail_width();
        let old_canvas = layout_groups_canvas(&snapshot, avail_w, metrics, None, None);
        // 未指定栏位的分组按索引轮流分栏，删除后索引前移会导致其换栏；先按当前位置固定栏位
        for pg in &old_canvas.groups {
            if let Some(g) = self.cfg.groups.get_mut(pg.group_index) {
                if g.column.is_none() {
                    g.column = Some(pg.column as i32);
                }
            }
        }
        let gname = group_display_name(&self.cfg.groups[group_idx]);
        let tile_count = self.cfg.groups[group_idx].tiles.len();

        let msg = if fate == TileFate::KeepUnnamed {
            // 仅清除分组名称，磁贴与位置保持不变
            self.cfg.groups[group_idx].name.clear();
            tr::kept_group(&gname, &tile_count)
        } else {
            let removed = self.cfg.groups.remove(group_idx);
            let mut msg = tr::deleted(&gname);
            if let TileFate::MoveTo(t) = fate {
                // 删除后目标分组的索引（位于被删分组之后的需前移一位）
                let target_idx = if t > group_idx { t - 1 } else { t };
                if let Some(target) = self.cfg.groups.get_mut(target_idx) {
                    let target_name = group_display_name(target);
                    // 在目标分组最后一行之后按原顺序放入，不回填前面行的空缺
                    append_tiles_after_last_row(target, removed.tiles, metrics.group_cells, metrics);
                    if tile_count > 0 {
                        msg = tr::moved_group(&gname, &tile_count, &target_name);
                    }
                }
            }
            normalize_group_widths(&mut self.cfg.groups, metrics.group_cells, metrics);
            // 被删分组空出的位置由同栏下方分组上移填补
            let new_canvas = layout_groups_canvas(&self.cfg.groups, avail_w, metrics, None, None);
            lift_groups_after_change(
                &old_canvas,
                &new_canvas,
                &mut self.cfg.groups,
                metrics.pitch(),
                |i| match i.cmp(&group_idx) {
                    std::cmp::Ordering::Less => Some(i),
                    std::cmp::Ordering::Equal => None,
                    std::cmp::Ordering::Greater => Some(i - 1),
                },
            );
            msg
        };
        self.snap_width_to_groups();
        self.save_config();
        self.set_undo_toast(msg, snapshot);
    }

    /// 开始就地编辑分组标题
    fn begin_edit_group(&mut self, group_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = self.cfg.groups.get(group_idx) {
            let current = g.name.clone();
            self.editing_group = Some(group_idx);
            self.modal = None;
            self.popup = None;
            self.inline_input.update(cx, |inp, cx| {
                inp.set_placeholder(tr::group_hint, cx);
                inp.set_text(current, true, cx);
            });
            let handle = self.inline_input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    /// 打开磁贴重命名或编辑参数模态框
    fn begin_modal_input(
        &mut self,
        dialog: ModalDialog,
        initial: String,
        placeholder: fn() -> &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup = None;
        self.editing_group = None;
        self.modal = Some(dialog);
        self.inline_input.update(cx, |inp, cx| {
            inp.set_placeholder(placeholder, cx);
            inp.set_text(initial, true, cx);
        });
        let handle = self.inline_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    /// 提交当前分组标题就地编辑或居中模态框输入
    fn commit_inline_edit(&mut self, cx: &mut Context<Self>) {
        let value = self.inline_input.read(cx).text().trim().to_string();
        if let Some(gi) = self.editing_group.take() {
            if let Some(g) = self.cfg.groups.get_mut(gi) {
                g.name = value;
                self.save_config();
            }
            return;
        }
        if let Some(modal) = self.modal.take() {
            match modal {
                ModalDialog::RenameTile {
                    group_idx,
                    tile_idx,
                } => {
                    if let Some(t) = self
                        .cfg
                        .groups
                        .get_mut(group_idx)
                        .and_then(|g| g.tiles.get_mut(tile_idx))
                    {
                        if !value.is_empty() {
                            t.title = value;
                            t.use_default_title = false;
                            self.save_config();
                        }
                    }
                }
                ModalDialog::TileLaunchSettings { .. }
                | ModalDialog::AddUrlOrPath
                | ModalDialog::DeleteGroup { .. }
                | ModalDialog::DeleteShortcut { .. } => {}
            }
        }
    }

    /// 打开一站式「磁贴启动设置」弹窗
    fn open_tile_launch_settings(
        &mut self,
        group_idx: usize,
        tile_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tile) = self
            .cfg
            .groups
            .get(group_idx)
            .and_then(|g| g.tiles.get(tile_idx))
            .cloned()
        else {
            return;
        };
        self.popup = None;
        self.editing_group = None;
        let theme = self.theme;
        self.form_target_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::path_hint, cx);
            inp.set_text(tile.target.unwrap_or_default(), false, cx);
        });
        self.form_args_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::args_hint, cx);
            inp.set_text(tile.arguments.unwrap_or_default(), false, cx);
        });
        self.form_workdir_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::workdir_hint, cx);
            inp.set_text(tile.working_directory.unwrap_or_default(), false, cx);
        });
        self.form_icon_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::icon_hint, cx);
            inp.set_text(tile.custom_icon.unwrap_or_default(), false, cx);
        });
        self.modal = Some(ModalDialog::TileLaunchSettings {
            group_idx,
            tile_idx,
            run_as_admin: tile.run_as_admin,
        });
        let handle = self.form_target_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    /// 打开空白处右键「添加网址 / 路径…」弹窗
    fn open_add_url_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        self.editing_group = None;
        let theme = self.theme;
        self.form_target_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::url_hint, cx);
            inp.set_text("", false, cx);
        });
        self.form_args_input.update(cx, |inp, cx| {
            inp.update_theme(theme);
            inp.set_placeholder(tr::title_hint, cx);
            inp.set_text("", false, cx);
        });
        self.modal = Some(ModalDialog::AddUrlOrPath);
        let handle = self.form_target_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    /// 保存多字段模态表单（磁贴启动设置 / 添加网址或路径）
    fn commit_modal_form(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        match modal {
            ModalDialog::TileLaunchSettings {
                group_idx,
                tile_idx,
                run_as_admin,
            } => {
                let target_txt =
                    persist_target(self.form_target_input.read(cx).text().trim().to_string());
                let args_txt = self.form_args_input.read(cx).text().trim().to_string();
                let dir_txt = self.form_workdir_input.read(cx).text().trim().to_string();
                let icon_txt = self.form_icon_input.read(cx).text().trim().to_string();
                if target_txt.is_empty() {
                    // 目标不可为空，保留弹窗并提示
                    self.modal = Some(ModalDialog::TileLaunchSettings {
                        group_idx,
                        tile_idx,
                        run_as_admin,
                    });
                    self.set_toast(tr::empty_target());
                    return;
                }
                if let Some(t) = self
                    .cfg
                    .groups
                    .get_mut(group_idx)
                    .and_then(|g| g.tiles.get_mut(tile_idx))
                {
                    if let Some(ref old) = t.target {
                        self.icons.invalidate_target(old);
                    }
                    if let Some(ref old_i) = t.custom_icon {
                        self.icons.invalidate_target(old_i);
                    }
                    t.target = Some(target_txt.clone());
                    t.arguments = if args_txt.is_empty() {
                        None
                    } else {
                        Some(args_txt)
                    };
                    t.working_directory = if dir_txt.is_empty() {
                        None
                    } else {
                        Some(dir_txt)
                    };
                    t.custom_icon = if icon_txt.is_empty() {
                        None
                    } else {
                        Some(icon_txt.clone())
                    };
                    t.run_as_admin = run_as_admin;
                    self.icons.invalidate_target(&target_txt);
                    if !icon_txt.is_empty() {
                        self.icons.invalidate_target(&icon_txt);
                    }
                    self.save_config();
                    self.set_toast(tr::launch_saved());
                }
            }
            ModalDialog::AddUrlOrPath => {
                let target_txt = self.form_target_input.read(cx).text().trim().to_string();
                let name_txt = self.form_args_input.read(cx).text().trim().to_string();
                if target_txt.is_empty() {
                    self.modal = Some(ModalDialog::AddUrlOrPath);
                    self.set_toast(tr::empty_path());
                    return;
                }
                let final_title = if name_txt.is_empty() {
                    guess_title_from_target(&target_txt)
                } else {
                    name_txt
                };
                let id = self.pin_app(final_title, target_txt, None);
                self.highlight_tile_id = Some((id, Instant::now()));
            }
            other => {
                self.modal = Some(other);
            }
        }
    }

    /// 统一启动应用/路径/网址：支持自定义工作目录、管理员提权、失败 Toast 提示与「启动后保持打开」开关
    fn launch_app_item(
        &mut self,
        target: &str,
        args: Option<&str>,
        working_dir: Option<&str>,
        admin: bool,
    ) {
        if !launch_with_options(
            target,
            args,
            working_dir,
            admin,
            Some((self.event_tx.clone(), self.last_show_at)),
        ) {
            self.set_toast(tr::bad_path());
        }
    }

    /// 启动单个磁贴对应的目标应用或内置功能
    fn activate_tile(&mut self, tile: &Tile) {
        match tile.kind {
            TileKind::Clock => {
                self.launch_app_item("ms-clock:", None, None, false);
            }
            TileKind::Calendar => {
                self.launch_app_item("outlookcal:", None, None, false);
            }
            TileKind::System => {
                self.launch_app_item("taskmgr.exe", None, None, false);
            }
            TileKind::Photos => {
                let dir = tile
                    .target
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(pictures_dir);
                self.launch_app_item(&dir, None, None, false);
            }
            TileKind::App => {
                if let Some(ref t) = tile.target {
                    self.launch_app_item(
                        t,
                        tile.arguments.as_deref(),
                        tile.working_directory.as_deref(),
                        tile.run_as_admin,
                    );
                } else {
                    self.set_toast(tr::no_path());
                }
            }
        }
    }

    /// 磁贴画布当前可用宽度（逻辑像素）
    fn board_avail_width(&self) -> f32 {
        let list_w = self.cfg.visible_list_width() as f32;
        (self.last_window_width - RAIL_WIDTH - list_w - BOARD_PADDING).max(300.0)
    }

    /// 当前显示器工作区最多允许分配给磁贴画布的逻辑宽度（用于判断分组拖拽能否向右扩建新列）
    fn max_board_avail_width(&self) -> f32 {
        let cur = self.board_avail_width();
        let Some(anchor) = self.current_anchor else {
            return cur;
        };
        let list_w = self.cfg.visible_list_width() as f32;
        let max_win_dip =
            (anchor.monitor.work.width() as f32 / anchor.monitor.scale.max(0.5) as f32) - 24.0;
        (max_win_dip - RAIL_WIDTH - list_w - BOARD_PADDING).max(cur)
    }

    /// 将窗口内逻辑坐标换算为磁贴画布滚动内容坐标系 `(content_x, content_y)` 与是否在画布内
    fn board_content_pos(&self, win_pos: (f32, f32)) -> ((f32, f32), bool) {
        let bounds = self.tiles_scroll.bounds();
        let offset = self.tiles_scroll.offset();
        let ox: f32 = offset.x.into();
        let oy: f32 = offset.y.into();

        let (bx, by, bw, bh): (f32, f32, f32, f32) = if f32::from(bounds.size.width) > 10.0 {
            (
                bounds.origin.x.into(),
                bounds.origin.y.into(),
                bounds.size.width.into(),
                bounds.size.height.into(),
            )
        } else {
            let list_w = self.cfg.visible_list_width() as f32;
            (
                RAIL_WIDTH + list_w + 1.0,
                1.0,
                (self.last_window_width - RAIL_WIDTH - list_w - 2.0).max(200.0),
                self.cfg.height as f32,
            )
        };

        let in_board = win_pos.0 >= bx
            && win_pos.0 <= bx + bw
            && win_pos.1 >= by
            && win_pos.1 <= by + bh;
        // 减去 tiles-canvas-scroll 的内边距 px(20) / py(12) 以及滚动偏移（offset 为负）
        let cx = win_pos.0 - (bx + 20.0) - ox;
        let cy = win_pos.1 - (by + 12.0) - oy;
        ((cx, cy), in_board)
    }

    /// 判断当前拖拽光标是否位于磁贴画布区域内或紧邻上下边缘滚屏热区
    fn is_drag_cursor_near_board(&self) -> bool {
        let Some(ref drag) = self.active_drag else {
            return false;
        };
        let win_pos = drag.cursor_win();
        let bounds = self.tiles_scroll.bounds();
        let bx: f32 = bounds.origin.x.into();
        let bw: f32 = bounds.size.width.into();
        if bw < 20.0 {
            return true;
        }
        win_pos.0 >= bx - 24.0 && win_pos.0 <= bx + bw + 80.0
    }

    fn scroll_handle(&self, area: ScrollArea) -> &ScrollHandle {
        match area {
            ScrollArea::Apps => &self.app_scroll,
            ScrollArea::Tiles => &self.tiles_scroll,
        }
    }

    /// 鼠标进出滚动区域时更新滚动条显隐。
    /// 两区域相邻，「离开」可能晚于另一侧的「进入」到达，因此离开时只清除自己的状态。
    fn set_scroll_area_hovered(&mut self, area: ScrollArea, hovered: bool, cx: &mut Context<Self>) {
        if hovered == (self.scroll_area_hovered == Some(area)) {
            return;
        }
        self.scroll_area_hovered = hovered.then_some(area);
        if !hovered && self.scrollbar_hovered == Some(area) {
            self.scrollbar_hovered = None;
        }
        cx.notify();
    }

    /// 计算指定区域自绘垂直滚动条的几何参数：
    /// 返回 `Some((viewport_h, max_off, track_pad, thumb_top, thumb_h))`，无需滚动时返回 `None`
    fn scrollbar_metrics(&self, area: ScrollArea) -> Option<(f32, f32, f32, f32, f32)> {
        let handle = self.scroll_handle(area);
        let bounds = handle.bounds();
        let vh: f32 = bounds.size.height.into();
        let max_off: f32 = handle.max_offset().y.into();
        if vh < 40.0 || max_off <= 0.5 {
            return None;
        }
        let track_pad = 6.0f32;
        let track_h = (vh - track_pad * 2.0).max(20.0);
        let content_h = vh + max_off;
        let thumb_h = ((vh / content_h) * track_h).clamp(28.0, track_h);
        let thumb_travel = (track_h - thumb_h).max(0.0);
        // GPUI 的 ScrollHandle 向下滚动时 offset.y 为负值，范围 [-max_off, 0.0]
        let scroll_y = (-f32::from(handle.offset().y)).clamp(0.0, max_off);
        let progress = (scroll_y / max_off).clamp(0.0, 1.0);
        let thumb_top = track_pad + progress * thumb_travel;
        Some((vh, max_off, track_pad, thumb_top, thumb_h))
    }

    /// 根据当前鼠标窗口逻辑 Y 坐标更新正在拖动的滚动条位置
    fn update_scrollbar_drag(&mut self, mouse_y: f32) -> bool {
        let Some(drag) = self.scrollbar_drag else {
            return false;
        };
        let Some((vh, max_off, track_pad, _, thumb_h)) = self.scrollbar_metrics(drag.area) else {
            return false;
        };
        let track_h = (vh - track_pad * 2.0).max(20.0);
        let thumb_travel = (track_h - thumb_h).max(1.0);
        let dy = mouse_y - drag.start_mouse_y;
        let next_scroll_y = (drag.start_scroll_y + dy / thumb_travel * max_off).clamp(0.0, max_off);
        let handle = self.scroll_handle(drag.area);
        let cur = handle.offset();
        let cur_y: f32 = cur.y.into();
        let target_offset_y = -next_scroll_y;
        if (target_offset_y - cur_y).abs() < 0.5 {
            return false;
        }
        handle.set_offset(point(cur.x, px(target_offset_y)));
        true
    }

    /// 拖拽期间鼠标靠近磁贴画布上下边缘热区（或拖出上下边界）时自动平滑滚动
    fn auto_scroll_board_during_drag(&mut self) -> bool {
        let Some(ref drag) = self.active_drag else {
            return false;
        };
        let win_pos = drag.cursor_win();
        let bounds = self.tiles_scroll.bounds();
        let bx: f32 = bounds.origin.x.into();
        let by: f32 = bounds.origin.y.into();
        let bw: f32 = bounds.size.width.into();
        let bh: f32 = bounds.size.height.into();
        // 横向略微放宽边界，避免拖分组靠右下角边缘时中断自动滚屏
        if bw < 20.0 || bh < 60.0 || win_pos.0 < bx - 24.0 || win_pos.0 > bx + bw + 80.0 {
            return false;
        }
        let local_y = win_pos.1 - by;
        let zone = 56.0;
        // 越靠近或超出边缘滚屏越快（4px ~ 12px/帧），确保既精准又能快速向下拖出新空间
        let delta = if local_y < zone {
            let ratio = ((zone - local_y) / zone).clamp(0.0, 1.0);
            4.0 + 8.0 * ratio
        } else if local_y > bh - zone {
            let ratio = ((local_y - (bh - zone)) / zone).clamp(0.0, 1.0);
            -(4.0 + 8.0 * ratio)
        } else {
            0.0
        };
        if delta == 0.0 {
            return false;
        }
        let cur = self.tiles_scroll.offset();
        let max_off = self.tiles_scroll.max_offset();
        let cur_y: f32 = cur.y.into();
        let max_y: f32 = max_off.y.into();

        // 向下拖到边缘且已顶到当前画布底部时，仅按本次滚屏步长按需推进画布高度（绝不提前加高）
        if delta < 0.0 && cur_y + delta < -max_y.max(0.0) - 0.5 {
            let avail_w = self.board_avail_width();
            let metrics = TileMetrics::from_config(&self.cfg);
            let max_allowed_h = self
                .active_drag
                .as_ref()
                .map(|d| d.max_downward_content_height(&self.cfg, avail_w, metrics))
                .unwrap_or(0.0);
            // 24.0 为 tiles-canvas-scroll 上下内边距（py(12.0) * 2）与容器默认底部余量之和
            let desired_h = ((-cur_y - delta) + (bh - 24.0)).min(max_allowed_h);
            if desired_h > self.drag_scroll_target_h + 0.5 {
                self.drag_scroll_target_h = desired_h;
                // 若当前已完全顶底，本帧先请求重绘撑开高度，下一帧（16ms）即可平滑继续下滚
                if (-cur_y) >= max_y.max(0.0) - 0.5 {
                    return true;
                }
            }
        }

        let next_y = (cur_y + delta).clamp(-max_y.max(0.0), 0.0);
        if (next_y - cur_y).abs() < 0.5 {
            return false;
        }
        self.tiles_scroll.set_offset(point(cur.x, px(next_y)));
        let (cpos, in_board) = self.board_content_pos(win_pos);
        let avail_w = self.board_avail_width();
        let max_avail_w = self.max_board_avail_width();
        let metrics = TileMetrics::from_config(&self.cfg);
        if let Some(ref mut d) = self.active_drag {
            let _ = update_drag(
                d,
                &mut self.cfg,
                avail_w,
                max_avail_w,
                metrics,
                cpos,
                in_board,
                false,
            );
        }
        true
    }

    /// 提交当前拖拽并保存配置
    fn commit_active_drag(&mut self) {
        self.drag_scroll_target_h = 0.0;
        let Some(mut drag) = self.active_drag.take() else {
            return;
        };
        let win_pos = drag.cursor_win();
        let (cpos, in_board) = self.board_content_pos(win_pos);
        let avail_w = self.board_avail_width();
        let max_avail_w = self.max_board_avail_width();
        let metrics = TileMetrics::from_config(&self.cfg);

        // 松手瞬间补跑一次 dropping=true：
        // - 磁贴在空白区未满 350ms 时松手立即建组
        // - 分组拖到最右缘（哪怕鼠标已移出窗口右缘外）未满 250ms 时松手立即新建分组列
        let is_group_drag = matches!(drag, ActiveDrag::Group(_));
        if in_board || is_group_drag {
            let _ = update_drag(
                &mut drag,
                &mut self.cfg,
                avail_w,
                max_avail_w,
                metrics,
                cpos,
                in_board,
                true,
            );
        }
        let committed = match &drag {
            ActiveDrag::Tile(d) if d.is_new => in_board,
            _ => true,
        };
        // 若松手瞬间新建了分组列或加宽了分组，先扩宽窗口与 last_window_width，
        // 避免 finish_drag 用旧宽度布局时把新列夹回原最后一栏。
        if committed {
            self.ensure_width_for_groups();
        }
        // 从应用列表拖入的新磁贴不经过 pin_app，在此补存开始菜单快捷方式备份（路径不变，忽略返回值）
        if let ActiveDrag::Tile(d) = &drag {
            if committed && d.is_new && !d.already_pinned {
                if let Some(target) = d.ghost_tile.target.clone() {
                    let _ = persist_target(target);
                }
            }
        }
        let final_avail_w = self.board_avail_width();
        if let Some(msg) = finish_drag(drag, &mut self.cfg, final_avail_w, metrics, committed) {
            self.set_toast(msg);
        }
        // 松手后把窗口宽度精准贴齐到最右侧有分组的那一栏（如 4 格拖回 3 格或空列收回后立即还原）
        if committed {
            self.snap_width_to_groups();
        }
        self.save_config();
    }

    /// 计算刚好容纳当前所有自然分组栏所需的展开态窗口宽度（DIP，含左侧栏与展开态应用列表）
    fn required_expanded_width(&self) -> f64 {
        let metrics = TileMetrics::from_config(&self.cfg);
        let needed_board: f64 = natural_column_widths(&self.cfg.groups, metrics)
            .iter()
            .map(|&w| w as f64)
            .sum();
        (RAIL_WIDTH as f64 + self.cfg.expanded_list_width() + BOARD_PADDING as f64 + needed_board)
            .ceil()
            .max(MIN_WIN_WIDTH)
    }

    /// 将当前窗口调整到指定展开态宽度（自动限宽在当前显示器工作区内并排队 Win32 Resize）
    fn apply_expanded_width(&mut self, new_expanded_w: f64) {
        let (Some(hwnd), Some(anchor)) = (self.hwnd, self.current_anchor) else {
            self.cfg.width = new_expanded_w.max(MIN_WIN_WIDTH);
            return;
        };
        let list_extra = self.cfg.expanded_list_width() - self.cfg.visible_list_width();
        let max_screen_dip =
            (anchor.monitor.work.width() as f64 / anchor.monitor.scale.max(0.5)) - 24.0;
        let clamped_expanded = new_expanded_w.clamp(MIN_WIN_WIDTH, max_screen_dip + list_extra);
        if (self.cfg.width - clamped_expanded).abs() < 1.0 {
            return;
        }
        self.cfg.width = clamped_expanded;
        let rect = compute_window_rect(&self.cfg, anchor, self.effective_dip_width());
        self.last_window_width = (rect.width() as f64 / anchor.monitor.scale.max(0.5)) as f32;
        self.pending_win_op = Some(PendingWinOp::Resize {
            hwnd,
            rect,
            scale: anchor.monitor.scale,
            win11_round: self.theme.win11_round,
        });
    }

    /// 检查分组加宽后窗口宽度是否足够容纳当前自然栏数；若不够且屏幕放得下则自动加宽窗口
    fn ensure_width_for_groups(&mut self) {
        let needed = self.required_expanded_width();
        if needed > self.cfg.width + 2.0 {
            self.apply_expanded_width(needed);
        }
    }

    /// 将窗口宽度精准吸附到当前所有分组栏的实际总宽度（加宽收回 / 拖拽松手 / 删除后调用）
    fn snap_width_to_groups(&mut self) {
        let target = self.required_expanded_width();
        let delta = self.cfg.width - target;
        if (0.0..1.0).contains(&delta) {
            return;
        }
        self.apply_expanded_width(target);
    }

    /// 取消当前拖拽并完整回滚所有磁贴与分组位置
    fn cancel_active_drag(&mut self) {
        self.pending_drag = None;
        self.drag_scroll_target_h = 0.0;
        if let Some(drag) = self.active_drag.take() {
            let avail_w = self.board_avail_width();
            let metrics = TileMetrics::from_config(&self.cfg);
            let old_w = self.cfg.width;
            let _ = finish_drag(drag, &mut self.cfg, avail_w, metrics, false);
            if (self.cfg.width - old_w).abs() > 1.0 {
                if let (Some(hwnd), Some(anchor)) = (self.hwnd, self.current_anchor) {
                    let rect = compute_window_rect(&self.cfg, anchor, self.effective_dip_width());
                    self.last_window_width =
                        (rect.width() as f64 / anchor.monitor.scale.max(0.5)) as f32;
                    self.pending_win_op = Some(PendingWinOp::Resize {
                        hwnd,
                        rect,
                        scale: anchor.monitor.scale,
                        win11_round: self.theme.win11_round,
                    });
                }
            }
        }
    }

    /// 根容器鼠标移动处理：驱动待拖拽越阈值启动与实时重排
    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos: (f32, f32) = (event.position.x.into(), event.position.y.into());

        // 0. 若正在拖动滚动条滑块，优先驱动滚动
        if self.scrollbar_drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.scrollbar_drag = None;
                cx.notify();
            } else if self.update_scrollbar_drag(pos.1) {
                cx.notify();
            }
            return;
        }

        // 1. 若有待拖拽且左键已越过 5px 阈值，升级为正式实时拖拽
        if self.active_drag.is_none() {
            if let Some(ref pend) = self.pending_drag {
                if event.pressed_button != Some(MouseButton::Left) {
                    self.pending_drag = None;
                    return;
                }
                if pend.moved_enough(pos) {
                    let pending = self.pending_drag.take().unwrap();
                    let avail_w = self.board_avail_width();
                    let metrics = TileMetrics::from_config(&self.cfg);
                    self.popup = None;
                    self.editing_group = None;
                    self.hovered_tile = None;
                    if let Some(mut drag) = start_drag(pending, pos, &mut self.cfg, avail_w, metrics)
                    {
                        let (cpos, in_board) = self.board_content_pos(pos);
                        let max_avail_w = self.max_board_avail_width();
                        let _ = update_drag(
                            &mut drag,
                            &mut self.cfg,
                            avail_w,
                            max_avail_w,
                            metrics,
                            cpos,
                            in_board,
                            false,
                        );
                        self.active_drag = Some(drag);
                        cx.notify();
                    }
                }
                return;
            }
            return;
        }

        // 2. 正式拖拽中：更新幽灵坐标并实时重排占位；若分组扩建新列则同步扩宽，若加宽收回则同步缩回窗口
        let (cpos, in_board) = self.board_content_pos(pos);
        let avail_w = self.board_avail_width();
        let max_avail_w = self.max_board_avail_width();
        let metrics = TileMetrics::from_config(&self.cfg);
        let old_cells: Vec<Option<i32>> = self.cfg.groups.iter().map(|g| g.cells).collect();
        let mut need_snap = false;
        let mut need_expand = false;
        if let Some(ref mut drag) = self.active_drag {
            drag.set_cursor_win(pos);
            if update_drag(
                drag,
                &mut self.cfg,
                avail_w,
                max_avail_w,
                metrics,
                cpos,
                in_board,
                false,
            ) {
                let new_cells: Vec<Option<i32>> =
                    self.cfg.groups.iter().map(|g| g.cells).collect();
                if new_cells != old_cells {
                    need_snap = true;
                } else {
                    need_expand = true;
                }
            }
        }
        if need_snap {
            self.snap_width_to_groups();
        } else if need_expand {
            self.ensure_width_for_groups();
        }
        cx.notify();
    }

    /// 根容器鼠标左键松开处理：结束正式拖拽或触发待拖拽的单击行为
    fn on_mouse_up_left(
        &mut self,
        _event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_drag.take().is_some() {
            cx.notify();
            return;
        }
        if self.active_drag.is_some() {
            self.commit_active_drag();
            cx.notify();
            return;
        }
        // 未越过拖拽阈值 → 当作普通单击执行
        if let Some(pend) = self.pending_drag.take() {
            match pend {
                PendingDrag::Tile {
                    group_idx,
                    tile_idx,
                    ..
                } => {
                    if let Some(tile) = self
                        .cfg
                        .groups
                        .get(group_idx)
                        .and_then(|g| g.tiles.get(tile_idx))
                        .cloned()
                    {
                        self.activate_tile(&tile);
                    }
                    cx.notify();
                }
                PendingDrag::App { target, .. } => {
                    self.launch_app_item(&target, None, None, false);
                    cx.notify();
                }
                PendingDrag::Group { group_idx, .. } => {
                    self.begin_edit_group(group_idx, window, cx);
                    cx.notify();
                }
            }
        }
    }

    /// 构造应用列表展平行
    fn build_app_rows(&self) -> Vec<ListRow> {
        let mut rows = Vec::new();
        if !self.search_query.trim().is_empty() {
            for app in &self.catalog.all_apps {
                if matches_query(app, &self.search_query) {
                    if let Some(target) = &app.target {
                        rows.push(ListRow::App {
                            name: app.name.clone(),
                            target: target.clone(),
                            indented: false,
                            pinned: self.is_target_pinned(target),
                        });
                    }
                }
            }
            return rows;
        }

        let mut last_letter = String::new();
        for node in &self.catalog.roots {
            if node.letter != last_letter {
                last_letter = node.letter.clone();
                rows.push(ListRow::Header(last_letter.clone()));
            }
            match node.kind {
                AppNodeKind::Folder => {
                    let expanded = self.expanded_folders.contains(&node.name);
                    rows.push(ListRow::Folder {
                        name: node.name.clone(),
                        target: node.target.clone(),
                        expanded,
                    });
                    if expanded {
                        for child in &node.children {
                            if let Some(target) = &child.target {
                                rows.push(ListRow::App {
                                    name: child.name.clone(),
                                    target: target.clone(),
                                    indented: true,
                                    pinned: self.is_target_pinned(target),
                                });
                            }
                        }
                    }
                }
                AppNodeKind::App => {
                    if let Some(target) = &node.target {
                        rows.push(ListRow::App {
                            name: node.name.clone(),
                            target: target.clone(),
                            indented: false,
                            pinned: self.is_target_pinned(target),
                        });
                    }
                }
                AppNodeKind::Header => {}
            }
        }
        rows
    }

    /// 点击字母网格后将应用列表滚动到目标字母分组顶部
    fn jump_to_letter(&mut self, letter: &str) {
        self.letter_overlay = false;
        let rows = self.build_app_rows();
        if let Some(pos) = rows
            .iter()
            .position(|r| matches!(r, ListRow::Header(l) if l == letter))
        {
            self.app_scroll.scroll_to_top_of_item(pos);
        }
    }

    /// 根容器兜底按键处理（Esc 逐层关闭/取消拖拽，应用列表折叠时打字自动展开搜索）
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "escape" {
            if self.active_drag.is_some() || self.pending_drag.is_some() {
                self.cancel_active_drag();
            } else if self.modal.is_some() {
                self.modal = None;
            } else if self.editing_group.is_some() {
                self.editing_group = None;
            } else if self.letter_overlay {
                self.letter_overlay = false;
            } else if self.popup.is_some() {
                self.popup = None;
            } else if !self.keep_open {
                self.hide_start();
            }
            cx.notify();
            return;
        }
        // 弹窗或分组重命名中不抢焦点
        if self.modal.is_some() || self.editing_group.is_some() {
            return;
        }
        // 应用列表收起时打字自动展开并把焦点交给搜索框
        if self.cfg.app_list_collapsed
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
        {
            if let Some(ch) = &event.keystroke.key_char {
                if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                    self.set_app_list_collapsed(false);
                    let handle = self.search_input.read(cx).focus_handle(cx);
                    window.focus(&handle, cx);
                    cx.notify();
                }
            }
        }
    }

    fn filtered_apps(&self) -> Vec<&AppNode> {
        self.catalog
            .all_apps
            .iter()
            .filter(|a| matches_query(a, &self.search_query))
            .collect()
    }

    /// 启动窗口某边缘/角的拖拽缩放会话
    fn begin_resize(&mut self, dir: ResizeDir) {
        let (Some(hwnd), Some(anchor), Some(start_cursor)) =
            (self.hwnd, self.current_anchor, cursor_pos())
        else {
            return;
        };
        let Some(start_rect) = window_fx::window_rect(hwnd) else {
            return;
        };
        self.popup = None;
        self.resize_session = Some(ResizeSession {
            dir,
            start_cursor,
            start_rect,
            anchor,
        });
    }

    // ==================== 渲染背景图片层 ====================

    fn render_background_image(&self) -> Option<AnyElement> {
        let decoded = self.live.background_image()?;
        let opacity = self.cfg.background_image_opacity.clamp(0.0, 1.0) as f32;
        if opacity <= 0.005 {
            return None;
        }
        let fit_mode = self.cfg.background_image_fit.as_str();
        if fit_mode == "Tile" {
            // 平铺模式：按图片像素宽铺满背景（限制行列上限确保性能）
            let tw = (decoded.width as f32).clamp(48.0, 640.0);
            let th = (decoded.height as f32).clamp(48.0, 640.0);
            let cols = ((self.last_window_width / tw).ceil() as usize).clamp(1, 20);
            let rows = ((self.cfg.height as f32 / th).ceil() as usize).clamp(1, 20);
            let mut grid = div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .opacity(opacity)
                .flex()
                .flex_col();
            for _ in 0..rows {
                let mut row_el = div().flex().flex_row().flex_shrink_0();
                for _ in 0..cols {
                    row_el = row_el.child(
                        img(ImageSource::Render(Arc::clone(&decoded.image)))
                            .w(px(tw))
                            .h(px(th))
                            .flex_shrink_0(),
                    );
                }
                grid = grid.child(row_el);
            }
            return Some(grid.into_any_element());
        }

        let object_fit = match fit_mode {
            "Fit" => ObjectFit::Contain,
            "Stretch" => ObjectFit::Fill,
            "Center" => ObjectFit::None,
            _ => ObjectFit::Cover, // Fill
        };

        Some(
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .opacity(opacity)
                .child(
                    img(ImageSource::Render(Arc::clone(&decoded.image)))
                        .size_full()
                        .object_fit(object_fit),
                )
                .into_any_element(),
        )
    }

    // ==================== 渲染子区域 ====================

    fn render_rail(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let user_dir = user_profile_dir();
        let docs_dir = documents_dir();
        let pics_dir = pictures_dir();

        let mut bottom = div().flex().flex_col().items_center().gap(px(4.0));

        if self.cfg.rail_user {
            let p = user_dir.clone();
            bottom = bottom.child(
                rail_button("rail-user", tr::user_folder(), t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        launch(&p, None, false);
                        this.hide_start();
                        cx.notify();
                    }))
                    .child(fluent_icon("\u{E77B}", 16.0, t.fg)),
            );
        }
        if self.cfg.rail_docs {
            let p = docs_dir.clone();
            bottom = bottom.child(
                rail_button("rail-docs", tr::documents(), t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        launch(&p, None, false);
                        this.hide_start();
                        cx.notify();
                    }))
                    .child(fluent_icon("\u{E8A5}", 16.0, t.fg)),
            );
        }
        if self.cfg.rail_pics {
            let p = pics_dir.clone();
            bottom = bottom.child(
                rail_button("rail-pics", tr::pictures(), t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        launch(&p, None, false);
                        this.hide_start();
                        cx.notify();
                    }))
                    .child(fluent_icon("\u{EB9F}", 16.0, t.fg)),
            );
        }
        if self.cfg.rail_settings {
            bottom = bottom.child(
                rail_button("rail-settings", tr::windows_settings(), t)
                    .on_click(cx.listener(|this, _, _, cx| {
                        launch("ms-settings:", None, false);
                        this.hide_start();
                        cx.notify();
                    }))
                    .child(fluent_icon("\u{E713}", 16.0, t.fg)),
            );
        }
        // 电源按钮（始终显示）
        bottom = bottom.child(
            rail_button("rail-power", tr::power(), t)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.popup = match this.popup {
                        Some(PopupMenu::Power) => None,
                        _ => Some(PopupMenu::Power),
                    };
                    cx.notify();
                }))
                .child(fluent_icon("\u{E7E8}", 16.0, t.fg)),
        );

        let toggle_tip = if self.cfg.app_list_collapsed {
            tr::expand_apps()
        } else {
            tr::collapse_apps()
        };

        div()
            // 侧栏和应用列表的宽度也用于计算磁贴区起点，不能随搜索结果变化。
            .w(px(RAIL_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(t.rail_bg)
            .py(px(10.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .child(
                rail_button("rail-toggle-list", toggle_tip, t)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_app_list_collapsed(!this.cfg.app_list_collapsed);
                        this.save_config();
                        cx.notify();
                    }))
                    .child(fluent_icon("\u{E700}", 16.0, t.fg)),
            )
            .child(bottom)
    }

    fn render_app_list(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let rows = self.build_app_rows();
        let is_searching = !self.search_query.trim().is_empty();
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);

        // 搜索栏（原生 EntityInputHandler 支持 Windows 中文 IME、光标、选区与剪贴板）
        let search_bar = div()
            .id("search-bar-box")
            .mx(px(12.0))
            .mt(px(14.0))
            .mb(px(10.0))
            .px(px(11.0))
            .h(px(36.0))
            .rounded(px(if t.win11_round { 6.0 } else { 2.0 }))
            .bg(t.field_bg)
            .border_1()
            .border_color(if search_focused { t.accent } else { t.field_border })
            .flex()
            .items_center()
            .gap(px(9.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    let handle = this.search_input.read(cx).focus_handle(cx);
                    window.focus(&handle, cx);
                    cx.notify();
                }),
            )
            .child(fluent_icon("\u{E721}", 14.0, t.fg_muted))
            .child(self.search_input.clone())
            .when(!self.search_input.read(cx).is_empty(), |el| {
                el.child(
                    div()
                        .id("clear-search")
                        .px(px(4.0))
                        .cursor_pointer()
                        .tooltip_show_delay(Duration::from_millis(250))
                        .tooltip(build_tooltip(tr::clear_search(), t))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search_input.update(cx, |inp, cx| inp.clear(cx));
                            let handle = this.search_input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                            cx.notify();
                        }))
                        .child(fluent_icon("\u{E711}", 12.0, t.fg_muted)),
                )
            });

        let section_caption = div()
            .px(px(18.0))
            .pt(px(2.0))
            .pb(px(6.0))
            .text_size(px(12.5))
            .text_color(t.fg_muted)
            .child(if is_searching { tr::results() } else { tr::all_apps() });

        // 收集当前存在的字母分组，供字母快速跳转面板启用/灰显判断
        let mut present_letters: HashSet<String> = HashSet::new();
        let mut list_content = div()
            .id("app-list-scroll")
            .track_scroll(&self.app_scroll)
            .size_full()
            .overflow_y_scroll()
            // 滚轮滚动时立即重绘，保证滚动条滑块同步
            .on_scroll(cx.listener(|_this, _, _, cx| cx.notify()))
            .flex()
            .flex_col()
            .px(px(8.0))
            .pb(px(12.0))
            .gap(px(2.0));

        // 拖拽应用时不弹出名称提示，避免遮挡磁贴区
        let show_name_tip = self.active_drag.is_none();
        for (idx, row) in rows.into_iter().enumerate() {
            match row {
                ListRow::Header(letter) => {
                    present_letters.insert(letter.clone());
                    list_content = list_content.child(
                        div()
                            .id(SharedString::from(format!("letter-hdr-{idx}")))
                            .h(px(34.0))
                            .px(px(10.0))
                            .mt(px(6.0))
                            .rounded(px(t.item_radius))
                            .flex()
                            .items_center()
                            .text_size(px(14.0))
                            .text_color(t.fg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.hover_fill))
                            .tooltip_show_delay(Duration::from_millis(350))
                            .tooltip(build_tooltip(tr::jump(), t))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.letter_overlay = true;
                                cx.notify();
                            }))
                            .child(letter),
                    );
                }
                ListRow::Folder {
                    name,
                    target,
                    expanded,
                } => {
                    let fname = name.clone();
                    let menu_name = name.clone();
                    let menu_target = target.clone();
                    let name = SharedString::from(name);
                    let list_icon_px =
                        (26.0 * self.last_scale_factor.clamp(1.0, 4.0)).round().clamp(24.0, 128.0)
                            as i32;
                    let folder_icon_img = target
                        .as_deref()
                        .and_then(|p| self.icons.get_or_request(p, list_icon_px, false));
                    // 图标外框固定 28×28 居中承载 26×26 图标，确保文件夹与应用文字左侧严格对齐
                    let folder_icon_el: AnyElement = if let Some(ri) = folder_icon_img {
                        div()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(img(ImageSource::Render(ri)).w(px(26.0)).h(px(26.0)))
                            .into_any_element()
                    } else {
                        div()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(fluent_icon("\u{E8B7}", 21.0, t.fg_muted))
                            .into_any_element()
                    };

                    list_content = list_content.child(
                        app_list_row(format!("folder-{idx}"), name.clone(), show_name_tip, t)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.expanded_folders.remove(&fname) {
                                    this.expanded_folders.insert(fname.clone());
                                }
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    this.popup = Some(PopupMenu::Folder {
                                        name: menu_name.clone(),
                                        target: menu_target.clone(),
                                        pos: ev.position,
                                    });
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(folder_icon_el)
                            .child(app_list_name(name, t))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .child(fluent_icon(
                                        if expanded { "\u{E70E}" } else { "\u{E70D}" },
                                        11.5,
                                        t.fg_muted,
                                    )),
                            ),
                    );
                }
                ListRow::App {
                    name,
                    target,
                    indented,
                    pinned,
                } => {
                    let list_icon_px =
                        (26.0 * self.last_scale_factor.clamp(1.0, 4.0)).round().clamp(24.0, 128.0)
                            as i32;
                    let icon_img = self.icons.get_or_request(&target, list_icon_px, is_searching);
                    let is_selected = is_searching && idx == self.selected_search_idx;
                    let drag_name = name.clone();
                    let drag_target = target.clone();
                    let menu_name = name.clone();
                    let menu_target = target.clone();
                    let name = SharedString::from(name);

                    let icon_el: AnyElement = if let Some(ri) = icon_img {
                        div()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(img(ImageSource::Render(ri)).w(px(26.0)).h(px(26.0)))
                            .into_any_element()
                    } else {
                        div()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .rounded(px(4.0))
                            .bg(t.hover_fill)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(fluent_icon("\u{E7C3}", 15.0, t.fg_muted))
                            .into_any_element()
                    };

                    list_content = list_content.child(
                        app_list_row(format!("app-{idx}"), name.clone(), show_name_tip, t)
                            .when(indented, |el| el.pl(px(28.0)))
                            .bg(if is_selected {
                                t.selected_fill
                            } else {
                                rgba(0x00000000)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    let pos: (f32, f32) =
                                        (ev.position.x.into(), ev.position.y.into());
                                    this.pending_drag = Some(PendingDrag::App {
                                        name: drag_name.clone(),
                                        target: drag_target.clone(),
                                        already_pinned: pinned,
                                        start_pos: pos,
                                    });
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    this.popup = Some(PopupMenu::App {
                                        name: menu_name.clone(),
                                        target: menu_target.clone(),
                                        pos: ev.position,
                                    });
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(icon_el)
                            .child(app_list_name(name, t))
                            .when(pinned, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .child(fluent_icon("\u{E840}", 12.0, t.fg_muted)),
                                )
                            }),
                    );
                }
            }
        }

        // 字母快速跳转浮层（覆盖应用列表区，`.occlude()` 防穿透）
        let letter_panel = if self.letter_overlay && !is_searching {
            let mut letters: Vec<String> = vec!["#".to_string()];
            for ch in 'A'..='Z' {
                letters.push(ch.to_string());
            }
            let mut grid = div()
                .w_full()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .p(px(14.0));
            for lt in letters {
                let enabled = present_letters.contains(&lt);
                let target_lt = lt.clone();
                let cell = div()
                    .id(SharedString::from(format!("jump-lt-{lt}")))
                    .w(px(58.0))
                    .h(px(48.0))
                    .rounded(px(t.item_radius))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(18.0))
                    .text_color(if enabled { t.fg } else { t.fg_muted })
                    .opacity(if enabled { 1.0 } else { 0.35 })
                    .when(enabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(t.accent).text_color(rgba(0xFFFFFFFF)))
                            // 浮层背景按下鼠标即关闭；这里必须拦住按下事件，
                            // 否则面板在松手前就被移除，下面的单击跳转永远不会触发
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.jump_to_letter(&target_lt);
                                cx.stop_propagation();
                                cx.notify();
                            }))
                    })
                    .child(lt);
                grid = grid.child(cell);
            }

            Some(
                div()
                    .id("letter-jump-overlay")
                    .absolute()
                    .top(px(60.0))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .bg(t.menu_bg)
                    .occlude()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.letter_overlay = false;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(grid),
            )
        } else {
            None
        };

        div()
            .relative()
            .w(px(self.cfg.expanded_list_width() as f32))
            .flex_shrink_0()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .child(search_bar)
            .child(section_caption)
            .child(
                // 滚动条悬浮在列表右缘，不随内容滚动，也不挤占列表宽度
                div()
                    .id("app-list-wrap")
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.set_scroll_area_hovered(ScrollArea::Apps, *hovered, cx);
                    }))
                    .child(list_content)
                    .children(self.render_scrollbar(ScrollArea::Apps, cx)),
            )
            .when_some(letter_panel, |el, panel| el.child(panel))
    }

    fn render_tiles_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let metrics = TileMetrics::from_config(&self.cfg);
        let avail_w = self.board_avail_width();
        let drag_tile_hint = self
            .active_drag
            .as_ref()
            .and_then(|d| d.tile_layout_hint(&self.cfg));
        let drag_group_hint = self
            .active_drag
            .as_ref()
            .and_then(|d| d.group_layout_hint());
        let canvas = layout_groups_canvas(
            &self.cfg.groups,
            avail_w,
            metrics,
            drag_tile_hint,
            drag_group_hint,
        );

        let now = chrono::Local::now();
        let weekday_str = weekday_label(now.weekday());
        let sys = self.live.sys;

        let hold_h = self
            .active_drag
            .as_ref()
            .map(|d| d.hold_height())
            .unwrap_or(0.0);

        let dragging_tile_id: Option<&str> = match self.active_drag.as_ref() {
            Some(ActiveDrag::Tile(d)) if !d.already_pinned => Some(d.tile_id.as_str()),
            _ => None,
        };
        let dragging_group_idx: Option<usize> = match self.active_drag.as_ref() {
            Some(ActiveDrag::Group(d)) => Some(d.group_idx),
            _ => None,
        };

        // 仅在拖到下边缘顶底时通过 drag_scroll_target_h 按需推进高度；平时与刚开始拖拽时保持固定 +24px，不引起滚动条跳动
        let content_h = canvas
            .total_height
            .max(hold_h)
            .max(self.drag_scroll_target_h)
            + 24.0;

        let mut container = div()
            .relative()
            .w(px(canvas.total_width))
            .h(px(content_h));

        for pg in &canvas.groups {
            let gi = pg.group_index;
            let group = &self.cfg.groups[gi];
            let is_editing = self.editing_group == Some(gi);
            let is_group_hovered = self.hovered_group == Some(gi) && self.active_drag.is_none();

            // 正在拖动该分组时，原/目标位置渲染同尺寸的柔和加深占位框
            if dragging_group_idx == Some(gi) {
                container = container.child(
                    div()
                        .absolute()
                        .left(px(pg.x))
                        .top(px(pg.y))
                        .w(px(pg.width))
                        .h(px(pg.height))
                        .rounded(px(if t.win11_round { 8.0 } else { 0.0 }))
                        .bg(t.drop_fill)
                        .border_2()
                        .border_color(t.accent),
                );
                continue;
            }

            let pg_x = pg.x;
            let pg_y = pg.y;

            // 分组标题栏：单击就地编辑，按住拖动 5px 以上进入整组实时拖拽
            let header = div()
                .id(SharedString::from(format!("group-hdr-{gi}")))
                .h(px(TileMetrics::GROUP_HEADER_HEIGHT))
                .pb(px(6.0))
                .px(px(2.0))
                .flex()
                .items_end()
                .justify_between()
                .gap(px(4.0))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if this.active_drag.is_some() {
                        return;
                    }
                    if *hovered {
                        if this.hovered_group != Some(gi) {
                            this.hovered_group = Some(gi);
                            cx.notify();
                        }
                    } else if this.hovered_group == Some(gi) {
                        this.hovered_group = None;
                        cx.notify();
                    }
                }))
                .when(!is_editing, |el| {
                    el.cursor_grab().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if this.editing_group.is_some() {
                                this.commit_inline_edit(cx);
                            }
                            let win_pos: (f32, f32) =
                                (ev.position.x.into(), ev.position.y.into());
                            let (cpos, _) = this.board_content_pos(win_pos);
                            let grab = (
                                (cpos.0 - pg_x).clamp(8.0, 260.0),
                                (cpos.1 - pg_y).clamp(4.0, TileMetrics::GROUP_HEADER_HEIGHT),
                            );
                            this.pending_drag = Some(PendingDrag::Group {
                                group_idx: gi,
                                start_pos: win_pos,
                                grab_offset: grab,
                            });
                            cx.stop_propagation();
                        }),
                    )
                })
                .child(if is_editing {
                    div()
                        .flex_1()
                        .h(px(26.0))
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .bg(t.field_bg)
                        .border_1()
                        .border_color(t.accent)
                        .flex()
                        .items_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(self.inline_input.clone())
                        .into_any_element()
                } else {
                    div()
                        .id(SharedString::from(format!("group-title-{gi}")))
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .when(!group.name.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .text_color(t.fg)
                                    .child(group.name.clone()),
                            )
                        })
                        .when(group.name.trim().is_empty() && is_group_hovered, |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::group_drag()),
                            )
                        })
                        .into_any_element()
                })
                .when(is_group_hovered && !is_editing, |el| {
                    let has_tiles = !group.tiles.is_empty();
                    el.child(
                        div()
                            .id(SharedString::from(format!("group-del-{gi}")))
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(t.item_radius))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.hover_fill))
                            .tooltip_show_delay(Duration::from_millis(250))
                            .tooltip(build_tooltip(tr::delete_group(), t))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if has_tiles {
                                    this.modal = Some(ModalDialog::DeleteGroup {
                                        group_idx: gi,
                                        fate: this.default_tile_fate(gi),
                                    });
                                } else {
                                    this.delete_group(gi, TileFate::Delete);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .child(fluent_icon("\u{E74D}", 11.0, t.fg_muted)),
                    )
                });

            // 分组内磁贴网格画布（继续支持从外部资源管理器直接拖入文件/文件夹）
            let mut grid = div()
                .id(SharedString::from(format!("group-grid-{gi}")))
                .relative()
                .w(px(pg.tile_layout.width))
                .h(px(pg.tile_layout.height.max(metrics.pitch() * 2.0)))
                .drag_over::<ExternalPaths>(move |s, _, _, _| {
                    s.bg(t.drop_fill).rounded(px(t.tile_radius))
                })
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    this.pin_external_paths(paths.paths(), Some(gi));
                    cx.stop_propagation();
                    cx.notify();
                }));

            for pt in &pg.tile_layout.tiles {
                let ti = pt.tile_index;
                let tile = &group.tiles[ti];
                let is_drag_slot = dragging_tile_id == Some(tile.id.as_str());

                // 被拖动磁贴在当前目标槽位渲染柔和加深占位框（真实外观由顶层幽灵紧跟鼠标）
                if is_drag_slot {
                    grid = grid.child(
                        div()
                            .id(SharedString::from(format!("tile-slot-{gi}-{ti}")))
                            .absolute()
                            .left(px(pt.x))
                            .top(px(pt.y))
                            .w(px(pt.width))
                            .h(px(pt.height))
                            .rounded(px(t.tile_radius))
                            .bg(t.drop_fill)
                            .border_2()
                            .border_color(t.accent),
                    );
                    continue;
                }

                let (tile_bg, tile_fg) = t.tile_colors(&self.cfg, tile.color.as_deref());
                let show_title = metrics.show_titles
                    && tile.show_title
                    && tile.size != TileSize::Small;
                let icon_px = metrics.icon_size(tile.size);
                let is_hovered =
                    self.hovered_tile == Some((gi, ti)) && self.active_drag.is_none();
                let is_highlighted = self
                    .highlight_tile_id
                    .as_ref()
                    .is_some_and(|(id, _)| id == &tile.id);

                let pt_x = pt.x;
                let pt_y = pt.y;
                let pt_w = pt.width;
                let pt_h = pt.height;

                // 磁贴内部内容：完整支持 4 种动态磁贴（时钟/日历/系统监视/照片轮播）+ Fill/Stacked 布局
                let body: AnyElement = match tile.kind {
                    TileKind::Clock if tile.live_enabled => div()
                        .size_full()
                        .px(px(6.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(match tile.size {
                                    TileSize::Small => 13.0,
                                    TileSize::Medium => 22.0,
                                    TileSize::Wide => 30.0,
                                    TileSize::Large => 38.0,
                                }))
                                .text_color(tile_fg)
                                .child(now.format("%H:%M").to_string()),
                        )
                        .when(tile.size != TileSize::Small, |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_size(px(if tile.size == TileSize::Large {
                                        14.0
                                    } else {
                                        11.5
                                    }))
                                    .text_color(tile_fg)
                                    .opacity(0.85)
                                    .child(format!("{} {}", now.format(tr::month_day()), weekday_str)),
                            )
                        })
                        .into_any_element(),

                    TileKind::Calendar if tile.live_enabled => div()
                        .size_full()
                        .px(px(6.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(1.0))
                        .when(tile.size != TileSize::Small, |el| {
                            el.child(
                                div()
                                    .text_size(px(if tile.size == TileSize::Large {
                                        13.0
                                    } else {
                                        11.0
                                    }))
                                    .text_color(tile_fg)
                                    .opacity(0.85)
                                    .child(weekday_str),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(match tile.size {
                                    TileSize::Small => 18.0,
                                    TileSize::Medium => 28.0,
                                    TileSize::Wide => 32.0,
                                    TileSize::Large => 46.0,
                                }))
                                .line_height(px(match tile.size {
                                    TileSize::Small => 20.0,
                                    TileSize::Medium => 32.0,
                                    TileSize::Wide => 36.0,
                                    TileSize::Large => 52.0,
                                }))
                                .text_color(tile_fg)
                                .child(now.format("%-d").to_string()),
                        )
                        .when(tile.size != TileSize::Small, |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(tile_fg)
                                    .opacity(0.75)
                                    .child(now.format(tr::year_month()).to_string()),
                            )
                        })
                        .into_any_element(),

                    TileKind::System if tile.live_enabled => {
                        let cpu_pct = sys.cpu_percent.clamp(0.0, 100.0);
                        let mem_pct = (sys.mem_percent as f32).clamp(0.0, 100.0);
                        let track_bg = rgba(0xFFFFFF2E);
                        let bar_fg = tile_fg;

                        if tile.size == TileSize::Small {
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .text_size(px(10.0))
                                .text_color(tile_fg)
                                .child(format!("C {:0.0}%", cpu_pct))
                                .child(format!("M {:0.0}%", mem_pct))
                                .into_any_element()
                        } else {
                            let show_gb = matches!(tile.size, TileSize::Wide | TileSize::Large);
                            div()
                                .size_full()
                                .px(px(10.0))
                                .py(px(8.0))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(if tile.size == TileSize::Large { 10.0 } else { 6.0 }))
                                // CPU 行
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .flex()
                                                .justify_between()
                                                .text_size(px(11.0))
                                                .text_color(tile_fg)
                                                .child("CPU")
                                                .child(format!("{:.0}%", cpu_pct)),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(5.0))
                                                .rounded(px(3.0))
                                                .bg(track_bg)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(cpu_pct / 100.0))
                                                        .bg(bar_fg),
                                                ),
                                        ),
                                )
                                // 内存行
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .flex()
                                                .justify_between()
                                                .text_size(px(11.0))
                                                .text_color(tile_fg)
                                                .child(tr::memory())
                                                .child(format!("{:.0}%", mem_pct)),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(5.0))
                                                .rounded(px(3.0))
                                                .bg(track_bg)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(mem_pct / 100.0))
                                                        .bg(bar_fg),
                                                ),
                                        ),
                                )
                                .when(show_gb && sys.mem_total_gb > 0.1, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(tile_fg)
                                            .opacity(0.8)
                                            .child(format!(
                                                "{:.1} / {:.1} GB",
                                                sys.mem_used_gb, sys.mem_total_gb
                                            )),
                                    )
                                })
                                .into_any_element()
                        }
                    }

                    TileKind::Photos if tile.live_enabled => {
                        if let Some(photo) = self.live.photo_for(&tile.id) {
                            div()
                                .relative()
                                .size_full()
                                .overflow_hidden()
                                .rounded(px(t.tile_radius))
                                .child(
                                    img(ImageSource::Render(Arc::clone(&photo.image)))
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                )
                                .when(show_title, |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .right_0()
                                            .bottom_0()
                                            .px(px(6.0))
                                            .pt(px(14.0))
                                            .pb(px(4.0))
                                            .rounded_b(px(t.tile_radius))
                                            .bg(linear_gradient(
                                                180.0,
                                                linear_color_stop(rgba(0x00000000), 0.0),
                                                linear_color_stop(rgba(0x000000BC), 0.75),
                                            ))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w(px(0.0))
                                                    .line_clamp(2)
                                                    .text_ellipsis()
                                                    .text_size(px(11.0))
                                                    .line_height(px(14.0))
                                                    .text_color(rgba(0xFFFFFFFF))
                                                    .child(tile.display_title().to_owned()),
                                            ),
                                    )
                                })
                                .into_any_element()
                        } else {
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(4.0))
                                .child(fluent_icon("\u{EB9F}", icon_px * 0.8, tile_fg))
                                .when(show_title, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(tile_fg)
                                            .child(tile.display_title().to_owned()),
                                    )
                                })
                                .into_any_element()
                        }
                    }

                    _ => {
                        let req_px = metrics.icon_request_pixels(tile.size, t.is_fill_layout, self.last_scale_factor);
                        let icon_source = tile
                            .custom_icon
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or(tile.target.as_deref());
                        let icon_img =
                            icon_source.and_then(|p| self.icons.get_or_request(p, req_px, true));

                        let fallback_glyph = match tile.kind {
                            TileKind::Clock => "\u{E823}",
                            TileKind::Calendar => "\u{E787}",
                            TileKind::System => "\u{E9D9}",
                            TileKind::Photos => "\u{EB9F}",
                            TileKind::App => "\u{E7C3}",
                        };

                        if t.is_fill_layout {
                            let base_pad = metrics.fill_padding(tile.size);
                            let pad = if is_hovered {
                                (base_pad - 2.0).max(1.0)
                            } else {
                                base_pad
                            };
                            let fill_side = (pt.width.min(pt.height) - pad * 2.0).max(16.0);

                            let icon_el: AnyElement = if let Some(ri) = icon_img {
                                img(ImageSource::Render(ri))
                                    .w(px(fill_side))
                                    .h(px(fill_side))
                                    .into_any_element()
                            } else {
                                fluent_icon(fallback_glyph, fill_side * 0.55, tile_fg)
                                    .into_any_element()
                            };

                            div()
                                .relative()
                                .size_full()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon_el)
                                .when(show_title && is_hovered, |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .left(px(0.0))
                                            .right(px(0.0))
                                            .bottom(px(0.0))
                                            .px(px(6.0))
                                            .pt(px(14.0))
                                            .pb(px(5.0))
                                            .rounded_b(px(t.tile_radius))
                                            .bg(linear_gradient(
                                                180.0,
                                                linear_color_stop(rgba(0x00000000), 0.0),
                                                linear_color_stop(rgba(0x000000C4), 0.72),
                                            ))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w(px(0.0))
                                                    .line_clamp(2)
                                                    .text_ellipsis()
                                                    .text_center()
                                                    .text_size(px(11.0))
                                                    .line_height(px(14.0))
                                                    .text_color(rgba(0xFFFFFFFF))
                                                    .child(tile.display_title().to_owned()),
                                            ),
                                    )
                                })
                                .into_any_element()
                        } else {
                            let icon_el: AnyElement = if let Some(ri) = icon_img {
                                img(ImageSource::Render(ri))
                                    .w(px(icon_px))
                                    .h(px(icon_px))
                                    .into_any_element()
                            } else {
                                fluent_icon(fallback_glyph, icon_px * 0.72, tile_fg)
                                    .into_any_element()
                            };

                            let title_font = (11.5 * metrics.scale().clamp(0.85, 1.15)).round();
                            let line_h = title_font + 3.0;
                            // 标题区固定占精确两行高度，保证单行与两行标题的同行图标水平对齐；
                            // 底部负边距取约 0.85 行高，使单行标题上下留白均衡且两行标题不裁切
                            let title_box_h = line_h * 2.0;
                            let bottom_nudge = (line_h * 0.85).round();
                            div()
                                .size_full()
                                .px(px(4.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .child(div().flex_shrink_0().child(icon_el))
                                .when(show_title, |el| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .h(px(title_box_h))
                                            .mt(px(5.0))
                                            .mb(px(-bottom_nudge))
                                            .overflow_hidden()
                                            .line_clamp(2)
                                            .text_ellipsis()
                                            .text_center()
                                            .text_size(px(title_font))
                                            .line_height(px(line_h))
                                            .text_color(tile_fg)
                                            .child(tile.display_title().to_owned()),
                                    )
                                })
                                .into_any_element()
                        }
                    }
                };

                let tile_el = div()
                    .id(SharedString::from(format!("tile-{gi}-{ti}")))
                    .absolute()
                    .left(px(pt.x))
                    .top(px(pt.y))
                    .w(px(pt.width))
                    .h(px(pt.height))
                    .rounded(px(t.tile_radius))
                    .bg(tile_bg)
                    .border_1()
                    .border_color(if is_highlighted {
                        t.accent
                    } else {
                        t.tile_border
                    })
                    .when(is_highlighted, |el| el.border_2())
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.tile_hover_bg).border_color(t.tile_hover_border))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if this.active_drag.is_some() {
                            return;
                        }
                        if *hovered {
                            if this.hovered_tile != Some((gi, ti)) {
                                this.hovered_tile = Some((gi, ti));
                                cx.notify();
                            }
                        } else if this.hovered_tile == Some((gi, ti)) {
                            this.hovered_tile = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if this.editing_group.is_some() {
                                this.commit_inline_edit(cx);
                            }
                            let win_pos: (f32, f32) =
                                (ev.position.x.into(), ev.position.y.into());
                            let (cpos, _) = this.board_content_pos(win_pos);
                            let tile_origin_x = pg_x + pt_x;
                            let tile_origin_y =
                                pg_y + TileMetrics::GROUP_HEADER_HEIGHT + pt_y;
                            let grab = (
                                (cpos.0 - tile_origin_x).clamp(4.0, pt_w - 4.0),
                                (cpos.1 - tile_origin_y).clamp(4.0, pt_h - 4.0),
                            );
                            this.pending_drag = Some(PendingDrag::Tile {
                                group_idx: gi,
                                tile_idx: ti,
                                start_pos: win_pos,
                                grab_offset: grab,
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.popup = Some(PopupMenu::Tile {
                                group_idx: gi,
                                tile_idx: ti,
                                pos: ev.position,
                            });
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(body);

                grid = grid.child(tile_el);
            }

            let group_box = div()
                .absolute()
                .left(px(pg.x))
                .top(px(pg.y))
                .w(px(pg.width))
                .flex()
                .flex_col()
                .child(header)
                .child(grid);

            container = container.child(group_box);
        }

        let scroll_view = div()
            .id("tiles-canvas-scroll")
            .track_scroll(&self.tiles_scroll)
            .size_full()
            .overflow_y_scroll()
            .px(px(20.0))
            .py(px(12.0))
            .on_scroll(cx.listener(|_this, _, _, cx| {
                // 滚轮滚动时立即通知重绘，保证右侧悬浮滚动条滑块零延迟同步
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.editing_group.is_some() {
                        this.commit_inline_edit(cx);
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.pin_external_paths(paths.paths(), None);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.popup = Some(PopupMenu::Canvas { pos: ev.position });
                    cx.notify();
                }),
            )
            .child(container);

        div()
            .id("tiles-board-wrap")
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.set_scroll_area_hovered(ScrollArea::Tiles, *hovered, cx);
            }))
            .child(scroll_view)
            .children(self.render_scrollbar(ScrollArea::Tiles, cx))
    }

    /// 渲染指定区域右缘的悬浮滚动条。
    /// 仅当内容溢出，且鼠标位于该区域内（或正在拖它的滑块 / 在磁贴区拖拽）时显示。
    fn render_scrollbar(&self, area: ScrollArea, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.theme;
        let dragging = self.scrollbar_drag.is_some_and(|d| d.area == area);
        // 拖动某个滑块时鼠标可能滑入另一区域，此时另一区域不显示滚动条
        let hovered = self.scroll_area_hovered == Some(area) && self.scrollbar_drag.is_none();
        let tile_dragging = area == ScrollArea::Tiles
            && self.active_drag.is_some()
            && self.is_drag_cursor_near_board();
        if !(dragging || hovered || tile_dragging) {
            return None;
        }
        let (vh, max_off, track_pad, thumb_top, thumb_h) = self.scrollbar_metrics(area)?;
        let is_active = dragging || (hovered && self.scrollbar_hovered == Some(area));
        let (thumb_w, thumb_color) = if is_active {
            (6.0, t.scrollbar_thumb_hover)
        } else {
            (5.0, t.scrollbar_thumb)
        };
        let track_h = (vh - track_pad * 2.0).max(20.0);
        let thumb_travel = (track_h - thumb_h).max(1.0);
        let (track_id, thumb_id) = match area {
            ScrollArea::Apps => ("app-list-scrollbar", "app-list-scrollbar-thumb"),
            ScrollArea::Tiles => ("tiles-canvas-scrollbar", "tiles-canvas-scrollbar-thumb"),
        };

        let bar = div()
            .id(track_id)
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(14.0))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered != (this.scrollbar_hovered == Some(area)) {
                    this.scrollbar_hovered = hovered.then_some(area);
                    cx.notify();
                }
            }))
            // 点击轨道空白处直接跳转并允许按住继续拖动
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let handle = this.scroll_handle(area);
                    let by: f32 = handle.bounds().origin.y.into();
                    let win_y: f32 = ev.position.y.into();
                    let desired_top =
                        (win_y - by - thumb_h * 0.5).clamp(track_pad, track_pad + thumb_travel);
                    let progress = ((desired_top - track_pad) / thumb_travel).clamp(0.0, 1.0);
                    let next_scroll_y = progress * max_off;
                    handle.set_offset(point(handle.offset().x, px(-next_scroll_y)));
                    this.scrollbar_drag = Some(ScrollbarDrag {
                        area,
                        start_mouse_y: win_y,
                        start_scroll_y: next_scroll_y,
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id(thumb_id)
                    .absolute()
                    .right(px(3.0))
                    .top(px(thumb_top))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(thumb_color)
                    // 按住滑块拖动：保持点击瞬间相对位置不变，避免跳动
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.scrollbar_drag = Some(ScrollbarDrag {
                                area,
                                start_mouse_y: ev.position.y.into(),
                                start_scroll_y: (-f32::from(this.scroll_handle(area).offset().y))
                                    .max(0.0),
                            });
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            );
        Some(bar.into_any_element())
    }

    /// 渲染跟随鼠标的真实拖拽幽灵浮层（真实磁贴 / 应用图标+已固定角标 / 整组缩略卡片）
    fn render_drag_ghost(&self) -> Option<AnyElement> {
        let drag = self.active_drag.as_ref()?;
        let t = self.theme;
        let metrics = TileMetrics::from_config(&self.cfg);

        match drag {
            ActiveDrag::Tile(d) => {
                let (cx, cy) = d.cursor_win;
                let (gx, gy) = d.grab_offset;

                if d.is_new {
                    // 从应用列表拖入：64×64 圆角玻璃底板 + 44×44 高清图标；已固定应用叠加「已固定」角标
                    let drag_icon_px =
                        (44.0 * self.last_scale_factor.clamp(1.0, 4.0)).round().clamp(32.0, 192.0)
                            as i32;
                    let icon_img = d
                        .ghost_tile
                        .target
                        .as_deref()
                        .and_then(|p| self.icons.get_or_request(p, drag_icon_px, true));
                    let left = cx - 44.0;
                    let top = cy - 32.0;

                    let plate = div()
                        .w(px(64.0))
                        .h(px(64.0))
                        .rounded(px(if t.win11_round { 8.0 } else { 2.0 }))
                        .bg(t.menu_bg)
                        .border_1()
                        .border_color(t.menu_border)
                        .shadow_lg()
                        .opacity(if d.already_pinned { 0.65 } else { 0.92 })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if let Some(ri) = icon_img {
                            img(ImageSource::Render(ri))
                                .w(px(44.0))
                                .h(px(44.0))
                                .into_any_element()
                        } else {
                            fluent_icon("\u{E7C3}", 28.0, t.fg).into_any_element()
                        });

                    return Some(
                        div()
                            .absolute()
                            .left(px(left))
                            .top(px(top))
                            .w(px(88.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(plate)
                            .when(d.already_pinned, |el| {
                                el.child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(2.0))
                                        .rounded(px(10.0))
                                        .bg(t.menu_bg)
                                        .border_1()
                                        .border_color(t.menu_border)
                                        .shadow_md()
                                        .text_size(px(11.5))
                                        .text_color(t.fg)
                                        .child(tr::pinned()),
                                )
                            })
                            .into_any_element(),
                    );
                }

                // 拖动已有磁贴：按真实尺寸渲染真实磁贴外观（透明样式补一层玻璃底色便于辨识）
                let tile = &d.ghost_tile;
                let (gw, gh) = d.ghost_size;
                let (mut bg, fg) = t.tile_colors(&self.cfg, tile.color.as_deref());
                if self.cfg.tile_style == "Transparent" && tile.color.is_none() {
                    bg = t.menu_bg;
                }
                let req_px = metrics.icon_request_pixels(tile.size, t.is_fill_layout, self.last_scale_factor);
                let icon_source = tile
                    .custom_icon
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(tile.target.as_deref());
                let icon_img =
                    icon_source.and_then(|p| self.icons.get_or_request(p, req_px, true));
                let fallback_glyph = match tile.kind {
                    TileKind::Clock => "\u{E823}",
                    TileKind::Calendar => "\u{E787}",
                    TileKind::System => "\u{E9D9}",
                    TileKind::Photos => "\u{EB9F}",
                    TileKind::App => "\u{E7C3}",
                };
                let icon_side = if t.is_fill_layout {
                    (gw.min(gh) - metrics.fill_padding(tile.size) * 2.0).max(16.0)
                } else {
                    metrics.icon_size(tile.size)
                };
                let show_title =
                    !t.is_fill_layout && metrics.show_titles && tile.show_title && tile.size != TileSize::Small;
                let ghost_font = (11.5 * metrics.scale().clamp(0.85, 1.15)).round();
                let ghost_line_h = ghost_font + 3.0;
                let ghost_nudge = (ghost_line_h * 0.85).round();

                Some(
                    div()
                        .absolute()
                        .left(px(cx - gx))
                        .top(px(cy - gy))
                        .w(px(gw))
                        .h(px(gh))
                        .rounded(px(t.tile_radius))
                        .bg(bg)
                        .border_1()
                        .border_color(t.accent)
                        .shadow_lg()
                        .opacity(0.90)
                        .px(px(4.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .child(div().flex_shrink_0().child(if let Some(ri) = icon_img {
                            img(ImageSource::Render(ri))
                                .w(px(icon_side))
                                .h(px(icon_side))
                                .into_any_element()
                        } else {
                            fluent_icon(fallback_glyph, icon_side * 0.65, fg).into_any_element()
                        }))
                        .when(show_title, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .h(px(ghost_line_h * 2.0))
                                    .mt(px(5.0))
                                    .mb(px(-ghost_nudge))
                                    .overflow_hidden()
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .text_center()
                                    .text_size(px(ghost_font))
                                    .line_height(px(ghost_line_h))
                                    .text_color(fg)
                                    .child(tile.display_title().to_owned()),
                            )
                        })
                        .into_any_element(),
                )
            }

            ActiveDrag::Group(d) => {
                // 拖动分组：渲染整组半透明预览卡片（标题 + 缩略磁贴网格）
                let (cx, cy) = d.cursor_win;
                let (gx, gy) = d.grab_offset;
                let (gw, gh) = d.ghost_size;
                let cols = d.ghost_group.effective_cells(metrics.group_cells);
                let tl = layout_group_tiles(&d.ghost_group.tiles, cols, metrics, None);

                let mut mini_grid = div()
                    .relative()
                    .w(px(tl.width))
                    .h(px(tl.height.max(metrics.pitch() * 2.0)));

                for pt in &tl.tiles {
                    let tile = &d.ghost_group.tiles[pt.tile_index];
                    let (tile_bg, tile_fg) = t.tile_colors(&self.cfg, tile.color.as_deref());
                    let req_px = metrics.icon_request_pixels(tile.size, t.is_fill_layout, self.last_scale_factor);
                    let icon_source = tile
                        .custom_icon
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .or(tile.target.as_deref());
                    let icon_img =
                        icon_source.and_then(|p| self.icons.get_or_request(p, req_px, false));
                    let side = if t.is_fill_layout {
                        (pt.width.min(pt.height) - metrics.fill_padding(tile.size) * 2.0).max(14.0)
                    } else {
                        metrics.icon_size(tile.size)
                    };
                    mini_grid = mini_grid.child(
                        div()
                            .absolute()
                            .left(px(pt.x))
                            .top(px(pt.y))
                            .w(px(pt.width))
                            .h(px(pt.height))
                            .rounded(px(t.tile_radius))
                            .bg(tile_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(if let Some(ri) = icon_img {
                                img(ImageSource::Render(ri))
                                    .w(px(side))
                                    .h(px(side))
                                    .into_any_element()
                            } else {
                                fluent_icon("\u{E7C3}", side * 0.55, tile_fg).into_any_element()
                            }),
                    );
                }

                let title_text = if d.ghost_group.name.trim().is_empty() {
                    tr::group().to_string()
                } else {
                    d.ghost_group.name.clone()
                };

                Some(
                    div()
                        .absolute()
                        .left(px(cx - gx))
                        .top(px(cy - gy))
                        .w(px(gw + 12.0))
                        .h(px(gh + 8.0))
                        .px(px(6.0))
                        .pb(px(6.0))
                        .rounded(px(if t.win11_round { 8.0 } else { 0.0 }))
                        .bg(t.menu_bg)
                        .border_1()
                        .border_color(t.accent)
                        .shadow_lg()
                        .opacity(0.88)
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .h(px(TileMetrics::GROUP_HEADER_HEIGHT))
                                .pb(px(6.0))
                                .flex()
                                .items_end()
                                .text_size(px(13.0))
                                .text_color(t.fg)
                                .child(title_text),
                        )
                        .child(mini_grid)
                        .into_any_element(),
                )
            }
        }
    }

    /// 渲染浮层菜单（磁贴右键 / 应用右键 / 空白处右键 / 电源菜单）
    ///
    /// 使用全屏 `.occlude()` 透明遮罩 + 卡片 `.occlude()` 彻底阻断鼠标 hover / 点击穿透。
    fn render_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.popup.clone()?;
        let t = self.theme;

        let menu_item = |id: String,
                         glyph: Option<&'static str>,
                         label: String,
                         on_click_fn: Box<dyn Fn(&mut StartView, &mut Window, &mut Context<StartView>)>| {
            div()
                .id(SharedString::from(id))
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(t.item_radius))
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(px(13.0))
                .text_color(t.fg)
                .cursor_pointer()
                .hover(move |s| s.bg(t.menu_hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.popup = None;
                    on_click_fn(this, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .when_some(glyph, |el, g| el.child(fluent_icon(g, 13.5, t.fg)))
                .child(label)
        };

        // 切换项：固定文案 + 右侧开关；点击后不关闭菜单，便于即时看到状态变化
        let toggle_item = |id: String,
                           glyph: Option<&'static str>,
                           label: String,
                           checked: bool,
                           on_toggle: Box<dyn Fn(&mut StartView, &mut Window, &mut Context<StartView>)>| {
            let track_bg = if checked { t.accent } else { t.hover_fill };
            let track_border = if checked { t.accent } else { t.field_border };
            div()
                .id(SharedString::from(id))
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(t.item_radius))
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(px(13.0))
                .text_color(t.fg)
                .cursor_pointer()
                .hover(move |s| s.bg(t.menu_hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_toggle(this, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .when_some(glyph, |el, g| el.child(fluent_icon(g, 13.5, t.fg)))
                .child(div().flex_1().child(label))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(32.0))
                        .h(px(16.0))
                        .px(px(2.0))
                        .rounded(px(8.0))
                        .bg(track_bg)
                        .border_1()
                        .border_color(track_border)
                        .flex()
                        .items_center()
                        .when(checked, |el| el.justify_end())
                        .when(!checked, |el| el.justify_start())
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded(px(5.0))
                                .bg(if checked { rgba(0xFFFFFFFF) } else { t.fg_muted }),
                        ),
                )
        };

        // 选择项：标题行 + 下方分段按钮，一次列出全部可选值，当前值高亮；点击不关闭菜单
        type MenuAction = Box<dyn Fn(&mut StartView, &mut Window, &mut Context<StartView>)>;
        let choice_item = |id: &'static str,
                           glyph: Option<&'static str>,
                           label: &'static str,
                           options: Vec<(&'static str, bool, MenuAction)>| {
            let mut segments = div()
                .p(px(2.0))
                .rounded(px(t.item_radius + 1.0))
                .bg(t.hover_fill)
                .flex()
                .items_center()
                .gap(px(2.0));
            for (i, (opt_label, active, on_pick)) in options.into_iter().enumerate() {
                segments = segments.child(
                    div()
                        .id(SharedString::from(format!("{id}-{i}")))
                        .flex_1()
                        .h(px(24.0))
                        .rounded(px(t.item_radius))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .when(active, |el| el.bg(t.accent).text_color(rgba(0xFFFFFFFF)))
                        .when(!active, |el| {
                            el.text_color(t.fg)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.menu_hover))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !active {
                                on_pick(this, window, cx);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(opt_label),
                );
            }
            div()
                .px(px(10.0))
                .pt(px(4.0))
                .pb(px(4.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .text_size(px(13.0))
                        .text_color(t.fg)
                        .when_some(glyph, |el, g| el.child(fluent_icon(g, 13.5, t.fg)))
                        .child(label),
                )
                .child(segments)
        };

        let separator = || {
            div()
                .h(px(1.0))
                .my(px(3.0))
                .mx(px(6.0))
                .bg(t.menu_border)
        };

        let mut card = div()
            .id("popup-menu-card")
            .occlude()
            // 英文四等分按钮需要容纳 Calendar、Medium 等完整单词。
            .w(px(if tr::is_english() { 276.0 } else { 224.0 }))
            .p(px(5.0))
            .rounded(px(if t.win11_round { 8.0 } else { 0.0 }))
            .bg(t.menu_bg)
            .border_1()
            .border_color(t.menu_border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        let wrap_backdrop = |positioned_card: Div| -> AnyElement {
            div()
                .id("popup-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.popup = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.popup = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(positioned_card)
                .into_any_element()
        };

        let pos = match popup {
            PopupMenu::Power => {
                card = card
                    .w(px(176.0))
                    .child(menu_item(
                        "pwr-lock".into(),
                        Some("\u{E72E}"),
                        tr::lock().into(),
                        Box::new(|this, _, _| {
                            this.hide_start();
                            power_lock();
                        }),
                    ))
                    .child(menu_item(
                        "pwr-sleep".into(),
                        Some("\u{E708}"),
                        tr::sleep().into(),
                        Box::new(|this, _, _| {
                            this.hide_start();
                            power_sleep();
                        }),
                    ))
                    .child(menu_item(
                        "pwr-signout".into(),
                        Some("\u{F3B1}"),
                        tr::sign_out().into(),
                        Box::new(|this, _, _| {
                            this.hide_start();
                            power_sign_out();
                        }),
                    ))
                    .child(menu_item(
                        "pwr-restart".into(),
                        Some("\u{E777}"),
                        tr::restart().into(),
                        Box::new(|this, _, _| {
                            this.hide_start();
                            power_restart();
                        }),
                    ))
                    .child(menu_item(
                        "pwr-shutdown".into(),
                        Some("\u{E7E8}"),
                        tr::shutdown().into(),
                        Box::new(|this, _, _| {
                            this.hide_start();
                            power_shutdown();
                        }),
                    ));
                return Some(wrap_backdrop(
                    div()
                        .absolute()
                        .left(px(RAIL_WIDTH + 6.0))
                        .bottom(px(12.0))
                        .child(card),
                ));
            }

            PopupMenu::Tile {
                group_idx,
                tile_idx,
                pos,
            } => {
                let Some(tile) = self
                    .cfg
                    .groups
                    .get(group_idx)
                    .and_then(|g| g.tiles.get(tile_idx))
                    .cloned()
                else {
                    return None;
                };

                // 磁贴大小（小 / 中 / 宽 / 大），与“图标布局”“主题”同款分段选择
                card = card
                    .child(choice_item(
                        "tile-size",
                        Some("\u{E740}"),
                        tr::tile_size(),
                        [
                            TileSize::Small,
                            TileSize::Medium,
                            TileSize::Wide,
                            TileSize::Large,
                        ]
                        .into_iter()
                        .map(|sz| {
                            let action: MenuAction = Box::new(move |this, _, _| {
                                if let Some(tl) = this
                                    .cfg
                                    .groups
                                    .get_mut(group_idx)
                                    .and_then(|g| g.tiles.get_mut(tile_idx))
                                {
                                    tl.size = sz;
                                    this.save_config();
                                }
                            });
                            (sz.label(), tile.size == sz, action)
                        })
                        .collect(),
                    ))
                    .child(separator());

                // 重命名、隐藏/显示标题
                let title_for_rename = tile.display_title().to_owned();
                card = card
                    .child(menu_item(
                        "tile-rename".into(),
                        Some("\u{E8AC}"),
                        tr::rename().into(),
                        Box::new(move |this, window, cx| {
                            this.begin_modal_input(
                                ModalDialog::RenameTile {
                                    group_idx,
                                    tile_idx,
                                },
                                title_for_rename.clone(),
                                tr::rename_hint,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(toggle_item(
                        "tile-toggle-title".into(),
                        Some("\u{E8D2}"),
                        tr::show_titles().into(),
                        tile.show_title,
                        Box::new(move |this, _, _| {
                            if let Some(tl) = this
                                .cfg
                                .groups
                                .get_mut(group_idx)
                                .and_then(|g| g.tiles.get_mut(tile_idx))
                            {
                                tl.show_title = !tl.show_title;
                                this.save_config();
                            }
                        }),
                    ));

                // 动态磁贴专属开关与照片目录选择
                if tile.kind != TileKind::App {
                    let live_on = tile.live_enabled;
                    card = card.child(toggle_item(
                        "tile-toggle-live".into(),
                        Some("\u{E768}"),
                        tr::live().into(),
                        live_on,
                        Box::new(move |this, _, _| {
                            if let Some(tl) = this
                                .cfg
                                .groups
                                .get_mut(group_idx)
                                .and_then(|g| g.tiles.get_mut(tile_idx))
                            {
                                tl.live_enabled = !tl.live_enabled;
                                this.save_config();
                                let _ = this.live.tick_second(&this.cfg);
                            }
                        }),
                    ));
                    if tile.kind == TileKind::Photos {
                        let tid = tile.id.clone();
                        let cur_dir = tile.target.clone();
                        card = card.child(menu_item(
                            "tile-pick-photos".into(),
                            Some("\u{E8B7}"),
                            tr::choose_photos().into(),
                            Box::new(move |this, _, _| {
                                let tx = this.event_tx.clone();
                                let id = tid.clone();
                                pick_folder_async(
                                    tr::slideshow(),
                                    cur_dir.clone(),
                                    move |folder| {
                                        let _ = tx.try_send(SystemEvent::PhotoFolderPicked {
                                            tile_id: id,
                                            folder,
                                        });
                                    },
                                );
                            }),
                        ));
                    }
                }

                // 磁贴自定义色板
                let mut swatches = div()
                    .px(px(10.0))
                    .pt(px(5.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_wrap()
                    .gap(px(5.0));
                // 第一个块：恢复默认色
                let is_default_color = tile.color.is_none();
                swatches = swatches.child(
                    div()
                        .id("tile-color-default")
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(4.0))
                        .bg(t.hover_fill)
                        .border_1()
                        .border_color(if is_default_color {
                            t.accent
                        } else {
                            t.menu_border
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .tooltip_show_delay(Duration::from_millis(200))
                        .tooltip(build_tooltip(tr::reset_color(), t))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(tl) = this
                                .cfg
                                .groups
                                .get_mut(group_idx)
                                .and_then(|g| g.tiles.get_mut(tile_idx))
                            {
                                tl.color = None;
                                this.save_config();
                            }
                            this.popup = None;
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(fluent_icon("\u{E711}", 9.0, t.fg_muted)),
                );
                for (c_name, hex) in TILE_COLOR_SWATCHES {
                    let selected = tile
                        .color
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(hex));
                    let col_rgba = crate::ui::theme::parse_hex_rgba(hex).unwrap_or(t.accent);
                    let hex_owned = (*hex).to_string();
                    swatches = swatches.child(
                        div()
                            .id(SharedString::from(format!("tile-col-{hex}")))
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(4.0))
                            .bg(col_rgba)
                            .border_1()
                            .border_color(if selected {
                                rgba(0xFFFFFFFF)
                            } else {
                                rgba(0x00000033)
                            })
                            .cursor_pointer()
                            .tooltip_show_delay(Duration::from_millis(200))
                            .tooltip(build_tooltip(c_name(), t))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(tl) = this
                                    .cfg
                                    .groups
                                    .get_mut(group_idx)
                                    .and_then(|g| g.tiles.get_mut(tile_idx))
                                {
                                    tl.color = Some(hex_owned.clone());
                                    this.save_config();
                                }
                                this.popup = None;
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    );
                }

                card = card
                    .child(separator())
                    .child(
                        div()
                            .px(px(10.0))
                            .pt(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .text_size(px(13.0))
                            .text_color(t.fg)
                            .child(fluent_icon("\u{E790}", 13.5, t.fg))
                            .child(tr::tile_color()),
                    )
                    .child(swatches)
                    .child(separator());

                // 应用磁贴专属操作
                if tile.kind == TileKind::App {
                    card = card.child(menu_item(
                        "tile-launch-settings".into(),
                        Some("\u{E70F}"),
                        tr::launch_settings().into(),
                        Box::new(move |this, window, cx| {
                            this.open_tile_launch_settings(group_idx, tile_idx, window, cx);
                        }),
                    ));
                    // 原快捷方式已被删除时，「打开文件位置」等操作改为针对备份
                    if let Some(p) = tile.target.as_deref().map(resolve_target) {
                        let p_admin = p.clone();
                        let a_admin = tile.arguments.clone();
                        let d_admin = tile.working_directory.clone();
                        card = card.child(menu_item(
                            "tile-admin".into(),
                            Some("\u{E7EF}"),
                            tr::admin().into(),
                            Box::new(move |this, _, _| {
                                this.launch_app_item(
                                    &p_admin,
                                    a_admin.as_deref(),
                                    d_admin.as_deref(),
                                    true,
                                );
                            }),
                        ));
                        if Path::new(&p).exists() {
                            card = card.child(menu_item(
                                "tile-loc".into(),
                                Some("\u{E838}"),
                                tr::location().into(),
                                Box::new(move |this, _, _| {
                                    open_location(&p);
                                    if !this.cfg.keep_open_after_launch {
                                        this.hide_start();
                                    }
                                }),
                            ));
                        }
                    }
                }

                card = card.child(menu_item(
                    "tile-unpin".into(),
                    Some("\u{E77A}"),
                    tr::unpin().into(),
                    Box::new(move |this, _, _| {
                        this.unpin_tile(group_idx, tile_idx);
                    }),
                ));
                pos
            }

            PopupMenu::App { name, target, pos } => {
                let pinned = self.is_target_pinned(&target);
                let t_open = target.clone();
                let t_pin = target.clone();
                let n_pin = name.clone();
                let t_admin = target.clone();
                let t_loc = target.clone();
                let is_lnk = target.to_ascii_lowercase().ends_with(".lnk") && Path::new(&target).exists();
                let n_del = name.clone();
                let t_del = target.clone();

                card = card
                    .child(menu_item(
                        "app-open".into(),
                        Some("\u{E8A7}"),
                        tr::open().into(),
                        Box::new(move |this, _, _| {
                            this.launch_app_item(&t_open, None, None, false);
                        }),
                    ))
                    .child(if pinned {
                        menu_item(
                            "app-unpin".into(),
                            Some("\u{E77A}"),
                            tr::unpin_start().into(),
                            Box::new(move |this, _, _| {
                                this.unpin_by_target(&t_pin);
                            }),
                        )
                    } else {
                        menu_item(
                            "app-pin".into(),
                            Some("\u{E840}"),
                            tr::pin_start().into(),
                            Box::new(move |this, _, _| {
                                this.pin_app(n_pin.clone(), t_pin.clone(), None);
                            }),
                        )
                    })
                    .child(menu_item(
                        "app-admin".into(),
                        Some("\u{E7EF}"),
                        tr::admin().into(),
                        Box::new(move |this, _, _| {
                            this.launch_app_item(&t_admin, None, None, true);
                        }),
                    ));

                if Path::new(&t_loc).exists() {
                    card = card.child(menu_item(
                        "app-loc".into(),
                        Some("\u{E838}"),
                        tr::location().into(),
                        Box::new(move |this, _, _| {
                            open_location(&t_loc);
                            this.hide_start();
                        }),
                    ));
                }
                if is_lnk {
                    card = card.child(separator()).child(menu_item(
                        "app-del-lnk".into(),
                        Some("\u{E74D}"),
                        tr::delete_link().into(),
                        Box::new(move |this, _, _| {
                            this.modal = Some(ModalDialog::DeleteShortcut {
                                name: n_del.clone(),
                                target: t_del.clone(),
                            });
                        }),
                    ));
                }
                pos
            }

            PopupMenu::Folder { name, target, pos } => {
                let n_all = name.clone();
                // 目录已被卸载程序删除时，不提供固定与打开位置
                let target = target.filter(|p| Path::new(p).exists());

                if let Some(t_pin) = target.clone() {
                    card = card.child(if self.is_target_pinned(&t_pin) {
                        menu_item(
                            "folder-unpin".into(),
                            Some("\u{E77A}"),
                            tr::unpin_start().into(),
                            Box::new(move |this, _, _| this.unpin_by_target(&t_pin)),
                        )
                    } else {
                        menu_item(
                            "folder-pin".into(),
                            Some("\u{E840}"),
                            tr::pin_start().into(),
                            Box::new(move |this, _, _| {
                                this.pin_app(name.clone(), t_pin.clone(), None);
                            }),
                        )
                    });
                }
                card = card.child(menu_item(
                    "folder-pin-all".into(),
                    Some("\u{F0E2}"),
                    tr::pin_folder_apps().into(),
                    Box::new(move |this, _, _| this.pin_folder_apps(&n_all)),
                ));
                if let Some(t_loc) = target {
                    card = card.child(menu_item(
                        "folder-loc".into(),
                        Some("\u{E838}"),
                        tr::location().into(),
                        Box::new(move |this, _, _| {
                            open_location(&t_loc);
                            this.hide_start();
                        }),
                    ));
                }
                pos
            }

            PopupMenu::Canvas { pos } => {
                // 添加动态磁贴紧凑四连按钮
                let live_row = div()
                    .px(px(10.0))
                    .pt(px(5.0))
                    .pb(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .children(
                        [
                            (tr::clock(), TileKind::Clock),
                            (tr::calendar(), TileKind::Calendar),
                            (tr::monitor_tile(), TileKind::System),
                            (tr::photos(), TileKind::Photos),
                        ]
                        .into_iter()
                        .map(|(lbl, kind)| {
                            div()
                                .id(SharedString::from(format!("add-live-{kind:?}")))
                                .flex_1()
                                .h(px(26.0))
                                .rounded(px(t.item_radius))
                                .bg(t.hover_fill)
                                .text_size(px(12.0))
                                .text_color(t.fg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.accent).text_color(rgba(0xFFFFFFFF)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.add_live_tile(kind);
                                    this.popup = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }))
                                .child(lbl)
                        }),
                    );

                card = card
                    .child(menu_item(
                        "cv-new-group".into(),
                        Some("\u{E710}"),
                        tr::create_group().into(),
                        Box::new(|this, _, _| {
                            let idx = this.cfg.groups.len() + 1;
                            this.cfg.groups.push(TileGroup::new(tr::numbered_group(&idx)));
                            this.save_config();
                        }),
                    ))
                    .child(menu_item(
                        "cv-add-url".into(),
                        Some("\u{E71B}"),
                        tr::add_url().into(),
                        Box::new(|this, window, cx| {
                            this.open_add_url_dialog(window, cx);
                        }),
                    ))
                    .child(separator())
                    .child(
                        div()
                            .px(px(10.0))
                            .pt(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .text_size(px(13.0))
                            .text_color(t.fg)
                            .child(fluent_icon("\u{E768}", 13.5, t.fg))
                            .child(tr::add_live()),
                    )
                    .child(live_row)
                    .child(separator())
                    .child(choice_item(
                        "cv-layout",
                        Some("\u{F0E2}"),
                        tr::icon_layout(),
                        [("Stacked", tr::stack()), ("Fill", tr::cover())]
                            .into_iter()
                            .map(|(value, lbl)| {
                                let active = if value == "Fill" {
                                    self.cfg.tile_content_layout == "Fill"
                                } else {
                                    self.cfg.tile_content_layout != "Fill"
                                };
                                let action: MenuAction = Box::new(move |this, _, _| {
                                    this.cfg.tile_content_layout = value.to_string();
                                    this.theme = ThemePalette::from_config(&this.cfg);
                                    this.icons.clear_all();
                                    this.save_config();
                                });
                                (lbl, active, action)
                            })
                            .collect(),
                    ))
                    .child(choice_item(
                        "cv-theme",
                        Some("\u{E706}"),
                        tr::theme(),
                        [("System", tr::system()), ("Light", tr::light()), ("Dark", tr::dark())]
                            .into_iter()
                            .map(|(value, lbl)| {
                                let active = match self.cfg.theme.as_str() {
                                    "Light" | "Dark" => self.cfg.theme == value,
                                    _ => value == "System",
                                };
                                let action: MenuAction = Box::new(move |this, _, cx| {
                                    this.cfg.theme = value.to_string();
                                    this.apply_theme_refresh(cx);
                                    this.save_config();
                                });
                                (lbl, active, action)
                            })
                            .collect(),
                    ))
                    .child(separator())
                    .child(menu_item(
                        "cv-refresh".into(),
                        Some("\u{E72C}"),
                        tr::refresh_apps().into(),
                        Box::new(|this, _, _| {
                            this.refresh_apps();
                        }),
                    ))
                    .child(menu_item(
                        "cv-cfg".into(),
                        Some("\u{E838}"),
                        tr::config_folder().into(),
                        Box::new(|this, _, _| {
                            let dir = ConfigStore::dir();
                            let _ = std::fs::create_dir_all(&dir);
                            if let Some(s) = dir.to_str() {
                                launch(s, None, false);
                            }
                            this.hide_start();
                        }),
                    ))
                    .child(separator())
                    .child(menu_item(
                        "cv-settings".into(),
                        Some("\u{E713}"),
                        tr::settings_menu().into(),
                        Box::new(|this, _, _| {
                            let _ = this.event_tx.try_send(SystemEvent::OpenSettings);
                        }),
                    ))
                    .child(menu_item(
                        "cv-exit".into(),
                        Some("\u{E7E8}"),
                        tr::quit().into(),
                        Box::new(|this, _, cx| {
                            this.save_config();
                            hook::stop_hooks();
                            cx.quit();
                        }),
                    ));
                pos
            }
        };

        // 由 anchored 按菜单实际尺寸做溢出处理：放不下时向左/向上翻转到鼠标另一侧，
        // 仍放不下则贴窗口边缘（留 8px 边距）
        Some(wrap_backdrop(
            div().absolute().inset_0().child(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .attach(Bounds::new(pos, size(px(0.0), px(0.0))), Anchor::BottomRight)
                    .snap_to_window_with_margin(px(8.0))
                    .child(card),
            ),
        ))
    }

    /// 渲染居中内联对话框（重命名 / 一站式磁贴启动设置 / 添加网址路径 / 删除确认）
    fn render_modal(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.modal.clone()?;
        let t = self.theme;
        let radius = if t.win11_round { 8.0 } else { 0.0 };
        let is_wide_form = matches!(
            modal,
            ModalDialog::TileLaunchSettings { .. } | ModalDialog::AddUrlOrPath
        );
        let is_delete_group = matches!(modal, ModalDialog::DeleteGroup { .. });

        let field_box = |input: Entity<SearchInput>, window: &Window, cx: &mut Context<Self>| {
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            let focus_inp = input.clone();
            div()
                .flex_1()
                .min_w(px(0.0))
                .h(px(32.0))
                .px(px(10.0))
                .rounded(px(t.item_radius))
                .bg(t.field_bg)
                .border_1()
                .border_color(if focused { t.accent } else { t.field_border })
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, window, cx| {
                        let handle = focus_inp.read(cx).focus_handle(cx);
                        window.focus(&handle, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(input)
        };

        let card_content: Div = match modal {
            ModalDialog::RenameTile { .. } => div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(div().text_size(px(15.0)).text_color(t.fg).child(tr::rename_tile()))
                .child(
                    div()
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded(px(t.item_radius))
                        .bg(t.field_bg)
                        .border_1()
                        .border_color(t.accent)
                        .flex()
                        .items_center()
                        .child(self.inline_input.clone()),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("modal-cancel")
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(t.item_radius))
                                .bg(t.hover_fill)
                                .text_size(px(13.0))
                                .text_color(t.fg)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = None;
                                    cx.notify();
                                }))
                                .child(tr::cancel()),
                        )
                        .child(
                            div()
                                .id("modal-ok")
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(t.item_radius))
                                .bg(t.accent)
                                .text_size(px(13.0))
                                .text_color(rgba(0xFFFFFFFF))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.commit_inline_edit(cx);
                                    cx.notify();
                                }))
                                .child(tr::ok()),
                        ),
                ),

            ModalDialog::TileLaunchSettings {
                group_idx,
                tile_idx,
                run_as_admin,
            } => {
                let tile_title = self
                    .cfg
                    .groups
                    .get(group_idx)
                    .and_then(|g| g.tiles.get(tile_idx))
                    .map(|tl| tl.display_title().to_owned())
                    .unwrap_or_else(|| tr::tile().to_string());
                let cur_icon_txt = self.form_icon_input.read(cx).text().trim().to_string();
                let cur_target_txt = self.form_target_input.read(cx).text().trim().to_string();
                let preview_src = if !cur_icon_txt.is_empty() {
                    Some(cur_icon_txt.as_str())
                } else if !cur_target_txt.is_empty() {
                    Some(cur_target_txt.as_str())
                } else {
                    None
                };
                let preview_px =
                    (48.0 * self.last_scale_factor.clamp(1.0, 4.0)).round().clamp(32.0, 192.0)
                        as i32;
                let preview_img =
                    preview_src.and_then(|p| self.icons.get_or_request(p, preview_px, true));
                let has_custom_icon = !cur_icon_txt.is_empty();

                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .text_color(t.fg)
                                    .child(tr::launch_title(&tile_title)),
                            ),
                    )
                    // 1. 目标路径 / 网址
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::target()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(field_box(self.form_target_input.clone(), window, cx))
                                    .child(
                                        div()
                                            .id("tls-pick-target")
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(t.item_radius))
                                            .bg(t.hover_fill)
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(t.fg)
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let tx = this.event_tx.clone();
                                                let cur = this
                                                    .form_target_input
                                                    .read(cx)
                                                    .text()
                                                    .trim()
                                                    .to_string();
                                                let init = Path::new(&cur)
                                                    .parent()
                                                    .filter(|p| p.is_dir())
                                                    .and_then(|p| p.to_str())
                                                    .map(str::to_string);
                                                pick_file_async(
                                                    tr::pick_target(),
                                                    tr::executables(),
                                                    "*.exe;*.lnk;*.bat;*.cmd;*.ps1;*.msc",
                                                    init,
                                                    move |path| {
                                                        let _ = tx.try_send(
                                                            SystemEvent::ModalFieldPicked {
                                                                field: ModalPickField::TileTarget,
                                                                path,
                                                            },
                                                        );
                                                    },
                                                );
                                            }))
                                            .child(tr::browse()),
                                    ),
                            ),
                    )
                    // 2. 启动参数
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::arguments()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(field_box(self.form_args_input.clone(), window, cx)),
                            ),
                    )
                    // 3. 工作目录
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::workdir()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(field_box(self.form_workdir_input.clone(), window, cx))
                                    .child(
                                        div()
                                            .id("tls-pick-workdir")
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(t.item_radius))
                                            .bg(t.hover_fill)
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(t.fg)
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let tx = this.event_tx.clone();
                                                let cur = this
                                                    .form_workdir_input
                                                    .read(cx)
                                                    .text()
                                                    .trim()
                                                    .to_string();
                                                let init = if !cur.is_empty()
                                                    && Path::new(&cur).is_dir()
                                                {
                                                    Some(cur)
                                                } else {
                                                    None
                                                };
                                                pick_folder_async(
                                                    tr::pick_workdir(),
                                                    init,
                                                    move |path| {
                                                        let _ = tx.try_send(
                                                            SystemEvent::ModalFieldPicked {
                                                                field: ModalPickField::TileWorkDir,
                                                                path,
                                                            },
                                                        );
                                                    },
                                                );
                                            }))
                                            .child(tr::browse()),
                                    ),
                            ),
                    )
                    // 4. 自定义图标
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::custom_icon()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .w(px(32.0))
                                            .h(px(32.0))
                                            .flex_shrink_0()
                                            .rounded(px(t.item_radius))
                                            .bg(t.field_bg)
                                            .border_1()
                                            .border_color(t.field_border)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(if let Some(ri) = preview_img {
                                                img(ImageSource::Render(ri))
                                                    .w(px(24.0))
                                                    .h(px(24.0))
                                                    .into_any_element()
                                            } else {
                                                fluent_icon("\u{E7C3}", 15.0, t.fg_muted)
                                                    .into_any_element()
                                            }),
                                    )
                                    .child(field_box(self.form_icon_input.clone(), window, cx))
                                    .child(
                                        div()
                                            .id("tls-pick-icon")
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(t.item_radius))
                                            .bg(t.hover_fill)
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(t.fg)
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, _| {
                                                let tx = this.event_tx.clone();
                                                pick_file_async(
                                                    tr::pick_icon(),
                                                    tr::icons(),
                                                    "*.png;*.ico;*.jpg;*.jpeg;*.webp;*.bmp;*.exe",
                                                    Some(pictures_dir()),
                                                    move |path| {
                                                        let _ = tx.try_send(
                                                            SystemEvent::ModalFieldPicked {
                                                                field: ModalPickField::TileIcon,
                                                                path,
                                                            },
                                                        );
                                                    },
                                                );
                                            }))
                                            .child(tr::choose()),
                                    )
                                    .when(has_custom_icon, |el| {
                                        el.child(
                                            div()
                                                .id("tls-clear-icon")
                                                .h(px(32.0))
                                                .px(px(8.0))
                                                .rounded(px(t.item_radius))
                                                .bg(t.hover_fill)
                                                .flex()
                                                .items_center()
                                                .text_size(px(12.0))
                                                .text_color(t.fg_muted)
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.form_icon_input
                                                        .update(cx, |inp, cx| inp.clear(cx));
                                                    cx.notify();
                                                }))
                                                .child(tr::clear()),
                                        )
                                    }),
                            ),
                    )
                    // 5. 始终以管理员身份运行开关
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(t.fg)
                                    .child(tr::always_admin()),
                            )
                            .child(
                                div()
                                    .id("tls-toggle-admin")
                                    .w(px(40.0))
                                    .h(px(22.0))
                                    .px(px(3.0))
                                    .rounded(px(11.0))
                                    .bg(if run_as_admin {
                                        t.accent
                                    } else {
                                        t.hover_fill
                                    })
                                    .border_1()
                                    .border_color(if run_as_admin {
                                        t.accent
                                    } else {
                                        t.field_border
                                    })
                                    .flex()
                                    .items_center()
                                    .when(run_as_admin, |el| el.justify_end())
                                    .when(!run_as_admin, |el| el.justify_start())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(ModalDialog::TileLaunchSettings {
                                            ref mut run_as_admin,
                                            ..
                                        }) = this.modal
                                        {
                                            *run_as_admin = !*run_as_admin;
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(px(14.0))
                                            .h(px(14.0))
                                            .rounded(px(7.0))
                                            .bg(if run_as_admin {
                                                rgba(0xFFFFFFFF)
                                            } else {
                                                t.fg_muted
                                            }),
                                    ),
                            ),
                    )
                    // 底部保存/取消按钮
                    .child(
                        div()
                            .pt(px(4.0))
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("tls-cancel")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(t.item_radius))
                                    .bg(t.hover_fill)
                                    .text_size(px(13.0))
                                    .text_color(t.fg)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.modal = None;
                                        cx.notify();
                                    }))
                                    .child(tr::cancel()),
                            )
                            .child(
                                div()
                                    .id("tls-save")
                                    .px(px(16.0))
                                    .py(px(6.0))
                                    .rounded(px(t.item_radius))
                                    .bg(t.accent)
                                    .text_size(px(13.0))
                                    .text_color(rgba(0xFFFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.commit_modal_form(cx);
                                        cx.notify();
                                    }))
                                    .child(tr::save()),
                            ),
                    )
            }

            ModalDialog::AddUrlOrPath => div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .text_color(t.fg)
                        .child(tr::add_tile()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.fg_muted)
                                .child(tr::url()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(field_box(self.form_target_input.clone(), window, cx))
                                .child(
                                    div()
                                        .id("add-url-browse")
                                        .h(px(32.0))
                                        .px(px(10.0))
                                        .rounded(px(t.item_radius))
                                        .bg(t.hover_fill)
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(t.fg)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, _| {
                                            let tx = this.event_tx.clone();
                                            pick_file_async(
                                                tr::pick_program(),
                                                tr::programs(),
                                                "*.exe;*.lnk;*.bat;*.cmd;*.ps1",
                                                None,
                                                move |path| {
                                                    let _ = tx.try_send(
                                                        SystemEvent::ModalFieldPicked {
                                                            field: ModalPickField::AddUrlTarget,
                                                            path,
                                                        },
                                                    );
                                                },
                                            );
                                        }))
                                        .child(tr::browse()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.fg_muted)
                                .child(tr::tile_name()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .child(field_box(self.form_args_input.clone(), window, cx)),
                        ),
                )
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("add-url-cancel")
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(t.item_radius))
                                .bg(t.hover_fill)
                                .text_size(px(13.0))
                                .text_color(t.fg)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = None;
                                    cx.notify();
                                }))
                                .child(tr::cancel()),
                        )
                        .child(
                            div()
                                .id("add-url-ok")
                                .px(px(16.0))
                                .py(px(6.0))
                                .rounded(px(t.item_radius))
                                .bg(t.accent)
                                .text_size(px(13.0))
                                .text_color(rgba(0xFFFFFFFF))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.commit_modal_form(cx);
                                    cx.notify();
                                }))
                                .child(tr::add()),
                        ),
                ),
            ModalDialog::DeleteGroup { group_idx, fate } => {
                let Some(group) = self.cfg.groups.get(group_idx) else {
                    return None;
                };
                let gname = group_display_name(group);
                let count = group.tiles.len();
                let danger = rgba(0xC42B1CFF);
                let has_others = self.cfg.groups.len() > 1;
                let moving = matches!(fate, TileFate::MoveTo(_));

                // 单选卡片：圆形单选点 + 标题 + 说明，选中时强调色描边
                let radio_dot = move |selected: bool, accent: gpui::Rgba| {
                    div()
                        .flex_shrink_0()
                        .size(px(16.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { accent } else { t.field_border })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |el| {
                            el.child(div().size(px(8.0)).rounded_full().bg(accent))
                        })
                };
                let option_card = |id: &'static str,
                                   selected: bool,
                                   accent: gpui::Rgba,
                                   title: String,
                                   desc: String,
                                   next: TileFate| {
                    div()
                        .id(id)
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(t.item_radius + 2.0))
                        .border_1()
                        .border_color(if selected { accent } else { t.menu_border })
                        .bg(if selected { t.hover_fill } else { rgba(0x00000000) })
                        .flex()
                        .items_start()
                        .gap(px(10.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.hover_fill))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.modal = Some(ModalDialog::DeleteGroup { group_idx, fate: next });
                            cx.notify();
                        }))
                        .child(div().mt(px(1.0)).child(radio_dot(selected, accent)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(div().text_size(px(13.0)).text_color(t.fg).child(title))
                                .child(div().text_size(px(11.5)).text_color(t.fg_muted).child(desc)),
                        )
                };

                // 「移至其他分组」下方的目标分组列表（仅在选中该项时展开）
                // 同名分组（如多个「新分组」）靠其中前几个磁贴的名称区分
                let tile_preview = |g: &TileGroup| -> String {
                    let mut tiles: Vec<&Tile> = g.tiles.iter().collect();
                    tiles.sort_by_key(|t| (t.row.unwrap_or(i32::MAX), t.col.unwrap_or(i32::MAX)));
                    let names: Vec<&str> = tiles
                        .iter()
                        .map(|t| t.display_title().trim())
                        .filter(|s| !s.is_empty())
                        .take(3)
                        .collect();
                    if names.is_empty() {
                        tr::empty_group().to_string()
                    } else if g.tiles.len() > names.len() {
                        format!("{}…", names.join("、"))
                    } else {
                        names.join("、")
                    }
                };
                let target_list = moving.then(|| {
                    let mut list = div().flex().flex_col().gap(px(2.0)).p(px(4.0));
                    for (i, g) in self.cfg.groups.iter().enumerate() {
                        if i == group_idx {
                            continue;
                        }
                        let selected = fate == TileFate::MoveTo(i);
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("del-grp-target-{i}")))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(t.item_radius))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .when(selected, |el| el.bg(t.hover_fill))
                                .hover(move |s| s.bg(t.menu_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.modal = Some(ModalDialog::DeleteGroup {
                                        group_idx,
                                        fate: TileFate::MoveTo(i),
                                    });
                                    cx.notify();
                                }))
                                .child(radio_dot(selected, t.accent))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .text_size(px(13.0))
                                                        .text_color(t.fg)
                                                        .child(group_display_name(g)),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(11.5))
                                                        .text_color(t.fg_muted)
                                                        .child(tr::tile_count(&g.tiles.len())),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.5))
                                                .text_color(t.fg_muted)
                                                .child(tile_preview(g)),
                                        ),
                                ),
                        );
                    }
                    div()
                        .id("del-grp-target-list")
                        .ml(px(26.0))
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .rounded(px(t.item_radius + 2.0))
                        .border_1()
                        .border_color(t.menu_border)
                        .child(list)
                });

                let keep_card = if has_others {
                    let next = if moving { fate } else { self.default_tile_fate(group_idx) };
                    option_card(
                        "del-grp-move",
                        moving,
                        t.accent,
                        tr::move_to().to_string(),
                        tr::move_help(&count),
                        next,
                    )
                } else {
                    option_card(
                        "del-grp-keep",
                        fate == TileFate::KeepUnnamed,
                        t.accent,
                        tr::keep().to_string(),
                        tr::keep_help().to_string(),
                        TileFate::KeepUnnamed,
                    )
                };
                let delete_card = option_card(
                    "del-grp-delete",
                    fate == TileFate::Delete,
                    danger,
                    tr::delete_tiles(&count),
                    tr::delete_help().to_string(),
                    TileFate::Delete,
                );

                let confirm_label = match fate {
                    TileFate::MoveTo(i) => tr::move_confirm(
                        self.cfg.groups.get(i).map(group_display_name).unwrap_or_default(),
                    ),
                    TileFate::KeepUnnamed => tr::delete_group().to_string(),
                    TileFate::Delete => tr::delete_all().to_string(),
                };
                let confirm_bg = if fate == TileFate::Delete { danger } else { t.accent };

                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    // 标题区：删除图标 + 标题 + 说明
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(36.0))
                                    .rounded_full()
                                    .bg(rgba(0xC42B1C22))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(fluent_icon("\u{E74D}", 16.0, danger)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .text_color(t.fg)
                                            .child(tr::delete_question(&gname)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(t.fg_muted)
                                            .child(tr::undo_help(count)),
                                    ),
                            ),
                    )
                    // 磁贴去向选择
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.fg_muted)
                                    .child(tr::tile_action()),
                            )
                            .child(keep_card)
                            .when_some(target_list, |el, list| el.child(list))
                            .child(delete_card),
                    )
                    // 底部操作按钮
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("del-grp-cancel")
                                    .px(px(16.0))
                                    .py(px(7.0))
                                    .rounded(px(t.item_radius))
                                    .bg(t.hover_fill)
                                    .text_size(px(13.0))
                                    .text_color(t.fg)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.modal = None;
                                        cx.notify();
                                    }))
                                    .child(tr::cancel()),
                            )
                            .child(
                                div()
                                    .id("del-grp-confirm")
                                    .max_w(px(240.0))
                                    .px(px(16.0))
                                    .py(px(7.0))
                                    .rounded(px(t.item_radius))
                                    .bg(confirm_bg)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(13.0))
                                    .text_color(rgba(0xFFFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.modal = None;
                                        this.delete_group(group_idx, fate);
                                        cx.notify();
                                    }))
                                    .child(confirm_label),
                            ),
                    )
            }
            ModalDialog::DeleteShortcut { name, target } => {
                let target_del = target.clone();
                let name_del = name.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .text_color(t.fg)
                            .child(tr::link_question(&name)),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.fg_muted)
                            .child(tr::link_help()),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("del-lnk-cancel")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(t.item_radius))
                                    .bg(t.hover_fill)
                                    .text_size(px(13.0))
                                    .text_color(t.fg)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.modal = None;
                                        cx.notify();
                                    }))
                                    .child(tr::cancel()),
                            )
                            .child(
                                div()
                                    .id("del-lnk-ok")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(t.item_radius))
                                    .bg(rgba(0xC42B1CFF))
                                    .text_size(px(13.0))
                                    .text_color(rgba(0xFFFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.modal = None;
                                        // 已固定的应用删除前再同步一次备份，保证磁贴之后仍能打开
                                        if this.is_target_pinned(&target_del) {
                                            let _ = persist_target(target_del.clone());
                                        }
                                        if move_to_recycle_bin(&target_del) {
                                            this.refresh_catalog();
                                            this.set_toast(tr::recycled(&name_del));
                                        } else {
                                            this.set_toast(tr::recycle_failed());
                                        }
                                        cx.notify();
                                    }))
                                    .child(tr::recycle()),
                            ),
                    )
            }
        };

        Some(
            div()
                .id("modal-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x00000055))
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.modal = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("modal-card")
                        .w(px(if is_wide_form {
                            460.0
                        } else if is_delete_group {
                            400.0
                        } else {
                            340.0
                        }))
                        .p(px(18.0))
                        .rounded(px(radius))
                        .bg(t.menu_bg)
                        .border_1()
                        .border_color(t.menu_border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(card_content),
                )
                .into_any_element(),
        )
    }

    /// 渲染八方向透明边缘/角落拖拽缩放热区
    fn render_resize_handles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let edge_t = 5.0;
        let corner_s = 10.0;
        let mut handles: Vec<AnyElement> = Vec::with_capacity(8);

        let make_handle = |id: &'static str, dir: ResizeDir, cursor: CursorStyle| {
            div()
                .id(id)
                .absolute()
                .cursor(cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.begin_resize(dir);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
        };

        handles.push(
            make_handle("rsz-top", ResizeDir::Top, CursorStyle::ResizeUpDown)
                .top_0()
                .left(px(corner_s))
                .right(px(corner_s))
                .h(px(edge_t))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-bottom", ResizeDir::Bottom, CursorStyle::ResizeUpDown)
                .bottom_0()
                .left(px(corner_s))
                .right(px(corner_s))
                .h(px(edge_t))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-left", ResizeDir::Left, CursorStyle::ResizeLeftRight)
                .left_0()
                .top(px(corner_s))
                .bottom(px(corner_s))
                .w(px(edge_t))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-right", ResizeDir::Right, CursorStyle::ResizeLeftRight)
                .right_0()
                .top(px(corner_s))
                .bottom(px(corner_s))
                .w(px(edge_t))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-tl", ResizeDir::TopLeft, CursorStyle::ResizeUpLeftDownRight)
                .top_0()
                .left_0()
                .w(px(corner_s))
                .h(px(corner_s))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-tr", ResizeDir::TopRight, CursorStyle::ResizeUpRightDownLeft)
                .top_0()
                .right_0()
                .w(px(corner_s))
                .h(px(corner_s))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-bl", ResizeDir::BottomLeft, CursorStyle::ResizeUpRightDownLeft)
                .bottom_0()
                .left_0()
                .w(px(corner_s))
                .h(px(corner_s))
                .into_any_element(),
        );
        handles.push(
            make_handle("rsz-br", ResizeDir::BottomRight, CursorStyle::ResizeUpLeftDownRight)
                .bottom_0()
                .right_0()
                .w(px(corner_s))
                .h(px(corner_s))
                .into_any_element(),
        );
        handles
    }
}

impl Focusable for StartView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((_, scale, _, frames)) = &mut self.reveal_pending {
            if (window.scale_factor() as f64 - *scale).abs() < 0.01 {
                *frames = frames.saturating_add(1);
            }
        }
        let size = window.viewport_size();
        self.last_window_width = layout_window_width(
            self.last_window_width,
            size.width.into(),
            self.pending_win_op.as_ref(),
        );
        let sf = window.scale_factor();
        if (sf - self.last_scale_factor).abs() > 0.01 {
            self.last_scale_factor = sf;
            window.invalidate_character_coordinates();
        }
        let t = self.theme;
        let radius = if t.win11_round { 8.0 } else { 0.0 };

        let toast_el = self.toast.as_ref().map(|toast| {
            let has_undo = toast.undo_groups.is_some();
            div()
                .id("toast-bar")
                .absolute()
                .bottom(px(14.0))
                .right(px(18.0))
                .occlude()
                .px(px(14.0))
                .py(px(8.0))
                .rounded(px(if t.win11_round { 8.0 } else { 2.0 }))
                .bg(t.menu_bg)
                .border_1()
                .border_color(t.menu_border)
                .shadow_lg()
                .flex()
                .items_center()
                .gap(px(12.0))
                .text_size(px(12.5))
                .text_color(t.fg)
                .child(toast.message.clone())
                .when(has_undo, |el| {
                    el.child(
                        div()
                            .id("toast-undo-btn")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(t.accent)
                            .text_size(px(12.0))
                            .text_color(rgba(0xFFFFFFFF))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.perform_undo();
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .child(tr::undo()),
                    )
                })
                .child(
                    div()
                        .id("toast-close-btn")
                        .px(px(4.0))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(fluent_icon("\u{E711}", 10.0, t.fg_muted)),
                )
        });

        div()
            .id("tile-start-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up_left))
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(radius))
            .bg(t.window_bg)
            .border_1()
            .border_color(t.window_border)
            .font_family(UI_FONT)
            .text_color(t.fg)
            // 底层背景图片层（铺在内容下方）
            .when_some(self.render_background_image(), |el, bg_img| el.child(bg_img))
            // 主三栏内容
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_row()
                    .child(self.render_rail(cx))
                    .when(!self.cfg.app_list_collapsed, |el| {
                        el.child(self.render_app_list(window, cx))
                    })
                    .child(self.render_tiles_canvas(cx)),
            )
            // 浮层：拖拽跟随幽灵、右键/电源菜单、居中内联弹窗、撤销提示条、边缘拖拽热区
            .when_some(self.render_drag_ghost(), |el, ghost| el.child(ghost))
            .when_some(self.render_popup(cx), |el, pop| el.child(pop))
            .when_some(self.render_modal(window, cx), |el, dlg| el.child(dlg))
            .when_some(toast_el, |el, t_el| el.child(t_el))
            .children(self.render_resize_handles(cx))
    }
}

/// 根据起始矩形与当前鼠标屏幕物理坐标计算实时缩放后的窗口物理矩形
fn compute_drag_resize_rect(sess: ResizeSession, cur: (i32, i32)) -> Rect32 {
    let dx = cur.0 - sess.start_cursor.0;
    let dy = cur.1 - sess.start_cursor.1;
    let scale = sess.anchor.monitor.scale.max(0.5);
    let min_w = (MIN_WIN_WIDTH * scale).round() as i32;
    let min_h = (MIN_WIN_HEIGHT * scale).round() as i32;
    let work = sess.anchor.monitor.work;

    let mut l = sess.start_rect.l;
    let mut t = sess.start_rect.t;
    let mut r = sess.start_rect.r;
    let mut b = sess.start_rect.b;

    match sess.dir {
        ResizeDir::Left | ResizeDir::TopLeft | ResizeDir::BottomLeft => {
            l = (sess.start_rect.l + dx).clamp(work.l, sess.start_rect.r - min_w);
        }
        ResizeDir::Right | ResizeDir::TopRight | ResizeDir::BottomRight => {
            r = (sess.start_rect.r + dx).clamp(sess.start_rect.l + min_w, work.r);
        }
        _ => {}
    }
    match sess.dir {
        ResizeDir::Top | ResizeDir::TopLeft | ResizeDir::TopRight => {
            t = (sess.start_rect.t + dy).clamp(work.t, sess.start_rect.b - min_h);
        }
        ResizeDir::Bottom | ResizeDir::BottomLeft | ResizeDir::BottomRight => {
            b = (sess.start_rect.b + dy).clamp(sess.start_rect.t + min_h, work.b);
        }
        _ => {}
    }
    Rect32::new(l, t, r, b)
}

/// 从外部拖入或 `--pin` 路径推导合适的磁贴标题
fn display_name_for_path(p: &Path) -> String {
    if p.is_dir() {
        p.file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| p.to_string_lossy().trim_end_matches('\\').to_string())
    } else {
        p.file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| p.to_string_lossy().into_owned())
    }
}

fn short_folder_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.to_string())
}

/// 从网址或本地路径智能推导磁贴显示标题（对齐 C# `GuessTitle`）
fn guess_title_from_target(target: &str) -> String {
    let s = target.trim();
    if let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    {
        let host = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or(s)
            .trim_start_matches("www.");
        if !host.is_empty() {
            return host.to_string();
        }
    }
    display_name_for_path(Path::new(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_switch_ignores_activation_and_transient_null() {
        let own = std::process::id();
        let other = own + 1;
        let mut previous = None;
        for pid in [Some(other), Some(other), Some(own), None, Some(own), None] {
            assert!(!switched_to_other_app(&mut previous, pid));
        }
        assert!(switched_to_other_app(&mut previous, Some(other)));
        assert!(!switched_to_other_app(&mut previous, Some(other)));
    }

    #[test]
    fn foreground_switch_works_even_if_start_was_denied_focus() {
        let mut previous = None;
        let other = std::process::id() + 1;
        assert!(!switched_to_other_app(&mut previous, Some(other)));
        assert!(switched_to_other_app(&mut previous, Some(other + 1)));
    }

    #[test]
    fn app_list_toggle_keeps_board_width_until_resize() {
        let collapsed = 1100.0;
        let list = AppConfig::DEFAULT_APP_LIST_WIDTH as f32;
        let expanded = collapsed + list;
        for (old, target, list_width) in [
            (collapsed, expanded, list),
            (expanded, collapsed, 0.0),
        ] {
            let resize = PendingWinOp::Resize {
                hwnd: HWND::default(),
                rect: Rect32::new(0, 0, target as i32, 700),
                scale: 1.0,
                win11_round: false,
            };
            let mut width = target;
            for _ in 0..3 {
                width = layout_window_width(width, old, Some(&resize));
                assert_eq!(width - list_width, collapsed);
            }
            // 操作完成后仍须服从实际窗口尺寸，例如工作区限制或用户手动缩放。
            assert_eq!(layout_window_width(width, target - 20.0, None), target - 20.0);
        }
    }

    #[test]
    fn test_guess_title_from_target_and_env_expand() {
        assert_eq!(
            guess_title_from_target("https://www.github.com/GitNewIt/TileStart"),
            "github.com"
        );
        assert_eq!(guess_title_from_target(r"C:\Tools\MyApp.exe"), "MyApp");
        let expanded = crate::win32::shell::expand_env_vars("%SystemRoot%\\notepad.exe");
        assert!(!expanded.contains("%SystemRoot%"));
        assert!(expanded.to_ascii_lowercase().ends_with("notepad.exe"));
    }
}
