//! 磁贴 / 应用列表 / 分组实时拖拽状态机与排布算法
//!
//! 1:1 移植自 C# 版 `StartWindow.xaml.cs` 拖拽引擎：
//! 1. **磁贴拖拽**（现有磁贴 or 应用列表拖入新磁贴）：
//!    - 拖动开始时冻结全部磁贴与分组坐标，保留完整 `rollback_groups` 快照供 Esc 取消回滚
//!    - 0.6 格迟滞防抖，消除两格边界手抖跳动
//!    - 同行排满时按磁贴宽度步进对齐（`row_step_col`），行内有空位时按 1 格自由定位
//!    - 压到同尺寸磁贴自动吸附交换位或紧邻位（`snap_against_tiles`），跨行实时触发 `swap_target` 让位
//!    - 拖到分组第一行右缘外停留 400ms 自动扩宽到 8 格（4 个中磁贴宽），回到 6 格内自动收回
//!    - 拖到分组外空白区停留 350ms（或松手时立即）在鼠标所在栏和行实时新建临时分组，拖回原组自动清理
//!    - 从应用列表拖入已固定应用时仅展示「已固定」角标幽灵，不重复固定
//! 2. **分组拖拽**（按住分组标题拖拽整组）：
//!    - 完整冻结同栏分组稳定区间，同栏双向过中线 + 8px 迟滞，跨栏过中线换位（`snap_cross_column_y`）
//!    - 松手固化全部 `column` / `row`，取消完美还原

