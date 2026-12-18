//! 原生支持 Windows 中文 IME、光标、选区与剪贴板的 GPUI 搜索输入框组件
//!
//! 遵循 GPUI 0.3 `EntityInputHandler` + `ElementInputHandler` 规范，
//! 支持直接打字、中文拼音输入法组合（带下划线预览）、鼠标定位与拖拽选区、
//! Backspace/Delete/Home/End/Ctrl+A/C/V/X、上下方向键切换结果、回车启动与 Esc 清空。

use crate::i18n as tr;
use crate::ui::theme::ThemePalette;
use crate::win32::shell::is_lbutton_down;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, Hsla, InteractiveElement, IntoElement, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Pixels,
    Point, Render, ShapedLine, SharedString, Style, Styled, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, point, px, relative, rgba, size,
};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    search_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
        MoveUp,
        MoveDown,
        Cancel,
    ]
);

/// 在应用启动时绑定搜索框快捷键
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("SearchInput")),
        KeyBinding::new("delete", Delete, Some("SearchInput")),
        KeyBinding::new("left", Left, Some("SearchInput")),
        KeyBinding::new("right", Right, Some("SearchInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("SearchInput")),
        KeyBinding::new("shift-right", SelectRight, Some("SearchInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("SearchInput")),
        KeyBinding::new("ctrl-v", Paste, Some("SearchInput")),
        KeyBinding::new("ctrl-c", Copy, Some("SearchInput")),
        KeyBinding::new("ctrl-x", Cut, Some("SearchInput")),
        KeyBinding::new("home", Home, Some("SearchInput")),
        KeyBinding::new("end", End, Some("SearchInput")),
        KeyBinding::new("enter", Submit, Some("SearchInput")),
        KeyBinding::new("up", MoveUp, Some("SearchInput")),
        KeyBinding::new("down", MoveDown, Some("SearchInput")),
        KeyBinding::new("escape", Cancel, Some("SearchInput")),
    ]);
}

/// 搜索框发往父视图的事件
#[derive(Debug, Clone)]
pub enum SearchInputEvent {
    Changed(String),
    Submit,
    MoveUp,
    MoveDown,
    Cancel,
}

pub struct SearchInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: fn() -> &'static str,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// 单行长文本水平滚动偏移（非负，确保光标与选区活动端始终处于可视区内）
    scroll_offset_x: Pixels,
    is_selecting: bool,
    /// 光标当前是否处于可见半周期（标准 530ms 闪烁）
    cursor_visible: bool,
    /// 最近一次输入或移动光标时间（操作期间光标保持常亮）
    last_activity: Instant,
    /// 与 StartView 共享的窗口可见标志（窗口隐藏时暂停闪烁重绘以节省资源）
    blink_active: Arc<AtomicBool>,
    fg: Hsla,
    placeholder_color: Hsla,
    accent: Hsla,
}

impl EventEmitter<SearchInputEvent> for SearchInput {}

impl SearchInput {
    pub fn new(theme: ThemePalette, blink_active: Arc<AtomicBool>, cx: &mut Context<Self>) -> Self {
        Self::with_placeholder(tr::search, theme, blink_active, cx)
    }