use crate::i18n as tr;
use crate::config::{AppConfig, Tile, TileGroup, TileMetrics, TileSize};
use crate::layout::{
    DragTileHint, GroupDragHint, GroupsCanvasLayout, compact_empty_rows, layout_group_tiles,
    layout_groups_canvas, lift_groups_after_change, normalize_group_widths,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// 触发正式拖拽的最小鼠标移动距离（逻辑像素）
pub const DRAG_THRESHOLD_PX: f32 = 5.0;
/// 在分组右边缘外停留多久触发加宽为 8 格（4 个中磁贴宽）
const WIDEN_DELAY: Duration = Duration::from_millis(400);
/// 在空白区停留多久实时创建临时新分组
const EMPTY_HOVER_DELAY: Duration = Duration::from_millis(350);
/// 拖动分组到最右列边缘外停留多久自动扩宽窗口新建一列
const GROUP_NEW_COL_DELAY: Duration = Duration::from_millis(250);
/// 拖动分组放到某栏末尾时，与上方分组之间允许留出的最大间距（行）
const GROUP_DROP_MAX_GAP_ROWS: f32 = 6.0;

/// 鼠标按下后尚未越过移动阈值的待拖拽状态
#[derive(Debug, Clone)]
pub enum PendingDrag {
    Tile {
        group_idx: usize,
        tile_idx: usize,
        start_pos: (f32, f32),
        grab_offset: (f32, f32),
    },
    App {
        name: String,
        target: String,
        already_pinned: bool,
        start_pos: (f32, f32),
    },
    Group {
        group_idx: usize,
        start_pos: (f32, f32),
        grab_offset: (f32, f32),
    },
}

impl PendingDrag {
    pub fn start_pos(&self) -> (f32, f32) {
        match self {
            PendingDrag::Tile { start_pos, .. }
            | PendingDrag::App { start_pos, .. }
            | PendingDrag::Group { start_pos, .. } => *start_pos,
        }
    }

    pub fn moved_enough(&self, pos: (f32, f32)) -> bool {
        let (sx, sy) = self.start_pos();
        (pos.0 - sx).abs() >= DRAG_THRESHOLD_PX || (pos.1 - sy).abs() >= DRAG_THRESHOLD_PX
    }
}

/// 正在进行的磁贴拖拽（现有磁贴或从应用列表拖入新磁贴）
#[derive(Debug, Clone)]
pub struct ActiveTileDrag {
    /// 被拖动磁贴的全局唯一 ID（跨分组移动后靠 ID 精确定位）
    pub tile_id: String,
    /// 供幽灵卡片渲染的磁贴元数据快照
    pub ghost_tile: Tile,
    /// 是否是从应用列表拖入的新磁贴
    pub is_new: bool,
    /// 从应用列表拖入且目标已固定：仅展示「已固定」角标，不插入画布
    pub already_pinned: bool,
    /// 当前鼠标窗口坐标（逻辑像素）
    pub cursor_win: (f32, f32),
    /// 按下时鼠标相对磁贴左上角的偏移
    pub grab_offset: (f32, f32),
    /// 磁贴实际渲染宽高（用于幽灵尺寸与右侧加宽判定）
    pub ghost_size: (f32, f32),
    /// 拖动起始所在的分组索引（仅对现有磁贴有效）
    pub orig_group_idx: Option<usize>,
    /// 拖动起始的网格坐标（用于同行顺移和跨行交换让位）
    pub orig_row: Option<usize>,
    pub orig_col: Option<usize>,
    /// 当前触发跨行交换的对方磁贴 ID 与让位目标坐标
    pub swap_tile: Option<(String, usize, usize)>,
    /// 拖到空白区时实时创建的临时分组索引（若存在）
    pub temp_group_idx: Option<usize>,
    /// 拖动期间被临时扩宽到 8 格的分组索引集合（离开后自动收回）
    pub widened_groups: HashSet<usize>,
    /// 正在右边缘等待 400ms 加宽的分组与起始计时
    pub widen_pending: Option<(usize, Instant)>,
    /// 正在空白区等待 350ms 建组的起始计时与画布坐标
    pub empty_hover_since: Option<(Instant, (f32, f32))>,
    /// 拖动开始时的完整分组快照（Esc 或取消时一键回滚）
    pub rollback_groups: Vec<TileGroup>,
    /// 拖动开始时的窗口逻辑宽度（加宽后取消拖动时还原）
    pub orig_window_width: f64,
    /// 拖动期间冻结的画布最低高度（避免拖空末尾行时滚动条猛然跳缩）
    pub hold_height: f32,
}

/// 正在进行的分组拖拽（按住分组标题拖拽整组）
#[derive(Debug, Clone)]
pub struct ActiveGroupDrag {
    pub group_idx: usize,
    pub ghost_group: TileGroup,
    pub ghost_size: (f32, f32),
    pub cursor_win: (f32, f32),
    pub grab_offset: (f32, f32),
    pub orig_column: usize,
    pub orig_y: f32,
    pub drag_y: f32,
    /// 拖动开始时原栏内其余各分组的稳定像素区间 `(group_idx, top, bottom)`
    pub orig_col_ranges: Vec<(usize, f32, f32)>,
    /// 拖动开始时所有分组的原始 `row`
    pub orig_rows: Vec<Option<i32>>,
    /// 拖动开始时的完整分组快照（Esc 取消时一键回滚）
    pub rollback_groups: Vec<TileGroup>,
    /// 拖动开始时的窗口逻辑宽度（新建右侧列后取消拖动时还原）
    pub orig_window_width: f64,
    /// 正在最右侧边缘等待 250ms 自动扩建新列的起始计时
    pub new_col_pending: Option<Instant>,
    pub hold_height: f32,
}

/// 当前正在进行的拖拽会话
#[derive(Debug, Clone)]
pub enum ActiveDrag {
    Tile(ActiveTileDrag),
    Group(ActiveGroupDrag),
}

impl ActiveDrag {
    pub fn cursor_win(&self) -> (f32, f32) {
        match self {
            ActiveDrag::Tile(d) => d.cursor_win,
            ActiveDrag::Group(d) => d.cursor_win,
        }
    }

    pub fn set_cursor_win(&mut self, pos: (f32, f32)) {
        match self {
            ActiveDrag::Tile(d) => d.cursor_win = pos,
            ActiveDrag::Group(d) => d.cursor_win = pos,
        }
    }

    pub fn hold_height(&self) -> f32 {
        match self {
            ActiveDrag::Tile(d) => d.hold_height,
            ActiveDrag::Group(d) => d.hold_height,
        }
    }

    /// 导出传给 `layout_groups_canvas` 的磁贴拖拽提示
    pub fn tile_layout_hint(&self, cfg: &AppConfig) -> Option<(usize, DragTileHint)> {
        let ActiveDrag::Tile(d) = self else {
            return None;
        };
        if d.already_pinned {
            return None;
        }
        let (gi, ti) = find_tile_by_id(&cfg.groups, &d.tile_id)?;
        let same_orig = d.orig_group_idx == Some(gi);
        let swap_target = d.swap_tile.as_ref().and_then(|(sid, sr, sc)| {
            let (sgi, sti) = find_tile_by_id(&cfg.groups, sid)?;
            if sgi == gi { Some((sti, *sr, *sc)) } else { None }
        });
        Some((
            gi,
            DragTileHint {
                tile_index: ti,
                origin_row: if same_orig { d.orig_row } else { None },
                origin_col: if same_orig { d.orig_col } else { None },
                swap_target,
            },
        ))
    }

    /// 导出传给 `layout_groups_canvas` 的分组拖拽提示
    pub fn group_layout_hint(&self) -> Option<GroupDragHint> {
        let ActiveDrag::Group(d) = self else {
            return None;
        };
        Some(GroupDragHint {
            group_index: d.group_idx,
            drag_y: d.drag_y,
        })
    }

    /// 计算本次拖拽允许向下滚屏扩展的最大内容高度（避免无限滚出多余空白导致松手回弹跳动）
    pub fn max_downward_content_height(
        &self,
        cfg: &AppConfig,
        avail_w: f32,
        metrics: TileMetrics,
    ) -> f32 {
        let canvas = layout_groups_canvas(
            &cfg.groups,
            avail_w,
            metrics,
            self.tile_layout_hint(cfg),
            self.group_layout_hint(),
        );
        let pitch = metrics.pitch();
        match self {
            ActiveDrag::Group(d) => {
                let col = cfg
                    .groups
                    .get(d.group_idx)
                    .and_then(|g| g.column)
                    .unwrap_or(d.orig_column as i32) as usize;
                let has_others_in_col = canvas
                    .groups
                    .iter()
                    .any(|pg| pg.column == col && pg.group_index != d.group_idx);
                if !has_others_in_col {
                    return canvas.total_height;
                }
                let col_bottom = canvas
                    .groups
                    .iter()
                    .filter(|pg| pg.column == col && pg.group_index != d.group_idx)
                    .map(|pg| pg.y + pg.height)
                    .fold(0.0f32, f32::max);
                let all_other_bottom = canvas
                    .groups
                    .iter()
                    .filter(|pg| pg.group_index != d.group_idx)
                    .map(|pg| pg.y + pg.height)
                    .fold(0.0f32, f32::max);
                let max_y = col_bottom.max(all_other_bottom) + GROUP_DROP_MAX_GAP_ROWS * pitch;
                (max_y + d.ghost_size.1).max(canvas.total_height)
            }
            ActiveDrag::Tile(_) => canvas.total_height + GROUP_DROP_MAX_GAP_ROWS * pitch,
        }
    }
}

/// 在所有分组中按 ID 查找磁贴的 `(group_idx, tile_idx)`
pub fn find_tile_by_id(groups: &[TileGroup], id: &str) -> Option<(usize, usize)> {
    for (gi, g) in groups.iter().enumerate() {
        for (ti, t) in g.tiles.iter().enumerate() {
            if t.id == id {
                return Some((gi, ti));
            }
        }
    }
    None
}

/// 冻结当前所有分组的栏/行和所有未定坐标磁贴的 `(row, col)`，避免拖动期间其他元素乱跳
pub fn freeze_positions(cfg: &mut AppConfig, canvas: &GroupsCanvasLayout) {
    for pg in &canvas.groups {
        if let Some(g) = cfg.groups.get_mut(pg.group_index) {
            if g.column.is_none() {
                g.column = Some(pg.column as i32);
            }
            if g.row.is_none() {
                g.row = Some(pg.layout_row);
            }
            for pt in &pg.tile_layout.tiles {
                if let Some(t) = g.tiles.get_mut(pt.tile_index) {
                    if t.row.is_none() || t.col.is_none() {
                        t.row = Some(pt.row as i32);
                        t.col = Some(pt.col as i32);
                    }
                }
            }
        }
    }
}

/// 根据待拖拽信息启动正式拖拽会话
pub fn start_drag(
    pending: PendingDrag,
    cursor_win: (f32, f32),
    cfg: &mut AppConfig,
    avail_w: f32,
    metrics: TileMetrics,
) -> Option<ActiveDrag> {
    let canvas = layout_groups_canvas(&cfg.groups, avail_w, metrics, None, None);
    let rollback_groups = cfg.groups.clone();
    let hold_height = canvas.total_height;

    match pending {
        PendingDrag::Tile {
            group_idx,
            tile_idx,
            grab_offset,
            ..
        } => {
            let pg = canvas.groups.get(group_idx)?;
            let pt = pg.tile_layout.tiles.get(tile_idx)?;
            let orig_row = pt.row;
            let orig_col = pt.col;
            let ghost_size = (pt.width, pt.height);
            let ghost_tile = cfg.groups.get(group_idx)?.tiles.get(tile_idx)?.clone();
            let tile_id = ghost_tile.id.clone();

            freeze_positions(cfg, &canvas);

            Some(ActiveDrag::Tile(ActiveTileDrag {
                tile_id,
                ghost_tile,
                is_new: false,
                already_pinned: false,
                cursor_win,
                grab_offset,
                ghost_size,
                orig_group_idx: Some(group_idx),
                orig_row: Some(orig_row),
                orig_col: Some(orig_col),
                swap_tile: None,
                temp_group_idx: None,
                widened_groups: HashSet::new(),
                widen_pending: None,
                empty_hover_since: None,
                rollback_groups,
                orig_window_width: cfg.width,
                hold_height,
            }))
        }

        PendingDrag::App {
            name,
            target,
            already_pinned,
            ..
        } => {
            freeze_positions(cfg, &canvas);
            let new_tile = Tile::new_app(name, target, TileSize::Medium);
            let tile_id = new_tile.id.clone();
            let side = metrics.tile_height(TileSize::Medium);
            Some(ActiveDrag::Tile(ActiveTileDrag {
                tile_id,
                ghost_tile: new_tile,
                is_new: true,
                already_pinned,
                cursor_win,
                grab_offset: (32.0, 32.0),
                ghost_size: (side, side),
                orig_group_idx: None,
                orig_row: None,
                orig_col: None,
                swap_tile: None,
                temp_group_idx: None,
                widened_groups: HashSet::new(),
                widen_pending: None,
                empty_hover_since: None,
                rollback_groups,
                orig_window_width: cfg.width,
                hold_height,
            }))
        }

        PendingDrag::Group {
            group_idx,
            grab_offset,
            ..
        } => {
            let pg = canvas.groups.get(group_idx)?;
            let orig_column = pg.column;
            let orig_y = pg.y;
            let ghost_size = (pg.width, pg.height);
            let ghost_group = cfg.groups.get(group_idx)?.clone();
            let orig_col_ranges = canvas.other_groups_in_column(orig_column, group_idx);

            freeze_positions(cfg, &canvas);
            let orig_rows: Vec<Option<i32>> = cfg.groups.iter().map(|g| g.row).collect();

            Some(ActiveDrag::Group(ActiveGroupDrag {
                group_idx,
                ghost_group,
                ghost_size,
                cursor_win,
                grab_offset,
                orig_column,
                orig_y,
                drag_y: orig_y,
                orig_col_ranges,
                orig_rows,
                rollback_groups,
                orig_window_width: cfg.width,
                new_col_pending: None,
                hold_height,
            }))
        }
    }
}

/// 拖拽期间每一帧/鼠标移动/定时器心跳更新实时占位
///
/// - `avail_w`: 当前磁贴画布逻辑宽度
/// - `max_avail_w`: 当前显示器工作区允许扩展到的最大磁贴画布逻辑宽度（供分组右侧新建列判定）
/// - `content_pos`: 鼠标在磁贴画布滚动内容坐标系中的 `(x, y)`
/// - `in_board`: 鼠标当前是否位于磁贴画布视口内部
/// - `dropping`: 是否正处于松手瞬间（松手时若在空白区或最右缘无需等停顿立即生效）
/// - 返回 `true` 表示布局发生变更需要重绘
#[allow(clippy::too_many_arguments)]
pub fn update_drag(
    drag: &mut ActiveDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    max_avail_w: f32,
    metrics: TileMetrics,
    content_pos: (f32, f32),
    in_board: bool,
    dropping: bool,
) -> bool {
    match drag {
        ActiveDrag::Tile(d) => {
            live_place_tile(d, cfg, avail_w, metrics, content_pos, in_board, dropping)
        }
        ActiveDrag::Group(d) => {
            live_place_group(d, cfg, avail_w, max_avail_w, metrics, content_pos, dropping)
        }
    }
}

/// 检查 400ms 加宽定时器、350ms 空白新建分组定时器与 250ms 分组右侧新建列定时器
/// （在 16ms 协程中调用，鼠标静止不动也能生效）
pub fn tick_drag_timers(
    drag: &mut ActiveDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    max_avail_w: f32,
    metrics: TileMetrics,
) -> bool {
    if let ActiveDrag::Group(d) = drag {
        let Some(since) = d.new_col_pending else {
            return false;
        };
        if since.elapsed() < GROUP_NEW_COL_DELAY {
            return false;
        }
        d.new_col_pending = None;
        let canvas = layout_groups_canvas(
            &cfg.groups,
            avail_w,
            metrics,
            None,
            Some(GroupDragHint {
                group_index: d.group_idx,
                drag_y: d.drag_y,
            }),
        );
        return promote_group_to_new_right_column(d, cfg, &canvas, max_avail_w, metrics);
    }

    let ActiveDrag::Tile(d) = drag else {
        return false;
    };
    if d.already_pinned {
        return false;
    }

    // 1. 检查分组右侧停留 400ms 触发加宽为 8 格
    if let Some((gi, since)) = d.widen_pending {
        if since.elapsed() >= WIDEN_DELAY {
            d.widen_pending = None;
            if let Some(g) = cfg.groups.get_mut(gi) {
                if g.effective_cells(metrics.group_cells) < 8 {
                    g.cells = Some(8);
                    d.widened_groups.insert(gi);
                    let col_span = d.ghost_tile.size.col_span();
                    let target_col = 8usize.saturating_sub(col_span) as i32;
                    place_dragged_tile_in_group(d, cfg, gi, 0, target_col);
                    d.swap_tile = None;
                    shrink_other_widened_groups(d, cfg, Some(gi), false, metrics.group_cells);
                    return true;
                }
            }
        }
    }

    // 2. 检查空白区停留 350ms 触发实时新建临时分组
    if let Some((since, cpos)) = d.empty_hover_since {
        if since.elapsed() >= EMPTY_HOVER_DELAY {
            return hover_empty_place(d, cfg, avail_w, metrics, cpos, true);
        }
    }

    false
}

/// 结束拖拽并提交（`committed=true`）或取消回滚（`committed=false`），返回给用户的简要提示语（若有）
pub fn finish_drag(
    drag: ActiveDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    metrics: TileMetrics,
    committed: bool,
) -> Option<String> {
    match drag {
        ActiveDrag::Tile(d) => {
            if d.already_pinned {
                return Some(tr::already_pinned(&d.ghost_tile.title));
            }
            if !committed {
                cfg.groups = d.rollback_groups;
                cfg.width = d.orig_window_width;
                return None;
            }
            let Some((home_gi, _)) = find_tile_by_id(&cfg.groups, &d.tile_id) else {
                // 从应用列表拖入但最终未落在画布内：回滚即可
                cfg.groups = d.rollback_groups;
                cfg.width = d.orig_window_width;
                return None;
            };

            // 1. 固化目标分组所有磁贴的最终布局坐标（包含同行顺移或跨行交换让位后的坐标）
            let hint = DragTileHint {
                tile_index: find_tile_by_id(&cfg.groups, &d.tile_id)
                    .map(|(_, ti)| ti)
                    .unwrap_or(0),
                origin_row: if d.orig_group_idx == Some(home_gi) {
                    d.orig_row
                } else {
                    None
                },
                origin_col: if d.orig_group_idx == Some(home_gi) {
                    d.orig_col
                } else {
                    None
                },
                swap_target: d.swap_tile.as_ref().and_then(|(sid, sr, sc)| {
                    let (sgi, sti) = find_tile_by_id(&cfg.groups, sid)?;
                    if sgi == home_gi { Some((sti, *sr, *sc)) } else { None }
                }),
            };
            {
                let g = &mut cfg.groups[home_gi];
                let cols = g.effective_cells(metrics.group_cells);
                let tl = layout_group_tiles(&g.tiles, cols, metrics, Some(hint));
                for pt in &tl.tiles {
                    if let Some(t) = g.tiles.get_mut(pt.tile_index) {
                        t.row = Some(pt.row as i32);
                        t.col = Some(pt.col as i32);
                    }
                }
            }

            // 2. 压缩目标分组与原分组中的完全空行
            compact_empty_rows(&mut cfg.groups[home_gi], metrics.group_cells, metrics);
            if let Some(og) = d.orig_group_idx {
                if og != home_gi && og < cfg.groups.len() {
                    compact_empty_rows(&mut cfg.groups[og], metrics.group_cells, metrics);
                }
            }

            // 3. 清理被本次拖动拖空的原分组或临时分组（保留用户原本就空着的分组）
            let mut to_remove = Vec::new();
            if let Some(og) = d.orig_group_idx {
                if og != home_gi && cfg.groups.get(og).is_some_and(|g| g.tiles.is_empty()) {
                    to_remove.push(og);
                }
            }
            if let Some(tg) = d.temp_group_idx {
                if tg != home_gi
                    && !to_remove.contains(&tg)
                    && cfg.groups.get(tg).is_some_and(|g| g.tiles.is_empty())
                {
                    to_remove.push(tg);
                }
            }
            to_remove.sort_unstable_by(|a, b| b.cmp(a));
            for &idx in &to_remove {
                cfg.groups.remove(idx);
            }

            // 4. 自动收窄不再需要 8 格的分组
            normalize_group_widths(&mut cfg.groups, metrics.group_cells, metrics);

            // 5. 原分组变矮或被拖空移除后，同栏下方的分组随之上移
            //    （拖动期间只会在末尾追加临时分组，拖动前快照中的分组索引仍然有效）
            let before = layout_groups_canvas(&d.rollback_groups, avail_w, metrics, None, None);
            let after = layout_groups_canvas(&cfg.groups, avail_w, metrics, None, None);
            lift_groups_after_change(&before, &after, &mut cfg.groups, metrics.pitch(), |i| {
                if to_remove.contains(&i) {
                    None
                } else {
                    Some(i - to_remove.iter().filter(|&&r| r < i).count())
                }
            });

            if d.is_new {
                Some(tr::pinned_item(&d.ghost_tile.title))
            } else {
                None
            }
        }

        ActiveDrag::Group(d) => {
            if !committed {
                cfg.groups = d.rollback_groups;
                cfg.width = d.orig_window_width;
                return None;
            }
            let canvas = layout_groups_canvas(
                &cfg.groups,
                avail_w,
                metrics,
                None,
                Some(GroupDragHint {
                    group_index: d.group_idx,
                    drag_y: d.drag_y,
                }),
            );
            for pg in &canvas.groups {
                if let Some(g) = cfg.groups.get_mut(pg.group_index) {
                    g.column = Some(pg.column as i32);
                    g.row = Some(pg.layout_row);
                }
            }
            // 分组拖到其他栏后，原栏中位于其下方的分组上移填补空位
            let before = layout_groups_canvas(&d.rollback_groups, avail_w, metrics, None, None);
            let after = layout_groups_canvas(&cfg.groups, avail_w, metrics, None, None);
            lift_groups_after_change(&before, &after, &mut cfg.groups, metrics.pitch(), Some);
            None
        }
    }
}

// ==================== 磁贴实时放置核心算法 ====================

fn live_place_tile(
    d: &mut ActiveTileDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    metrics: TileMetrics,
    content_pos: (f32, f32),
    in_board: bool,
    dropping: bool,
) -> bool {
    if d.already_pinned {
        return false;
    }

    // 从应用列表拖入时，鼠标拖出右侧磁贴画布则临时撤回占位预览
    if d.is_new && !in_board {
        d.widen_pending = None;
        d.empty_hover_since = None;
        d.swap_tile = None;
        if let Some((gi, ti)) = find_tile_by_id(&cfg.groups, &d.tile_id) {
            cfg.groups[gi].tiles.remove(ti);
            drop_temp_group_if_empty(d, cfg);
            return true;
        }
        return false;
    }

    let hint = find_tile_by_id(&cfg.groups, &d.tile_id).map(|(gi, ti)| {
        let same_orig = d.orig_group_idx == Some(gi);
        let swap_target = d.swap_tile.as_ref().and_then(|(sid, sr, sc)| {
            let (sgi, sti) = find_tile_by_id(&cfg.groups, sid)?;
            if sgi == gi { Some((sti, *sr, *sc)) } else { None }
        });
        (
            gi,
            DragTileHint {
                tile_index: ti,
                origin_row: if same_orig { d.orig_row } else { None },
                origin_col: if same_orig { d.orig_col } else { None },
                swap_target,
            },
        )
    });
    let canvas = layout_groups_canvas(&cfg.groups, avail_w, metrics, hint, None);

    let ox = if d.is_new {
        d.ghost_size.0 / 2.0
    } else {
        d.grab_offset.0
    };
    let oy = if d.is_new {
        d.ghost_size.1 / 2.0
    } else {
        d.grab_offset.1
    };

    // 查找当前鼠标命中的目标分组（含分组网格内、分组正下方 1 排、分组右侧 2 格加宽热区）
    let hit_group = find_target_group(&canvas, cfg, d, content_pos, oy, metrics);

    let Some(gi) = hit_group else {
        // 落在分组外空白区：停留 350ms 后实时创建临时新分组（松手时立即创建）
        return hover_empty_place(d, cfg, avail_w, metrics, content_pos, dropping);
    };

    let pg = &canvas.groups[gi];
    let local_x = content_pos.0 - pg.x;
    let local_y = content_pos.1 - (pg.y + TileMetrics::GROUP_HEADER_HEIGHT);
    let pitch = metrics.pitch();

    let fx = (local_x - ox) / pitch;
    let fy = (local_y - oy) / pitch;
    let mut c = fx.round() as i32;
    let mut r = fy.round() as i32;

    let cur_loc = find_tile_by_id(&cfg.groups, &d.tile_id);
    let same_group = cur_loc.is_some_and(|(cur_g, _)| cur_g == gi);

    // 0.6 格迟滞：防止停在两格交界处时手抖来回跳动
    if same_group {
        if let Some((_, ti)) = cur_loc {
            let cur_t = &cfg.groups[gi].tiles[ti];
            if let Some(cur_r) = cur_t.row {
                if (fy - cur_r as f32).abs() < 0.6 {
                    r = cur_r;
                }
            }
            if let Some(cur_c) = cur_t.col {
                if (fx - cur_c as f32).abs() < 0.6 {
                    c = cur_c;
                }
            }
        }
    }

    // 检查是否拖到分组第一行右边缘外（触发 400ms 后自动加宽为 8 格）
    let panel_cols = pg.tile_layout.cols;
    let panel_w = pg.tile_layout.width;
    let ghost_right = local_x - ox + d.ghost_size.0;
    let want_widen = !dropping
        && panel_cols < 8
        && r <= 0
        && ghost_right > panel_w + pitch * 0.6
        && local_x <= panel_w + 2.0 * pitch + 24.0;

    if !want_widen {
        d.widen_pending = None;
    } else if d.widen_pending.is_none_or(|(wg, _)| wg != gi) {
        d.widen_pending = Some((gi, Instant::now()));
    }

    let cs = d.ghost_tile.size.col_span().min(panel_cols);
    let max_c = panel_cols.saturating_sub(cs) as i32;
    c = c.clamp(0, max_c);

    // 超过分组其余磁贴底部 1 排以上：视为空白区建组
    let other_rows = pg.tile_layout.other_rows as i32;
    if r > other_rows && other_rows > 0 {
        return hover_empty_place(d, cfg, avail_w, metrics, content_pos, dropping);
    }
    d.empty_hover_since = None;
    r = r.clamp(0, other_rows.max(0));

    // 行内排满时按磁贴自身宽度对齐步进（对齐 C# `RowStepCol`）
    c = row_step_col(&cfg.groups[gi], &d.tile_id, d.ghost_tile.size, r, c, fx, panel_cols);

    // 压到同尺寸磁贴时吸附到交换位或紧邻位，跨行时激活 `swap_tile`（对齐 C# `SnapAgainstTiles`）
    let (snapped_r, snapped_c, new_swap) = snap_against_tiles(
        &cfg.groups[gi],
        &d.tile_id,
        d.ghost_tile.size,
        r,
        c,
        fy,
        fx,
        panel_cols,
        same_group,
        d.orig_group_idx == Some(gi),
        d.orig_row,
        d.orig_col,
    );
    r = snapped_r;
    c = snapped_c;

    let swap_changed = d.swap_tile != new_swap;
    d.swap_tile = new_swap;

    let shrink_current = (c as usize + cs) <= metrics.group_cells;
    let already_at_target = same_group
        && cur_loc.is_some_and(|(_, ti)| {
            let t = &cfg.groups[gi].tiles[ti];
            t.row == Some(r) && t.col == Some(c)
        });

    if already_at_target {
        let shrunk =
            shrink_other_widened_groups(d, cfg, Some(gi), shrink_current, metrics.group_cells);
        return swap_changed || shrunk;
    }

    place_dragged_tile_in_group(d, cfg, gi, r, c);
    let _ = shrink_other_widened_groups(d, cfg, Some(gi), shrink_current, metrics.group_cells);
    true
}

/// 定位当前鼠标命中了哪个分组（包含分组本体、紧下方 1 排与右侧 2 格扩宽热区）
fn find_target_group(
    canvas: &GroupsCanvasLayout,
    cfg: &AppConfig,
    d: &ActiveTileDrag,
    cpos: (f32, f32),
    oy: f32,
    metrics: TileMetrics,
) -> Option<usize> {
    let pitch = metrics.pitch();
    let cursor_col = canvas.column_at(cpos.0);

    // 若存在只包含当前被拖磁贴的临时分组，优先检测是否已经拖回上方真实分组的紧下方，防止粘死在临时分组
    let temp_only_self = d.temp_group_idx.filter(|&tg| {
        cfg.groups
            .get(tg)
            .is_some_and(|g| g.tiles.len() == 1 && g.tiles[0].id == d.tile_id)
    });

    // 1. 先检查非临时分组的严格本体命中
    for pg in &canvas.groups {
        if temp_only_self == Some(pg.group_index) {
            continue;
        }
        let grid_top = pg.y + TileMetrics::GROUP_HEADER_HEIGHT;
        let grid_bot = pg.y + pg.height;
        if cpos.0 >= pg.x - 4.0
            && cpos.0 <= pg.x + pg.width + 4.0
            && cpos.1 >= pg.y
            && cpos.1 <= grid_bot + 4.0
        {
            return Some(pg.group_index);
        }
        // 分组正下方紧挨着的 1 排仍归该分组
        let other_rows = pg.tile_layout.other_rows as i32;
        if other_rows > 0 && cpos.0 >= pg.x && cpos.0 <= pg.x + pg.width {
            let bottom_y = grid_top + other_rows as f32 * pitch;
            let row = ((cpos.1 - grid_top - oy) / pitch).round() as i32;
            if cpos.1 >= bottom_y - metrics.gap && row <= other_rows {
                return Some(pg.group_index);
            }
        }
        // 分组右侧 2 格内扩宽热区（仅当鼠标在本栏或右侧空栏时有效，不侵入右侧已有分组）
        let right_col_has_groups = canvas
            .groups
            .iter()
            .any(|o| o.column == cursor_col && temp_only_self != Some(o.group_index));
        if cpos.0 > pg.x + pg.width
            && cpos.0 <= pg.x + pg.width + 2.0 * pitch + 24.0
            && cpos.1 >= grid_top
            && cpos.1 <= grid_bot.max(grid_top + pitch)
            && (cursor_col == pg.column || !right_col_has_groups)
        {
            return Some(pg.group_index);
        }
    }

    // 2. 若未命中任何真实分组，但正处于临时分组本体上，保持在临时分组内
    if let Some(tg) = temp_only_self {
        if let Some(pg) = canvas.groups.get(tg) {
            if cpos.0 >= pg.x - 4.0
                && cpos.0 <= pg.x + pg.width + 4.0
                && cpos.1 >= pg.y
                && cpos.1 <= pg.y + pg.height + 4.0
            {
                return Some(tg);
            }
        }
    }

    None
}

/// 空白区新建/移动临时分组的目标：(栏, 分组行, 磁贴在分组内的列)
fn empty_place_target(
    d: &ActiveTileDrag,
    cfg: &AppConfig,
    avail_w: f32,
    metrics: TileMetrics,
    cpos: (f32, f32),
) -> (i32, i32, i32) {
    let canvas = layout_groups_canvas(&cfg.groups, avail_w, metrics, None, None);
    let pitch = metrics.pitch();
    let (ox, oy) = if d.is_new {
        (d.ghost_size.0 / 2.0, d.ghost_size.1 / 2.0)
    } else {
        d.grab_offset
    };
    let col = canvas.column_at(cpos.0) as i32;

    // 磁贴在新分组内的列：跟随拖动图标的横向位置，而不是固定放在最左边
    let col_x = canvas.col_x.get(col as usize).copied().unwrap_or(0.0);
    let cells = metrics.group_cells.max(4) as i32;
    let cs = d.ghost_tile.size.col_span() as i32;
    let tile_col = ((cpos.0 - ox - col_x) / pitch).round() as i32;
    let tile_col = tile_col.clamp(0, (cells - cs).max(0));

    // 以拖动图标所在格子定位：新分组首行磁贴应尽量落在图标处（分组顶边再往上留出标题栏高度）。
    // 分组只能放在网格行上，或在与上方分组间距不足半行时紧贴上方分组，
    // 因此在取整行附近试几个候选行，按实际会显示的位置挑离图标最近的（接近时优先靠上）。
    let tile_top = cpos.1 - oy;
    let header = TileMetrics::GROUP_HEADER_HEIGHT;
    let raw_row = ((tile_top - header) / pitch).round() as i32;

    // 除临时分组外其他分组占到的最低行再往下留几行（避免把临时分组拖到无限下方）
    let max_row = canvas
        .groups
        .iter()
        .filter(|pg| Some(pg.group_index) != d.temp_group_idx)
        .map(|pg| ((pg.y + pg.height) / pitch).ceil() as i32 + GROUP_DROP_MAX_GAP_ROWS as i32)
        .max()
        .unwrap_or(0);

    // 某候选行在本栏中实际显示的分组顶边（与 layout_groups_canvas 的堆叠规则一致）
    let col_groups: Vec<(i32, f32)> = canvas
        .groups
        .iter()
        .filter(|pg| pg.column as i32 == col && Some(pg.group_index) != d.temp_group_idx)
        .map(|pg| {
            let saved = cfg.groups[pg.group_index].row.unwrap_or(pg.layout_row);
            (saved, pg.y + pg.height)
        })
        .collect();
    let actual_top = |r: i32| -> f32 {
        let y = r as f32 * pitch;
        let prev_bottom = col_groups
            .iter()
            .filter(|(saved, _)| *saved <= r)
            .map(|(_, b)| *b)
            .fold(0.0f32, f32::max);
        if y - prev_bottom < pitch * 0.5 { prev_bottom } else { y }
    };
    let row = (raw_row - 1..=raw_row + 1)
        .map(|r| r.clamp(0, max_row))
        .min_by(|&a, &b| {
            let score = |r: i32| {
                let dev = (actual_top(r) + header - tile_top).abs();
                dev + r as f32 * 0.01 * pitch // 偏差接近时略微倾向靠上的行
            };
            score(a).partial_cmp(&score(b)).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(0);
    (col, row, tile_col)
}

/// 鼠标在分组外空白区时，停留 350ms（或松手立即）在鼠标所在栏和行实时创建/移动临时分组
fn hover_empty_place(
    d: &mut ActiveTileDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    metrics: TileMetrics,
    cpos: (f32, f32),
    immediate: bool,
) -> bool {
    d.widen_pending = None;
    d.swap_tile = None;

    // 如果临时分组已创建且正包含本磁贴，实时跟随鼠标移动到目标栏、行和列
    if let Some(tg) = d.temp_group_idx {
        if let Some(ti) = cfg
            .groups
            .get(tg)
            .and_then(|g| g.tiles.iter().position(|t| t.id == d.tile_id))
        {
            d.empty_hover_since = None;
            let (col, row, tile_col) = empty_place_target(d, cfg, avail_w, metrics, cpos);
            let g = &mut cfg.groups[tg];
            let mut changed = false;
            if g.column != Some(col) || g.row != Some(row) {
                g.column = Some(col);
                g.row = Some(row);
                changed = true;
            }
            if g.tiles.len() == 1 && g.tiles[ti].col != Some(tile_col) {
                g.tiles[ti].row = Some(0);
                g.tiles[ti].col = Some(tile_col);
                changed = true;
            }
            return changed;
        }
    }

    // 尚未创建临时分组：记录进入空白区时刻，满 350ms 或松手立即创建
    if !immediate {
        match d.empty_hover_since {
            Some((since, _)) if since.elapsed() >= EMPTY_HOVER_DELAY => {}
            Some((since, _)) => {
                d.empty_hover_since = Some((since, cpos));
                return false;
            }
            None => {
                d.empty_hover_since = Some((Instant::now(), cpos));
                return false;
            }
        }
    }
    d.empty_hover_since = None;

    // 先从旧位置取出磁贴（原分组随之变矮），再按取出后的布局计算新分组位置，
    // 避免按旧布局定位后原分组收缩导致新分组位置跳动
    let mut tile = remove_dragged_tile(d, cfg).unwrap_or_else(|| d.ghost_tile.clone());
    let (col, row, tile_col) = empty_place_target(d, cfg, avail_w, metrics, cpos);
    tile.row = Some(0);
    tile.col = Some(tile_col);

    let mut new_group = TileGroup::new(tr::new_group());
    new_group.column = Some(col);
    new_group.row = Some(row);
    new_group.tiles.push(tile);
    cfg.groups.push(new_group);
    d.temp_group_idx = Some(cfg.groups.len() - 1);
    shrink_other_widened_groups(d, cfg, None, true, metrics.group_cells);
    true
}

/// 将正在拖动的磁贴放入指定分组的 `(r, c)`，并自动清理空的临时分组
fn place_dragged_tile_in_group(
    d: &mut ActiveTileDrag,
    cfg: &mut AppConfig,
    dst_gi: usize,
    r: i32,
    c: i32,
) {
    if let Some((cur_gi, cur_ti)) = find_tile_by_id(&cfg.groups, &d.tile_id) {
        if cur_gi == dst_gi {
            let t = &mut cfg.groups[cur_gi].tiles[cur_ti];
            t.row = Some(r);
            t.col = Some(c);
            return;
        }
        let mut tile = cfg.groups[cur_gi].tiles.remove(cur_ti);
        tile.row = Some(r);
        tile.col = Some(c);
        cfg.groups[dst_gi].tiles.push(tile);
        drop_temp_group_if_empty(d, cfg);
    } else {
        let mut tile = d.ghost_tile.clone();
        tile.row = Some(r);
        tile.col = Some(c);
        cfg.groups[dst_gi].tiles.push(tile);
    }
}

fn remove_dragged_tile(d: &ActiveTileDrag, cfg: &mut AppConfig) -> Option<Tile> {
    let (gi, ti) = find_tile_by_id(&cfg.groups, &d.tile_id)?;
    Some(cfg.groups[gi].tiles.remove(ti))
}

fn drop_temp_group_if_empty(d: &mut ActiveTileDrag, cfg: &mut AppConfig) {
    let Some(tg) = d.temp_group_idx else {
        return;
    };
    if cfg.groups.get(tg).is_some_and(|g| g.tiles.is_empty()) {
        cfg.groups.remove(tg);
        d.temp_group_idx = None;
        if let Some(og) = d.orig_group_idx {
            if og > tg {
                d.orig_group_idx = Some(og - 1);
            }
        }
    }
}

fn shrink_other_widened_groups(
    d: &mut ActiveTileDrag,
    cfg: &mut AppConfig,
    current_gi: Option<usize>,
    shrink_current: bool,
    default_cells: usize,
) -> bool {
    let mut shrunk = false;
    for gi in 0..cfg.groups.len() {
        let is_wide = cfg.groups[gi]
            .cells
            .is_some_and(|c| (c as usize) > default_cells);
        if !is_wide {
            d.widened_groups.remove(&gi);
            continue;
        }
        if current_gi == Some(gi) && !shrink_current {
            continue;
        }
        // 只有该分组内除被拖磁贴外的其余磁贴都已回到默认 6 格范围内，才可安全收窄
        let other_needs_wide = cfg.groups[gi].tiles.iter().any(|t| {
            t.id != d.tile_id
                && t.col.is_some_and(|col| {
                    (col.max(0) as usize) + t.size.col_span() > default_cells
                })
        });
        if !other_needs_wide {
            cfg.groups[gi].cells = None;
            d.widened_groups.remove(&gi);
            shrunk = true;
        }
    }
    shrunk
}

/// 同行排满时按磁贴宽度步进对齐，行内有空位时按 1 格自由定位（移植自 C# `RowStepCol`）
fn row_step_col(
    g: &TileGroup,
    drag_id: &str,
    size: TileSize,
    r: i32,
    c: i32,
    fx: f32,
    cols: usize,
) -> i32 {
    let rs = size.row_span() as i32;
    let cs = size.col_span().min(cols) as i32;
    if cs <= 1 {
        return c;
    }

    let band: Vec<&Tile> = g
        .tiles
        .iter()
        .filter(|o| {
            o.id != drag_id
                && o.row.is_some_and(|or| or < r + rs && or + o.size.row_span() as i32 > r)
                && o.col.is_some()
        })
        .collect();
    if band.is_empty() {
        return c;
    }

    let mut free = 0i32;
    for x in 0..(cols as i32) {
        let occupied = band.iter().any(|o| {
            let oc = o.col.unwrap_or(0);
            x >= oc && x < oc + o.size.col_span() as i32
        });
        if !occupied {
            free += 1;
        }
    }
    if free > cs {
        return c;
    }

    let off = band
        .iter()
        .find(|o| o.size.col_span() == size.col_span())
        .and_then(|o| o.col)
        .map(|bc| ((bc % cs) + cs) % cs)
        .unwrap_or(0);

    let max_c = (cols as i32 - cs).max(0);
    let mut snapped = off + ((fx - off as f32) / cs as f32).round() as i32 * cs;

    // 迟滞：已在对齐列时，越过中点再多 0.1 格才换位
    if let Some(cur_t) = g.tiles.iter().find(|t| t.id == drag_id) {
        if cur_t.row == Some(r) {
            if let Some(cur) = cur_t.col {
                if (cur - off) % cs == 0 && (fx - cur as f32).abs() < cs as f32 / 2.0 + 0.1 {
                    snapped = cur;
                }
            }
        }
    }
    while snapped > max_c {
        snapped -= cs;
    }
    while snapped < 0 {
        snapped += cs;
    }
    snapped.clamp(0, max_c)
}

/// 压到同尺寸磁贴时，吸附到「与它对齐的交换位」或「紧贴它的相邻位」，取距离最近者（移植自 C# `SnapAgainstTiles`）
#[allow(clippy::too_many_arguments)]
fn snap_against_tiles(
    g: &TileGroup,
    drag_id: &str,
    size: TileSize,
    mut r: i32,
    mut c: i32,
    fy: f32,
    fx: f32,
    cols: usize,
    same_group: bool,
    same_orig_group: bool,
    orig_row: Option<usize>,
    orig_col: Option<usize>,
) -> (i32, i32, Option<(String, usize, usize)>) {
    let rs = size.row_span() as i32;
    let cs = size.col_span().min(cols) as i32;

    let inter = |o: &Tile, r0: i32, c0: i32| -> i32 {
        let or = o.row.unwrap_or(0);
        let oc = o.col.unwrap_or(0);
        let ox = ((c0 + cs).min(oc + o.size.col_span() as i32) - c0.max(oc)).max(0);
        let oy = ((r0 + rs).min(or + o.size.row_span() as i32) - r0.max(or)).max(0);
        ox * oy
    };

    let others: Vec<&Tile> = g
        .tiles
        .iter()
        .filter(|o| o.id != drag_id && o.row.is_some() && o.col.is_some())
        .collect();
    let hits: Vec<&Tile> = others
        .iter()
        .copied()
        .filter(|o| inter(o, r, c) > 0)
        .collect();

    let mut swap_id: Option<String> = None;

    if !hits.is_empty()
        && hits
            .iter()
            .all(|o| o.size.col_span() == size.col_span() && o.size.row_span() as i32 == rs)
    {
        let mut cands: Vec<(i32, i32)> = Vec::new();
        for o in &hits {
            let or = o.row.unwrap_or(0);
            let oc = o.col.unwrap_or(0);
            cands.push((or, oc));
            cands.push((or, oc - cs));
            cands.push((or, oc + o.size.col_span() as i32));
            cands.push((or - rs, oc));
            cands.push((or + o.size.row_span() as i32, oc));
        }
        cands.sort_unstable();
        cands.dedup();

        let cur_t = g.tiles.iter().find(|t| t.id == drag_id);
        let mut best_dist = f32::MAX;
        let mut best_pos: Option<(i32, i32)> = None;
        let mut best_swap: Option<String> = None;

        for (cr, cc) in cands {
            if cr < 0 || cc < 0 || cc + cs > cols as i32 {
                continue;
            }
            let over: Vec<&Tile> = others
                .iter()
                .copied()
                .filter(|x| inter(x, cr, cc) > 0)
                .collect();
            let sw = if over.len() == 1
                && over[0].row == Some(cr)
                && over[0].col == Some(cc)
                && over[0].size.col_span() == size.col_span()
                && over[0].size.row_span() as i32 == rs
            {
                Some(over[0].id.clone())
            } else if !over.is_empty() {
                continue;
            } else {
                None
            };

            let mut dist = (cr as f32 - fy).powi(2) + (cc as f32 - fx).powi(2);
            if same_group && cur_t.is_some_and(|t| t.row == Some(cr) && t.col == Some(cc)) {
                dist -= 0.05;
            }
            if dist < best_dist {
                best_dist = dist;
                best_pos = Some((cr, cc));
                best_swap = sw;
            }
        }
        if let Some((pr, pc)) = best_pos {
            r = pr;
            c = pc;
            swap_id = best_swap;
        }
    }

    // 跨行交换：让目标磁贴临时让位到拖动起点（同行交换由 layout_group_tiles 顺移完成）
    let swap_target = match (swap_id, orig_row, orig_col) {
        (Some(sid), Some(or), Some(oc)) if same_orig_group && or as i32 != r => Some((sid, or, oc)),
        _ => None,
    };

    (r, c, swap_target)
}

// ==================== 分组拖拽：双向过中线 + 跨栏过中线换位 + 右侧新建列 ====================

/// 计算除正在拖动分组之外，其余分组占据的最大栏索引（若无其他分组则返回 `None`）
fn other_groups_max_column(canvas: &GroupsCanvasLayout, drag_gi: usize) -> Option<usize> {
    canvas
        .groups
        .iter()
        .filter(|pg| pg.group_index != drag_gi)
        .map(|pg| pg.column)
        .max()
}

/// 将正在拖动的分组提升至其余分组最右侧的紧邻新列（`other_max_col + 1`）
///
/// 仅在屏幕允许最大画布宽度 `max_avail_w` 放得下该新列时生效；
/// 同时恢复原栏中因向下越过而被临时上移的其他分组原始行号。
fn promote_group_to_new_right_column(
    d: &mut ActiveGroupDrag,
    cfg: &mut AppConfig,
    canvas: &GroupsCanvasLayout,
    max_avail_w: f32,
    metrics: TileMetrics,
) -> bool {
    let Some(other_max_col) = other_groups_max_column(canvas, d.group_idx) else {
        return false;
    };
    let new_col = other_max_col + 1;
    let Some(drag_group) = cfg.groups.get(d.group_idx) else {
        return false;
    };
    let drag_col_w = metrics.group_column_width(drag_group.effective_cells(metrics.group_cells));
    let new_col_left = if other_max_col < canvas.column_count {
        canvas.col_x[other_max_col] + canvas.col_w[other_max_col]
    } else {
        canvas.total_width
    };
    // 检查显示器工作区是否放得下新增的这一列（含 4px 布局容差）
    if new_col_left + drag_col_w > max_avail_w + 4.0 {
        return false;
    }

    let pitch = metrics.pitch();
    // 离开原栏：还原原栏其余分组在拖动开始时的原始行号
    for &(ogi, top, _) in &d.orig_col_ranges {
        let orig = d
            .orig_rows
            .get(ogi)
            .copied()
            .flatten()
            .unwrap_or((top / pitch).floor() as i32);
        if let Some(og) = cfg.groups.get_mut(ogi) {
            og.row = Some(orig);
        }
    }

    let g = &mut cfg.groups[d.group_idx];
    let already = g.column == Some(new_col as i32) && g.row == Some(0) && d.drag_y.abs() <= 0.5;
    g.column = Some(new_col as i32);
    g.row = Some(0);
    d.drag_y = 0.0;
    !already
}

fn live_place_group(
    d: &mut ActiveGroupDrag,
    cfg: &mut AppConfig,
    avail_w: f32,
    max_avail_w: f32,
    metrics: TileMetrics,
    cpos: (f32, f32),
    dropping: bool,
) -> bool {
    let canvas = layout_groups_canvas(
        &cfg.groups,
        avail_w,
        metrics,
        None,
        Some(GroupDragHint {
            group_index: d.group_idx,
            drag_y: d.drag_y,
        }),
    );

    let pitch = metrics.pitch();
    let ghost_left = cpos.0 - d.grab_offset.0;
    let ghost_cx = ghost_left + d.ghost_size.0 * 0.5;
    let ghost_right = ghost_left + d.ghost_size.0;
    let fy = (cpos.1 - d.grab_offset.1).max(0.0);
    let snapped_y = (fy / pitch).round() * pitch;
    let h = d.ghost_size.1;
    let stick = 8.0f32;

    let cur_col = cfg
        .groups
        .get(d.group_idx)
        .and_then(|g| g.column)
        .unwrap_or(d.orig_column as i32) as usize;

    let other_max_col = other_groups_max_column(&canvas, d.group_idx);
    let max_allowed_col = other_max_col.map(|m| m + 1).unwrap_or(0);

    // 1. 检查是否把分组拖到了最右已有列的右缘之外，准备新建一列（或松手时立即新建）
    if let Some(last_other_col) = other_max_col {
        let new_col = last_other_col + 1;
        let drag_col_w = cfg
            .groups
            .get(d.group_idx)
            .map(|g| metrics.group_column_width(g.effective_cells(metrics.group_cells)))
            .unwrap_or_else(|| metrics.group_column_width(metrics.group_cells));
        let last_col_x = canvas.col_x.get(last_other_col).copied().unwrap_or(0.0);
        let last_col_w = canvas
            .col_w
            .get(last_other_col)
            .copied()
            .unwrap_or(drag_col_w);
        let new_col_left = last_col_x + last_col_w;
        let last_content_right = (new_col_left - TileMetrics::GROUP_RIGHT_GAP).max(last_col_x);
        let screen_can_fit_new_col = new_col_left + drag_col_w <= max_avail_w + 4.0;

        // 只有在画布尚未自动扩出 new_col（即需要通过右缘触发扩宽窗口）时，走停顿 250ms / 松手建列逻辑
        if canvas.column_count <= new_col && screen_can_fit_new_col {
            // 鼠标推近/超出最右列右缘，或分组主体已明显探出最右列右侧（避免在最右列上下排序时误触）
            let past_right_edge = cpos.0 >= last_content_right - 16.0
                || (ghost_cx > last_col_x + last_col_w * 0.72
                    && ghost_right > last_content_right + 48.0);

            if past_right_edge {
                if dropping {
                    d.new_col_pending = None;
                    return promote_group_to_new_right_column(d, cfg, &canvas, max_avail_w, metrics);
                }
                if d.new_col_pending.is_none() {
                    d.new_col_pending = Some(Instant::now());
                } else if d
                    .new_col_pending
                    .is_some_and(|t| t.elapsed() >= GROUP_NEW_COL_DELAY)
                {
                    d.new_col_pending = None;
                    return promote_group_to_new_right_column(d, cfg, &canvas, max_avail_w, metrics);
                }
            } else {
                d.new_col_pending = None;
            }
        } else {
            d.new_col_pending = None;
        }
    } else {
        d.new_col_pending = None;
    }

    // 2. 计算当前鼠标命中的目标栏索引（含“刚扩建出新列后的防回弹迟滞”）
    let mut col = canvas.column_at(ghost_cx).min(max_allowed_col);
    if let Some(last_other_col) = other_max_col {
        let new_col = last_other_col + 1;
        if cur_col == new_col && new_col < canvas.column_count {
            let new_col_left = canvas.col_x[new_col];
            // 窗口刚向右扩出新列时鼠标通常仍停在原右边缘附近，只有明确向左拖回前栏内部才离开新列
            if col < new_col && ghost_cx >= new_col_left - 56.0 {
                col = new_col;
            }
        }
    }

    let col_bottom = canvas
        .groups
        .iter()
        .filter(|pg| pg.column == col && pg.group_index != d.group_idx)
        .map(|pg| pg.y + pg.height)
        .fold(0.0f32, f32::max);
    // 同时参考全局其他栏的最底端，避免较短栏内的分组无法拖到其他栏下方并触发滚屏
    let all_other_bottom = canvas
        .groups
        .iter()
        .filter(|pg| pg.group_index != d.group_idx)
        .map(|pg| pg.y + pg.height)
        .fold(0.0f32, f32::max);
    // 允许把分组放到本栏最后一个分组下方并留出间距（至多 GROUP_DROP_MAX_GAP_ROWS 行），
    // 而不是强制紧贴；本栏没有其他分组时仍置顶
    let has_others_in_col = canvas
        .groups
        .iter()
        .any(|pg| pg.column == col && pg.group_index != d.group_idx);
    let max_y = if has_others_in_col {
        col_bottom.max(all_other_bottom) + GROUP_DROP_MAX_GAP_ROWS * pitch
    } else {
        0.0
    };

    // 默认先把原栏其他分组恢复到拖动开始时的原始行
    let mut desired_rows: Vec<(usize, Option<i32>)> = d
        .orig_col_ranges
        .iter()
        .map(|&(gi, top, _)| {
            let orig = d
                .orig_rows
                .get(gi)
                .copied()
                .flatten()
                .unwrap_or((top / pitch).floor() as i32);
            (gi, Some(orig))
        })
        .collect();

    let target_y = if col == d.orig_column {
        let above: Vec<(usize, f32, f32)> = d
            .orig_col_ranges
            .iter()
            .copied()
            .filter(|&(_, top, _)| top < d.orig_y - 0.5)
            .collect();
        let below: Vec<(usize, f32, f32)> = d
            .orig_col_ranges
            .iter()
            .copied()
            .filter(|&(_, top, _)| top >= d.orig_y - 0.5)
            .collect();

        // 1. 向上越过上方某分组的中线（用影像顶部 fy 判定）
        let mut insert_above_y: Option<f32> = None;
        for &(ogi, top, bot) in &above {
            let _ = ogi;
            let mid = (top + bot) * 0.5;
            let threshold = if cur_col == col && d.drag_y <= top + 0.5 {
                mid + stick
            } else {
                mid - stick
            };
            if fy < threshold {
                insert_above_y = Some(top);
                break;
            }
        }

        let ty = if let Some(ay) = insert_above_y {
            ay
        } else {
            // 2. 向下越过下方某些分组的中线（用影像底部 fy + h 判定）
            let mut passed: Vec<(usize, f32, f32)> = Vec::new();
            for &(ogi, top, bot) in &below {
                let mid = (top + bot) * 0.5;
                let cur_o_y = canvas
                    .groups
                    .get(ogi)
                    .map(|pg| pg.y)
                    .unwrap_or(top);
                let already_shifted = cur_o_y < top - 0.5;
                let threshold = if already_shifted {
                    mid - stick
                } else {
                    mid + stick
                };
                if fy + h > threshold {
                    passed.push((ogi, top, bot));
                } else {
                    break;
                }
            }

            // 拖动分组在 lo 之下、rest（其下方分组的原始范围，自上而下）之上放置：
            // - 影像与下一个分组重叠超过半行：把它（及紧随其后、会被挤到的分组）一起向下推，
            //   这样紧挨的分组之间也能把拖动分组往下移一点；
            // - 否则拖动分组只能停在不会让下一个分组被“吸附”上移的位置（间距至少半行）。
            let place_above_rest =
                |lo: f32, rest: &[(usize, f32, f32)], desired_rows: &mut Vec<(usize, Option<i32>)>| -> f32 {
                    let y = snapped_y.max(lo);
                    let Some(&(_, ntop, _)) = rest.first() else {
                        return y;
                    };
                    if fy + h > ntop + pitch * 0.5 {
                        let y = y.max(((ntop - h) / pitch).ceil() * pitch).max(lo);
                        let mut cursor = y + h;
                        for &(ogi, top, bot) in rest {
                            if top >= cursor + pitch * 0.5 - 0.01 {
                                break;
                            }
                            if let Some(slot) = desired_rows.iter_mut().find(|(i, _)| *i == ogi) {
                                slot.1 = Some((cursor / pitch).floor().max(0.0) as i32);
                            }
                            cursor += bot - top;
                        }
                        y
                    } else if y + h > ntop - pitch * 0.5 {
                        (((ntop - pitch * 0.5 - h) / pitch).floor() * pitch).max(lo)
                    } else {
                        y
                    }
                };

            if !passed.is_empty() {
                let mut cursor = d.orig_y;
                for &(ogi, top, bot) in &passed {
                    if let Some(slot) = desired_rows.iter_mut().find(|(i, _)| *i == ogi) {
                        slot.1 = Some((cursor / pitch).floor().max(0.0) as i32);
                    }
                    cursor += bot - top;
                }
                place_above_rest(cursor, &below[passed.len()..], &mut desired_rows)
            } else {
                let min_y = above.last().map(|x| x.2).unwrap_or(0.0);
                place_above_rest(min_y, &below, &mut desired_rows)
            }
        };
        ty.clamp(0.0, max_y.max(0.0))
    } else {
        snap_cross_column_y(&canvas, d.group_idx, cur_col, d.drag_y, col, fy, snapped_y, h, max_y, stick)
    };

    let new_row = (target_y / pitch).floor().max(0.0) as i32;
    let mut changed = cur_col != col
        || cfg.groups[d.group_idx].row != Some(new_row)
        || (d.drag_y - target_y).abs() > 0.5;

    for (ogi, target_row) in desired_rows {
        if let Some(og) = cfg.groups.get_mut(ogi) {
            if og.row != target_row {
                og.row = target_row;
                changed = true;
            }
        }
    }

    if !changed {
        return false;
    }
    cfg.groups[d.group_idx].column = Some(col as i32);
    cfg.groups[d.group_idx].row = Some(new_row);
    d.drag_y = target_y;
    true
}

/// 跨栏拖动分组时的过中线换位判定（移植自 C# `SnapCrossColumnY`）
#[allow(clippy::too_many_arguments)]
fn snap_cross_column_y(
    canvas: &GroupsCanvasLayout,
    drag_gi: usize,
    cur_col: usize,
    cur_y: f32,
    col: usize,
    fy: f32,
    snapped_y: f32,
    h: f32,
    max_y: f32,
    stick: f32,
) -> f32 {
    let mut target_y = snapped_y.clamp(0.0, max_y);
    let others = canvas.other_groups_in_column(col, drag_gi);
    if others.is_empty() {
        return target_y;
    }

    for &(_, top, bot) in &others {
        if fy >= top && fy < bot {
            let mid = (top + bot) * 0.5;
            let threshold = if cur_col == col && (cur_y - top).abs() < 0.5 {
                mid + stick
            } else if cur_col == col && (cur_y - bot).abs() < 0.5 {
                mid - stick
            } else {
                mid
            };
            target_y = if fy < threshold { top } else { bot };
            return target_y.clamp(0.0, max_y);
        }
    }

    for (i, &(_, top, bot)) in others.iter().enumerate() {
        if fy < top && fy + h > top {
            let mid = (top + bot) * 0.5;
            if fy + h <= mid {
                let prev_bot = if i > 0 { others[i - 1].2 } else { 0.0 };
                if top - prev_bot >= h - 0.5 {
                    target_y = target_y.min(top - h);
                }
            }
            break;
        }
    }

    target_y.clamp(0.0, max_y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tile_drag_snap_and_rollback() {
        let mut cfg = AppConfig::default();
        let mut g = TileGroup::new("常用");
        g.tiles = vec![
            Tile::new_app("A", "a.exe", TileSize::Medium),
            Tile::new_app("B", "b.exe", TileSize::Medium),
            Tile::new_app("C", "c.exe", TileSize::Medium),
        ];
        cfg.groups = vec![g];
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();

        let pending = PendingDrag::Tile {
            group_idx: 0,
            tile_idx: 0,
            start_pos: (20.0, 20.0),
            grab_offset: (20.0, 20.0),
        };
        let mut drag = start_drag(pending, (20.0, 20.0), &mut cfg, 700.0, metrics).unwrap();

        // 拖到 B 的位置 (row=0, col=2)
        let target_x = 2.0 * pitch + 20.0;
        let target_y = TileMetrics::GROUP_HEADER_HEIGHT + 20.0;
        assert!(update_drag(
            &mut drag,
            &mut cfg,
            700.0,
            1400.0,
            metrics,
            (target_x, target_y),
            true,
            false
        ));
        assert_eq!(cfg.groups[0].tiles[0].col, Some(2));

        // 取消回滚后应完全回到 (0, 0)
        finish_drag(drag, &mut cfg, 700.0, metrics, false);
        assert_eq!(cfg.groups[0].tiles[0].col, None); // 回滚到原始快照
    }

    #[test]
    fn test_group_drag_cross_column_and_commit() {
        let mut cfg = AppConfig::default();
        let mut g1 = TileGroup::new("组1");
        g1.column = Some(0);
        g1.row = Some(0);
        g1.tiles.push(Tile::new_app("A", "a", TileSize::Medium));
        let mut g2 = TileGroup::new("组2");
        g2.column = Some(1);
        g2.row = Some(0);
        g2.tiles.push(Tile::new_app("B", "b", TileSize::Medium));
        cfg.groups = vec![g1, g2];

        let metrics = TileMetrics::from_config(&cfg);
        let col_w = metrics.group_column_width(metrics.group_cells);

        let pending = PendingDrag::Group {
            group_idx: 0,
            start_pos: (40.0, 16.0),
            grab_offset: (40.0, 16.0),
        };
        let mut drag = start_drag(pending, (40.0, 16.0), &mut cfg, 900.0, metrics).unwrap();

        // 把组1拖到第 2 栏（col=1）的顶部
        assert!(update_drag(
            &mut drag,
            &mut cfg,
            900.0,
            1400.0,
            metrics,
            (col_w + 50.0, 16.0),
            true,
            false
        ));
        assert_eq!(cfg.groups[0].column, Some(1));

        finish_drag(drag, &mut cfg, 900.0, metrics, true);
        assert_eq!(cfg.groups[0].column, Some(1));
    }

    #[test]
    fn test_group_drag_right_edge_creates_new_column() {
        let mut cfg = AppConfig::default();
        let mut g1 = TileGroup::new("组1");
        g1.column = Some(0);
        g1.row = Some(0);
        g1.tiles.push(Tile::new_app("A", "a", TileSize::Medium));
        let mut g2 = TileGroup::new("组2");
        g2.column = Some(1);
        g2.row = Some(0);
        g2.tiles.push(Tile::new_app("B", "b", TileSize::Medium));
        let mut g3 = TileGroup::new("组3");
        g3.column = Some(1);
        g3.row = Some(3);
        g3.tiles.push(Tile::new_app("C", "c", TileSize::Medium));
        cfg.groups = vec![g1, g2, g3];

        let metrics = TileMetrics::from_config(&cfg);
        let col_w = metrics.group_column_width(metrics.group_cells);
        // 当前画布刚好只容纳 2 列（0 和 1），但屏幕最大宽度可容纳 4 列
        let cur_avail_w = col_w * 2.0;
        let max_avail_w = col_w * 4.0;

        let pending = PendingDrag::Group {
            group_idx: 2,
            start_pos: (col_w + 100.0, 160.0),
            grab_offset: (100.0, 16.0),
        };
        let mut drag =
            start_drag(pending, (col_w + 100.0, 160.0), &mut cfg, cur_avail_w, metrics).unwrap();

        // 把组3拖到第 2 列右缘外并松手（dropping=true）应立即新建第 3 列（col=2）
        let right_edge_x = cur_avail_w - 10.0;
        assert!(update_drag(
            &mut drag,
            &mut cfg,
            cur_avail_w,
            max_avail_w,
            metrics,
            (right_edge_x, 20.0),
            true,
            true
        ));
        assert_eq!(cfg.groups[2].column, Some(2));
        assert_eq!(cfg.groups[2].row, Some(0));

        // 用扩展后的 3 列画布提交，col=2 应稳稳固化
        finish_drag(drag, &mut cfg, col_w * 3.0, metrics, true);
        assert_eq!(cfg.groups[2].column, Some(2));
    }

    #[test]
    fn test_group_drag_sole_last_col_does_not_spawn_empty_gap_col() {
        let mut cfg = AppConfig::default();
        let mut g1 = TileGroup::new("组1");
        g1.column = Some(0);
        g1.row = Some(0);
        g1.tiles.push(Tile::new_app("A", "a", TileSize::Medium));
        let mut g2 = TileGroup::new("组2");
        g2.column = Some(1);
        g2.row = Some(0);
        g2.tiles.push(Tile::new_app("B", "b", TileSize::Medium));
        cfg.groups = vec![g1, g2];

        let metrics = TileMetrics::from_config(&cfg);
        let col_w = metrics.group_column_width(metrics.group_cells);
        let cur_avail_w = col_w * 2.0;
        let max_avail_w = col_w * 4.0;

        // 组2是第 2 列唯一分组，再往右拖不应凭空产生空列跳到 col=2
        let pending = PendingDrag::Group {
            group_idx: 1,
            start_pos: (col_w + 100.0, 16.0),
            grab_offset: (100.0, 16.0),
        };
        let mut drag =
            start_drag(pending, (col_w + 100.0, 16.0), &mut cfg, cur_avail_w, metrics).unwrap();
        let _ = update_drag(
            &mut drag,
            &mut cfg,
            cur_avail_w,
            max_avail_w,
            metrics,
            (cur_avail_w + 60.0, 16.0),
            false,
            true,
        );
        assert_eq!(cfg.groups[1].column, Some(1));
    }

    #[test]
    fn test_widen_group_then_drag_back_shrinks_cells() {
        let mut cfg = AppConfig::default();
        let mut g = TileGroup::new("组1");
        g.cells = Some(8);
        let mut t1 = Tile::new_app("A", "a", TileSize::Medium);
        t1.row = Some(0);
        t1.col = Some(0);
        let mut t2 = Tile::new_app("B", "b", TileSize::Medium);
        t2.row = Some(0);
        t2.col = Some(6); // 位于第 4 个中磁贴位置（col=6..8）
        g.tiles = vec![t1, t2];
        cfg.groups = vec![g];

        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();

        let pending = PendingDrag::Tile {
            group_idx: 0,
            tile_idx: 1,
            start_pos: (6.0 * pitch + 20.0, TileMetrics::GROUP_HEADER_HEIGHT + 20.0),
            grab_offset: (20.0, 20.0),
        };
        let mut drag = start_drag(
            pending,
            (6.0 * pitch + 20.0, TileMetrics::GROUP_HEADER_HEIGHT + 20.0),
            &mut cfg,
            900.0,
            metrics,
        )
        .unwrap();

        // 把第 4 列的 B 拖回到第 2 列（col=2，在 6 格范围内）
        assert!(update_drag(
            &mut drag,
            &mut cfg,
            900.0,
            1400.0,
            metrics,
            (2.0 * pitch + 20.0, TileMetrics::GROUP_HEADER_HEIGHT + 20.0),
            true,
            false
        ));
        // 拖动期间分组应立即自动收回为默认 6 格宽
        assert_eq!(cfg.groups[0].cells, None);
    }

    #[test]
    fn test_drag_tile_out_empties_group_and_lifts_group_below() {
        let mut cfg = AppConfig::default();
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();
        let col_w = metrics.group_column_width(metrics.group_cells);
        let avail = col_w * 2.0 + 10.0;

        // 第 0 栏：G0（仅 1 个磁贴）在上、G1 在下；第 1 栏：G2
        let mk = |name: &str, col: i32| {
            let mut g = TileGroup::new(name);
            g.column = Some(col);
            g.tiles.push(Tile::new_app(name, name, TileSize::Medium));
            g
        };
        cfg.groups = vec![mk("G0", 0), mk("G1", 0), mk("G2", 1)];
        let before = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        assert!(before.groups[1].y > 0.0);

        // 把 G0 唯一的磁贴拖到 G2 的第 0 行第 2 列
        let start = (20.0, TileMetrics::GROUP_HEADER_HEIGHT + 20.0);
        let pending = PendingDrag::Tile {
            group_idx: 0,
            tile_idx: 0,
            start_pos: start,
            grab_offset: (20.0, 20.0),
        };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        let target = (col_w + 2.0 * pitch + 20.0, TileMetrics::GROUP_HEADER_HEIGHT + 20.0);
        update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, target, true, false);
        finish_drag(drag, &mut cfg, avail, metrics, true);

        // G0 被拖空后移除，G1 应上移到第 0 栏顶部
        assert_eq!(cfg.groups.len(), 2);
        assert_eq!(cfg.groups[0].name, "G1");
        assert_eq!(cfg.groups[1].tiles.len(), 2);
        let fin = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        assert!(fin.groups[0].y.abs() < 0.5, "G1 未上移：y = {}", fin.groups[0].y);
    }

    #[test]
    fn test_group_drag_to_other_column_lifts_old_column() {
        let mut cfg = AppConfig::default();
        let mk = |name: &str, col: i32| {
            let mut g = TileGroup::new(name);
            g.column = Some(col);
            g.tiles.push(Tile::new_app(name, name, TileSize::Medium));
            g
        };
        // 第 0 栏：G0 在上、G1 在下；第 1 栏：G2
        cfg.groups = vec![mk("G0", 0), mk("G1", 0), mk("G2", 1)];
        let metrics = TileMetrics::from_config(&cfg);
        let col_w = metrics.group_column_width(metrics.group_cells);
        let avail = 900.0;

        let pending = PendingDrag::Group {
            group_idx: 0,
            start_pos: (40.0, 16.0),
            grab_offset: (40.0, 16.0),
        };
        let mut drag = start_drag(pending, (40.0, 16.0), &mut cfg, avail, metrics).unwrap();
        // 把 G0 拖到第 1 栏顶部
        update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, (col_w + 50.0, 16.0), true, false);
        finish_drag(drag, &mut cfg, avail, metrics, true);

        assert_eq!(cfg.groups[0].column, Some(1));
        let fin = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        // G1 应上移到第 0 栏顶部；G0、G2 在第 1 栏上下紧挨
        assert_eq!(fin.groups[1].column, 0);
        assert!(fin.groups[1].y.abs() < 0.5, "G1 未上移：y = {}", fin.groups[1].y);
        assert_eq!(fin.groups[0].column, 1);
        assert_eq!(fin.groups[2].column, 1);
    }

    /// 返回某栏中自上而下的分组名称
    fn names_in_column(cfg: &AppConfig, avail: f32, metrics: TileMetrics, col: usize) -> Vec<String> {
        let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        let mut v: Vec<_> = c.groups.iter().filter(|p| p.column == col).collect();
        v.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
        v.iter().map(|p| cfg.groups[p.group_index].name.clone()).collect()
    }

    fn medium_group(name: &str, col: i32) -> TileGroup {
        let mut g = TileGroup::new(name);
        g.column = Some(col);
        g.tiles.push(Tile::new_app(name, name, TileSize::Medium));
        g
    }

    /// 紧挨堆叠的分组顶边不在网格上，拖动分组仍应能插入两者之间（跨栏）
    #[test]
    fn test_group_drag_insert_between_adjacent_groups_cross_column() {
        let mut cfg = AppConfig::default();
        cfg.groups = vec![medium_group("A", 0), medium_group("B", 0), medium_group("X", 1)];
        let metrics = TileMetrics::from_config(&cfg);
        let col_w = metrics.group_column_width(metrics.group_cells);
        let avail = 900.0;
        let b_top = layout_groups_canvas(&cfg.groups, avail, metrics, None, None).groups[1].y;
        assert!((b_top / metrics.pitch()).fract() > 0.01, "前提：B 顶边不在网格上");

        let start = (col_w + 40.0, 16.0);
        let pending = PendingDrag::Group { group_idx: 2, start_pos: start, grab_offset: (40.0, 16.0) };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        // 影像顶边落在 B 的上半部分 → 插到 B 上方
        for step in 1..=6 {
            let y = 16.0 + (b_top + 10.0) * step as f32 / 6.0;
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, (40.0, y), true, false);
        }
        finish_drag(drag, &mut cfg, avail, metrics, true);
        assert_eq!(names_in_column(&cfg, avail, metrics, 0), ["A", "X", "B"]);
    }

    /// 拖到某栏最后一个分组下方并留出间距时，应保留间距而非强制紧贴
    #[test]
    fn test_group_drag_keeps_gap_below_last_group() {
        let mut cfg = AppConfig::default();
        cfg.groups = vec![medium_group("A", 0), medium_group("X", 1)];
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();
        let col_w = metrics.group_column_width(metrics.group_cells);
        let avail = 900.0;
        let a_bottom = {
            let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
            c.groups[0].y + c.groups[0].height
        };

        let start = (col_w + 40.0, 16.0);
        let pending = PendingDrag::Group { group_idx: 1, start_pos: start, grab_offset: (40.0, 16.0) };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        // 影像顶边放在 A 底边下方约 2 行处
        let drop_y = 16.0 + a_bottom + 2.0 * pitch;
        for step in 1..=6 {
            let y = 16.0 + (drop_y - 16.0) * step as f32 / 6.0;
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, (40.0, y), true, false);
        }
        finish_drag(drag, &mut cfg, avail, metrics, true);

        let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        assert_eq!(c.groups[1].column, 0);
        let gap = c.groups[1].y - a_bottom;
        assert!(gap >= pitch - 0.5, "间距被吞掉：gap = {gap}");
    }

    /// 同栏内把最下方分组拖到两个紧挨分组之间
    #[test]
    fn test_group_drag_insert_between_adjacent_groups_same_column() {
        let mut cfg = AppConfig::default();
        cfg.groups = vec![medium_group("A", 0), medium_group("B", 0), medium_group("C", 0)];
        let metrics = TileMetrics::from_config(&cfg);
        let avail = 900.0;
        let c0 = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        let (b_top, c_top) = (c0.groups[1].y, c0.groups[2].y);

        let start = (40.0, c_top + 16.0);
        let pending = PendingDrag::Group { group_idx: 2, start_pos: start, grab_offset: (40.0, 16.0) };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        for step in 1..=6 {
            let y = c_top + 16.0 - (c_top - b_top - 10.0) * step as f32 / 6.0;
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, (40.0, y), true, false);
        }
        finish_drag(drag, &mut cfg, avail, metrics, true);
        assert_eq!(names_in_column(&cfg, avail, metrics, 0), ["A", "C", "B"]);
    }

    /// 同栏三个分组，拖动中间分组 B 向下 `rows` 行后松手，返回 (A, B, C) 的最终 y 与 pitch
    fn drag_middle_down(gap_c_rows: i32, rows: f32) -> ([f32; 3], f32) {
        let mut cfg = AppConfig::default();
        cfg.groups = vec![medium_group("A", 0), medium_group("B", 0), medium_group("C", 0)];
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();
        let avail = 900.0;
        let c0 = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        for pg in &c0.groups {
            cfg.groups[pg.group_index].row = Some(pg.layout_row);
        }
        if gap_c_rows > 0 {
            cfg.groups[2].row = Some((c0.groups[2].y / pitch).ceil() as i32 + gap_c_rows);
        }
        let b_top = layout_groups_canvas(&cfg.groups, avail, metrics, None, None).groups[1].y;
        let start = (40.0, b_top + 16.0);
        let pending = PendingDrag::Group { group_idx: 1, start_pos: start, grab_offset: (40.0, 16.0) };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        let steps = (rows * 4.0).ceil() as i32;
        for k in 1..=steps {
            let y = start.1 + rows * pitch * k as f32 / steps as f32;
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, (40.0, y), true, false);
        }
        finish_drag(drag, &mut cfg, avail, metrics, true);
        let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        ([c.groups[0].y, c.groups[1].y, c.groups[2].y], pitch)
    }

    /// 三个紧挨分组，中间分组向下移一行：应与上方拉开间距，并把下方分组一起推下去
    #[test]
    fn test_group_drag_middle_down_pushes_adjacent_below() {
        let (before, _) = drag_middle_down(0, 0.0);
        let ([_, b, c], pitch) = drag_middle_down(0, 1.0);
        assert!(b > before[1] + 0.5, "B 未下移：{b} vs {}", before[1]);
        assert!(c > before[2] + 0.5, "C 未被推下：{c} vs {}", before[2]);
        assert!(c > b, "顺序错乱");
        let _ = pitch;
    }

    /// 下方分组与中间分组之间有空隙时，向下拖动中间分组接近它，它不应被吸附上移
    #[test]
    fn test_group_drag_middle_down_does_not_pull_up_group_below() {
        let (before, _) = drag_middle_down(2, 0.0);
        for rows in [1.0, 1.5, 2.0, 2.5, 3.0] {
            let ([_, b, c], _) = drag_middle_down(2, rows);
            assert!(c >= before[2] - 0.5, "下移 {rows} 行时 C 被吸附上移：{c} < {}", before[2]);
            assert!(b < c, "顺序错乱");
        }
    }

    /// 磁贴拖到空白处新建分组时，新分组的首个磁贴应落在拖动图标所在格子附近（不因标题栏整体偏下）
    #[test]
    fn test_tile_drag_new_group_aligns_tile_with_ghost() {
        let base = {
            let mut cfg = AppConfig::default();
            let mut g0 = medium_group("G0", 0);
            g0.tiles.push(Tile::new_app("G0b", "g0b", TileSize::Medium));
            cfg.groups = vec![g0, medium_group("G2", 1)];
            cfg
        };
        let metrics = TileMetrics::from_config(&base);
        let pitch = metrics.pitch();
        let col_w = metrics.group_column_width(metrics.group_cells);
        let avail = col_w * 2.0 + 10.0;
        let c0 = layout_groups_canvas(&base.groups, avail, metrics, None, None);
        let g2_bottom = c0.groups[1].y + c0.groups[1].height;
        let g0_tile = c0.groups[0].tile_layout.tiles[1].clone();

        for k in 0..8 {
            let mut cfg = base.clone();
            let ghost_top = g2_bottom + TileMetrics::GROUP_HEADER_HEIGHT + pitch * (0.5 + k as f32 * 0.25);
            let start = (g0_tile.x + 20.0, TileMetrics::GROUP_HEADER_HEIGHT + g0_tile.y + 20.0);
            let pending = PendingDrag::Tile { group_idx: 0, tile_idx: 1, start_pos: start, grab_offset: (20.0, 20.0) };
            let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
            let target = (col_w + 40.0, ghost_top + 20.0);
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, target, true, false);
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, target, true, true);
            finish_drag(drag, &mut cfg, avail, metrics, true);

            let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
            let ng = c.groups.iter().find(|p| cfg.groups[p.group_index].name == tr::new_group()).expect("未新建分组");
            assert_eq!(ng.column, 1);
            let tile_top = ng.y + TileMetrics::GROUP_HEADER_HEIGHT;
            assert!(
                // 可放位置受网格与“紧贴上方分组”规则限制，相邻两个可放位置最多相差约 1.5 行
                (tile_top - ghost_top).abs() <= pitch * 0.75 + 1.0,
                "k={k}: 新分组磁贴顶边 {tile_top} 与拖动图标顶边 {ghost_top} 偏差过大"
            );
        }
    }

    /// 向下拖出分组触发新建分组：创建那一帧磁贴就应落在图标所在列，之后不再跳动（不先放到最左再移过去）
    #[test]
    fn test_tile_drag_new_group_starts_at_ghost_column_without_jump() {
        let mut cfg = AppConfig::default();
        let mk = |name: &str, col: i32, n: usize| {
            let mut g = TileGroup::new(name);
            g.column = Some(col);
            for k in 0..n {
                let t = format!("{name}{k}");
                g.tiles.push(Tile::new_app(&t, &t, TileSize::Medium));
            }
            g
        };
        cfg.groups = vec![mk("E", 0, 6), mk("S", 0, 2)];
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();
        let avail = 900.0;
        let c0 = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        let s = &c0.groups[1];
        let t1 = &s.tile_layout.tiles[1]; // 第 2 列格（col = 2）
        let start = (s.x + t1.x + 20.0, s.y + TileMetrics::GROUP_HEADER_HEIGHT + t1.y + 20.0);
        let pending = PendingDrag::Tile { group_idx: 1, tile_idx: 1, start_pos: start, grab_offset: (20.0, 20.0) };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();

        let mut seen: Vec<(i32, Option<i32>, f32)> = Vec::new(); // (帧, 磁贴列, 新分组 y)
        for k in 1..=30 {
            let pos = (start.0, start.1 + k as f32 * pitch * 0.15);
            if k == 20 {
                std::thread::sleep(EMPTY_HOVER_DELAY + Duration::from_millis(50));
            }
            update_drag(&mut drag, &mut cfg, avail, 1400.0, metrics, pos, true, false);
            if let Some(gi) = cfg.groups.iter().position(|g| g.name == tr::new_group()) {
                let c = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
                seen.push((k, cfg.groups[gi].tiles[0].col, c.groups[gi].y));
            }
        }
        assert!(!seen.is_empty(), "未新建分组");
        assert_eq!(seen[0].1, Some(2), "新分组创建时磁贴应在图标所在列：{seen:?}");
        // 创建后紧接着的几帧（鼠标仅小幅下移）磁贴列与分组位置都不应变化
        for w in seen.iter().take(4) {
            assert_eq!(w.1, seen[0].1, "磁贴列跳动：{seen:?}");
            assert!((w.2 - seen[0].2).abs() < 0.5, "新分组位置跳动：{seen:?}");
        }
    }

    /// 较短栏内的分组向下拖动时，不应被本栏较矮的分组卡在半空，应允许继续拖到全局最底部分组下方
    #[test]
    fn test_group_drag_down_beyond_taller_column_bottom() {
        let mut cfg = AppConfig::default();
        // 第 0 栏很长（3 个分组堆叠），第 1 栏较短（1 个上方分组 + 1 个待向下拖动的分组）
        let mut tall = TileGroup::new("Tall");
        tall.column = Some(0);
        for i in 0..12 {
            tall.tiles.push(Tile::new_app(format!("T{i}"), format!("t{i}.exe"), TileSize::Medium));
        }
        cfg.groups = vec![tall, medium_group("Top", 1), medium_group("Mover", 1)];
        let metrics = TileMetrics::from_config(&cfg);
        let pitch = metrics.pitch();
        let avail = 900.0;
        let c0 = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        let tall_bottom = c0.groups[0].y + c0.groups[0].height;
        let mover = &c0.groups[2];

        let start = (mover.x + 40.0, mover.y + 16.0);
        let pending = PendingDrag::Group {
            group_idx: 2,
            start_pos: start,
            grab_offset: (40.0, 16.0),
        };
        let mut drag = start_drag(pending, start, &mut cfg, avail, metrics).unwrap();
        // 拖到第 0 栏最底端再往下 3 行处
        let target_cursor_y = 16.0 + tall_bottom + 3.0 * pitch;
        update_drag(
            &mut drag,
            &mut cfg,
            avail,
            1400.0,
            metrics,
            (mover.x + 40.0, target_cursor_y),
            true,
            false,
        );
        finish_drag(drag, &mut cfg, avail, metrics, true);

        let c1 = layout_groups_canvas(&cfg.groups, avail, metrics, None, None);
        assert_eq!(c1.groups[2].column, 1);
        assert!(
            c1.groups[2].y >= tall_bottom + 2.0 * pitch - 0.5,
            "分组未能拖过较长栏底部：y = {}, tall_bottom = {}",
            c1.groups[2].y,
            tall_bottom
        );
    }
}