    /// 创建可自定义占位符的通用单行输入框（支持中文 IME、光标闪烁、选区与剪贴板）
    pub fn with_placeholder(
        placeholder: fn() -> &'static str,
        theme: ThemePalette,
        blink_active: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 530ms 标准光标闪烁协程（仅在窗口可见且用户停顿超过一个周期时翻转）
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(530))
                    .await;
                let res = this.update(cx, |inp, cx| {
                    if !inp.blink_active.load(Ordering::Relaxed) {
                        return;
                    }
                    if inp.last_activity.elapsed() >= Duration::from_millis(500) {
                        inp.cursor_visible = !inp.cursor_visible;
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
            focus_handle: cx.focus_handle(),
            content: "".into(),
            placeholder,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_offset_x: px(0.0),
            is_selecting: false,
            cursor_visible: true,
            last_activity: Instant::now(),
            blink_active,
            fg: theme.fg.into(),
            placeholder_color: theme.fg_muted.into(),
            accent: theme.accent.into(),
        }
    }

    /// 以编程方式填充内容（如就地重命名分组、编辑磁贴标题/参数），可选全选文本
    pub fn set_text(&mut self, text: impl Into<String>, select_all: bool, cx: &mut Context<Self>) {
        let s = text.into();
        let len = s.len();
        self.content = s.into();
        self.selected_range = if select_all { 0..len } else { len..len };
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_offset_x = px(0.0);
        self.is_selecting = false;
        self.reset_cursor_blink();
        cx.notify();
    }

    /// 更新占位提示语
    #[allow(dead_code)]
    pub fn set_placeholder(&mut self, placeholder: fn() -> &'static str, cx: &mut Context<Self>) {
        self.placeholder = placeholder;
        cx.notify();
    }

    /// 打字、移动光标或点击时重置光标为常亮状态
    pub fn reset_cursor_blink(&mut self) {
        self.cursor_visible = true;
        self.last_activity = Instant::now();
    }

    pub fn update_theme(&mut self, theme: ThemePalette) {
        self.fg = theme.fg.into();
        self.placeholder_color = theme.fg_muted.into();
        self.accent = theme.accent.into();
    }

    #[allow(dead_code)]
    pub fn text(&self) -> &str {
        self.content.as_ref()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.content.is_empty() && self.marked_range.is_none() {
            return;
        }
        self.content = "".into();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_offset_x = px(0.0);
        self.is_selecting = false;
        self.reset_cursor_blink();
        cx.emit(SearchInputEvent::Changed(String::new()));
        cx.notify();
    }

    fn emit_changed(&self, cx: &mut Context<Self>) {
        // 仅使用已上屏确认的文本进行搜索（排除尚未上屏的 IME 拼音组合串）
        let committed = if let Some(ref m) = self.marked_range {
            let s = m.start.min(self.content.len());
            let e = m.end.min(self.content.len());
            format!("{}{}", &self.content[..s], &self.content[e..])
        } else {
            self.content.to_string()
        };
        cx.emit(SearchInputEvent::Changed(committed));
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace(['\r', '\n'], " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SearchInputEvent::Submit);
    }

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SearchInputEvent::MoveUp);
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SearchInputEvent::MoveDown);
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if !self.content.is_empty() {
            self.clear(cx);
        } else {
            cx.emit(SearchInputEvent::Cancel);
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        cx.stop_propagation();
        if event.click_count >= 2 && !self.content.is_empty() {
            // 双击/三击快捷全选整行文本，便于直接替换路径或搜索词
            self.is_selecting = false;
            self.selected_range = 0..self.content.len();
            self.selection_reversed = false;
            self.reset_cursor_blink();
            window.notify_text_selection_changed(&self.focus_handle);
            window.invalidate_character_coordinates();
            cx.notify();
            return;
        }
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn on_window_mouse_down_capture(
        &mut self,
        event: &MouseDownEvent,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        // 外扩 10px 容忍父容器 field_box 的左右内边距，真正点到输入框外才失焦
        let expanded = Bounds::from_corners(
            point(bounds.left() - px(10.0), bounds.top() - px(6.0)),
            point(bounds.right() + px(10.0), bounds.bottom() + px(6.0)),
        );
        if !expanded.contains(&event.position) {
            self.is_selecting = false;
            window.blur(cx);
            cx.notify();
        }
    }

    fn on_window_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left && self.is_selecting {
            self.is_selecting = false;
            cx.notify();
        }
    }

    fn on_window_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting {
            return;
        }
        // 如果鼠标在窗口外部松开左键，回移时第一时间锁定现有选区，绝不覆盖扫黑结果
        if event.pressed_button != Some(MouseButton::Left) || !is_lbutton_down() {
            self.is_selecting = false;
            cx.notify();
            return;
        }
        let target_idx = self.index_for_mouse_position(event.position);
        self.select_to(target_idx, window, cx);
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        self.reset_cursor_blink();
        window.notify_text_selection_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        if self.selection_reversed {
            self.selected_range.start = clamped;
        } else {
            self.selected_range.end = clamped;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.reset_cursor_blink();
        window.notify_text_selection_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return self.content.len();
        };
        // 结合水平滚动偏移换算文字局部 X；拖出左/右边缘时自动向两端加速扩展选区
        let local_x = if position.x < bounds.left() {
            let over = bounds.left() - position.x;
            (self.scroll_offset_x - over.max(px(10.0))).max(px(0.0))
        } else if position.x > bounds.right() {
            let over = position.x - bounds.right();
            self.scroll_offset_x + bounds.size.width + over.max(px(10.0))
        } else {
            (position.x - bounds.left()) + self.scroll_offset_x
        };
        if local_x <= px(0.0) {
            return 0;
        }
        if local_x >= line.width {
            return self.content.len();
        }
        line.closest_index_for_x(local_x)
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for SearchInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.reset_cursor_blink();
        window.notify_text_input_changed(&self.focus_handle);
        self.emit_changed(cx);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let start = range.start.min(self.content.len());
        let end = range.end.min(self.content.len());
        let mut next = String::with_capacity(self.content.len() + new_text.len());
        next.push_str(&self.content[..start]);
        next.push_str(new_text);
        next.push_str(&self.content[end..]);

        self.content = next.into();
        let caret = start + new_text.len();
        self.selected_range = caret..caret;
        self.selection_reversed = false;
        self.marked_range = None;
        self.reset_cursor_blink();

        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        self.emit_changed(cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let start = range.start.min(self.content.len());
        let end = range.end.min(self.content.len());
        let mut next = String::with_capacity(self.content.len() + new_text.len());
        next.push_str(&self.content[..start]);
        next.push_str(new_text);
        next.push_str(&self.content[end..]);

        self.content = next.into();
        self.marked_range = if new_text.is_empty() {
            None
        } else {
            Some(start..start + new_text.len())
        };

        let insert_start_utf16 = self.offset_to_utf16(start);
        let inserted_len_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|sel| {
                self.range_from_utf16(
                    &(insert_start_utf16 + sel.start.min(inserted_len_utf16)
                        ..insert_start_utf16 + sel.end.min(inserted_len_utf16)),
                )
            })
            .unwrap_or(start + new_text.len()..start + new_text.len());
        self.selection_reversed = false;
        self.reset_cursor_blink();

        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        // 注意：拼音组合阶段不触发 emit_changed，待真正选词上屏（replace_text_in_range）后再搜索
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // 计算逻辑横坐标：无论输入框为空还是刚组合完尚未重排，都必须返回有效坐标，
        // 避免 Windows IME 拿不到光标矩形而退回窗口右下角外显示候选框。
        let (x_start, x_end) = if self.content.is_empty() {
            (px(0.0), px(1.0))
        } else if let Some(last_layout) = self.last_layout.as_ref() {
            let range = self.range_from_utf16(&range_utf16);
            if last_layout.text == self.content {
                (
                    last_layout.x_for_index(range.start.min(self.content.len())),
                    last_layout.x_for_index(range.end.min(self.content.len())),
                )
            } else {
                // 尚未完成下一帧重排时，先用已有排布宽度作为近似锚点，随后下一帧由 invalidate_character_coordinates 精修
                let approx = last_layout.width.min(bounds.size.width);
                (approx, approx + px(1.0))
            }
        } else {
            (px(0.0), px(1.0))
        };

        // gpui_platform_windows 使用 origin.y + height/2 作为候选窗 Y 坐标；
        // 这里落到输入框下沿下方 6px，确保候选窗紧贴搜索栏底部、不遮挡正在输入的拼音。
        let y_top = bounds.bottom() + px(4.0);
        let y_bottom = bounds.bottom() + px(10.0);
        let vis_start = (x_start - self.scroll_offset_x).clamp(px(0.0), bounds.size.width);
        let vis_end = (x_end - self.scroll_offset_x)
            .clamp(vis_start + px(1.0), bounds.size.width + px(1.0));
        Some(Bounds::from_corners(
            point(bounds.left() + vis_start, y_top),
            point(bounds.left() + vis_end, y_bottom),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        pt: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&pt)?;
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.content {
            return None;
        }
        let utf8_idx = last_layout.closest_index_for_x(line_point.x + self.scroll_offset_x);
        Some(self.offset_to_utf16(utf8_idx))
    }
}

struct SearchTextElement {
    input: Entity<SearchInput>,
}

struct SearchTextPrepaint {
    line: Option<ShapedLine>,
    scroll_offset_x: Pixels,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for SearchTextElement {
    type RequestLayoutState = ();
    type PrepaintState = SearchTextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = px(21.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor_idx = input.cursor_offset();
        let style = window.text_style();
        let font_size = px(13.5);

        let (display_text, color) = if content.is_empty() {
            (SharedString::from((input.placeholder)()), input.placeholder_color)
        } else {
            (content.clone(), input.fg)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = if let Some(marked) = input.marked_range.as_ref() {
            let ms = marked.start.min(display_text.len());
            let me = marked.end.min(display_text.len());
            vec![
                TextRun { len: ms, ..run.clone() },
                TextRun {
                    len: me.saturating_sub(ms),
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len().saturating_sub(me),
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let caret_x = if content.is_empty() {
            px(0.0)
        } else {
            line.x_for_index(cursor_idx.min(content.len()))
        };

        // 根据光标/选区活动端位置自动计算水平滚动偏移，长路径始终跟手可见
        let view_w = bounds.size.width.max(px(1.0));
        let scroll_x = if content.is_empty() || line.width <= view_w {
            px(0.0)
        } else {
            let max_scroll = (line.width - view_w + px(8.0)).max(px(0.0));
            let mut sx = input.scroll_offset_x.clamp(px(0.0), max_scroll);
            let pad = px(6.0);
            if caret_x < sx + pad {
                sx = (caret_x - pad).max(px(0.0));
            } else if caret_x > sx + view_w - pad {
                sx = (caret_x - view_w + pad).min(max_scroll);
            }
            sx
        };

        let is_focused = input.focus_handle.is_focused(window);
        let text_left = bounds.left() - scroll_x;
        let (selection, cursor) = if selected_range.is_empty() || content.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(text_left + caret_x, bounds.top() + px(2.0)),
                        size(
                            px(1.5),
                            (bounds.bottom() - bounds.top() - px(4.0)).max(px(12.0)),
                        ),
                    ),
                    input.accent,
                )),
            )
        } else {
            let sx = line.x_for_index(selected_range.start.min(content.len()));
            let ex = line.x_for_index(selected_range.end.min(content.len()));
            (
                Some(fill(
                    Bounds::from_corners(
                        point(text_left + sx, bounds.top() + px(1.0)),
                        point(text_left + ex, bounds.bottom() - px(1.0)),
                    ),
                    if is_focused {
                        rgba(0x0078D744)
                    } else {
                        rgba(0x8888882E)
                    },
                )),
                None,
            )
        };

        SearchTextPrepaint {
            line: Some(line),
            scroll_offset_x: scroll_x,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, cursor_visible) = {
            let inp = self.input.read(cx);
            (inp.focus_handle.clone(), inp.cursor_visible)
        };
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        // 始终注册轻量全窗口级鼠标监听：
        // - Capture 阶段捕获点击外部区域自动失焦（不被弹窗卡片 stop_propagation 拦截，且随后若点中另一输入框会正常聚焦）
        // - Bubble 阶段持续追踪拖选与松手（移出输入框绝不丢选区）
        let input_down = self.input.clone();
        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                input_down.update(cx, |inp, cx| {
                    inp.on_window_mouse_down_capture(ev, bounds, window, cx)
                });
            }
        });
        let input_move = self.input.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                input_move.update(cx, |inp, cx| inp.on_window_mouse_move(ev, window, cx));
            }
        });
        let input_up = self.input.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                input_up.update(cx, |inp, cx| inp.on_window_mouse_up(ev, window, cx));
            }
        });

        let scroll_x = prepaint.scroll_offset_x;
        let line_origin = point(bounds.origin.x - scroll_x, bounds.origin.y);

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(sel) = prepaint.selection.take() {
                window.paint_quad(sel);
            }
            if let Some(line) = prepaint.line.take() {
                let _ = line.paint(
                    line_origin,
                    px(21.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                if focus_handle.is_focused(window) && cursor_visible {
                    if let Some(cursor) = prepaint.cursor.take() {
                        window.paint_quad(cursor);
                    }
                }
                self.input.update(cx, |input, _| {
                    input.last_layout = if input.content.is_empty() {
                        None
                    } else {
                        Some(line)
                    };
                    input.last_bounds = Some(bounds);
                    input.scroll_offset_x = scroll_x;
                });
            }
        });
    }
}

impl Focusable for SearchInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SearchInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .key_context("SearchInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::move_up))
            .on_action(cx.listener(Self::move_down))
            .on_action(cx.listener(Self::cancel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(SearchTextElement {
                input: cx.entity().clone(),
            })
    }
}
