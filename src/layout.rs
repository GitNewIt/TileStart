//! Win10 风格磁贴与分组排布引擎（纯算法，与 UI 框架解耦）
//!
//! 移植自 C# 版 `TilePanel` 与 `GroupsPanel`：
//! - 磁贴以小磁贴（1×1）为最小定位单位，列数由分组宽度决定（6 或 8 格）
//! - 有保存坐标 (Row, Col) 的磁贴优先放在目标位，被占时下推（同行拖拽时顺移，跨行拖拽时支持交换让位）
//! - 无坐标的新磁贴按首次适配填入最前空位
//! - 分组按可用宽度分成多栏，每栏纵向堆叠，并支持拖拽分组时的实时像素占位与让位

use crate::config::{Tile, TileGroup, TileMetrics};

/// 单个磁贴排布结果
#[derive(Debug, Clone, Copy)]
pub struct PlacedTile {
    /// 在 `TileGroup::tiles` 中的索引
    pub tile_index: usize,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 单个分组内的磁贴网格排布结果
#[derive(Debug, Clone)]
pub struct GroupTileLayout {
    pub cols: usize,
    pub total_rows: usize,
    /// 除正在拖动磁贴之外其余磁贴占据的总行数（防止占位自身撑高分组影响下方判定）
    pub other_rows: usize,
    pub width: f32,
    pub height: f32,
    pub tiles: Vec<PlacedTile>,
}

/// 拖拽磁贴时的实时布局上下文（同行顺移 + 跨行交换让位）
#[derive(Debug, Clone, Copy)]
pub struct DragTileHint {
    /// 正在被拖动的磁贴在当前分组中的索引
    pub tile_index: usize,
    /// 拖动起始行（仅在同一分组内拖动时有效）
    pub origin_row: Option<usize>,
    /// 拖动起始列（仅在同一分组内拖动时有效）
    pub origin_col: Option<usize>,
    /// 跨行交换目标：(被交换磁贴在当前分组的索引, 让位到的行, 让位到的列)
    pub swap_target: Option<(usize, usize, usize)>,
}

/// 拖拽分组时的实时布局上下文（优先按像素 Y 占位，其余同栏分组避让）
#[derive(Debug, Clone, Copy)]
pub struct GroupDragHint {
    pub group_index: usize,
    pub drag_y: f32,
}

/// 计算一个分组内所有磁贴的网格坐标与像素矩形
pub fn layout_group_tiles(
    tiles: &[Tile],
    cols: usize,
    metrics: TileMetrics,
    drag: Option<DragTileHint>,
) -> GroupTileLayout {
    let cols = cols.max(4);
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let mut max_row: usize = 0;
    let mut other_rows: usize = 0;

    let is_free = |occ: &[Vec<bool>], r: usize, c: usize, rs: usize, cs: usize| -> bool {
        if c + cs > cols {
            return false;
        }
        for y in r..(r + rs) {
            if let Some(row_bits) = occ.get(y) {
                for x in c..(c + cs) {
                    if row_bits[x] {
                        return false;
                    }
                }
            }
        }
        true
    };

    let mark = |occ: &mut Vec<Vec<bool>>, r: usize, c: usize, rs: usize, cs: usize| {
        while occ.len() < r + rs {
            occ.push(vec![false; cols]);
        }
        for y in r..(r + rs) {
            for x in c..(c + cs) {
                occ[y][x] = true;
            }
        }
    };

    // 获取磁贴在本帧排布中的期望坐标（若正作为跨行交换目标，则优先让位到拖动起点）
    let effective_pos = |idx: usize, t: &Tile| -> Option<(usize, usize)> {
        if let Some(d) = drag {
            if let Some((swap_idx, sr, sc)) = d.swap_target {
                if swap_idx == idx {
                    return Some((sr, sc));
                }
            }
        }
        match (t.row, t.col) {
            (Some(r), Some(c)) => Some((r.max(0) as usize, c.max(0) as usize)),
            _ => None,
        }
    };

    // 同一行内移动判定：被拖磁贴起点与当前目标在同一行，则其间的同行同高磁贴顺移而非被推到下方
    let drag_info = drag.and_then(|d| {
        let t = tiles.get(d.tile_index)?;
        let dr = t.row?.max(0) as usize;
        let dc = t.col?.max(0) as usize;
        let drs = t.size.row_span();
        let dcs = t.size.col_span().min(cols);
        let same_row = d.origin_row == Some(dr);
        Some((d.tile_index, dr, dc, drs, dcs, same_row, d.origin_col))
    });

    let target_col = |idx: usize, t: &Tile, row: usize, col: usize| -> usize {
        if drag.and_then(|d| d.swap_target).is_some_and(|(si, _, _)| si == idx) {
            return col;
        }
        let Some((_, dr, dc, drs, dcs, same_row, Some(oc))) = drag_info else {
            return col;
        };
        if !same_row || row != dr || t.size.row_span() != drs || oc == dc {
            return col;
        }
        if dc < oc && col >= dc && col < oc {
            col + dcs
        } else if dc > oc && col > oc && col < dc + dcs {
            col.saturating_sub(dcs)
        } else {
            col
        }
    };

    // 排序优先级：0 = 正在拖动的磁贴；1 = 被跨行交换让位的磁贴；2 = 有固定坐标的磁贴；3 = 无坐标（首次适配）
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    order.sort_by_key(|&idx| {
        let t = &tiles[idx];
        let is_drag = drag.is_some_and(|d| d.tile_index == idx);
        let is_swap = drag
            .and_then(|d| d.swap_target)
            .is_some_and(|(si, _, _)| si == idx);
        let pos = effective_pos(idx, t);
        let rank = if pos.is_some() {
            if is_drag {
                0
            } else if is_swap {
                1
            } else {
                2
            }
        } else {
            3
        };
        let (sort_row, sort_col) = match pos {
            Some((r, c)) if rank == 2 => (r, target_col(idx, t, r, c)),
            Some((r, c)) => (r, c),
            None => (0, 0),
        };
        (rank, sort_row, sort_col, idx)
    });

    let mut placed = Vec::with_capacity(tiles.len());
    let pitch = metrics.pitch();

    for idx in order {
        let t = &tiles[idx];
        let cs = t.size.col_span().min(cols);
        let rs = t.size.row_span();
        let is_drag = drag.is_some_and(|d| d.tile_index == idx);

        let (pr, pc) = if let Some((row, col0)) = effective_pos(idx, t) {
            if col0 + cs <= cols {
                let mut r = row;
                let mut c = if is_drag {
                    col0
                } else {
                    target_col(idx, t, row, col0).min(cols - cs)
                };
                // 拖动中被占位时先尝试在同一行向右顺移，放不下再向下推
                if !is_free(&occ, r, c, rs, cs) && drag.is_some() && !is_drag {
                    for cc in (c + 1)..=(cols - cs) {
                        if is_free(&occ, r, cc, rs, cs) {
                            c = cc;
                            break;
                        }
                    }
                }
                while !is_free(&occ, r, c, rs, cs) {
                    r += 1;
                }
                (r, c)
            } else {
                first_fit(&occ, cols, rs, cs, is_free)
            }
        } else {
            first_fit(&occ, cols, rs, cs, is_free)
        };

        mark(&mut occ, pr, pc, rs, cs);
        max_row = max_row.max(pr + rs);
        if !is_drag {
            other_rows = other_rows.max(pr + rs);
        }

        placed.push(PlacedTile {
            tile_index: idx,
            row: pr,
            col: pc,
            row_span: rs,
            col_span: cs,
            x: pc as f32 * pitch,
            y: pr as f32 * pitch,
            width: cs as f32 * pitch - metrics.gap,
            height: rs as f32 * pitch - metrics.gap,
        });
    }

    // 按原始顺序排回，便于渲染时稳定索引
    placed.sort_by_key(|p| p.tile_index);

    // 空分组保留至少 2 行高度方便拖入
    let min_rows = if tiles.is_empty() { 2 } else { max_row };
    GroupTileLayout {
        cols,
        total_rows: max_row,
        other_rows,
        width: cols as f32 * pitch - metrics.gap,
        height: (min_rows as f32 * pitch - metrics.gap).max(0.0),
        tiles: placed,
    }
}

fn first_fit<F>(occ: &[Vec<bool>], cols: usize, rs: usize, cs: usize, is_free: F) -> (usize, usize)
where
    F: Fn(&[Vec<bool>], usize, usize, usize, usize) -> bool,
{
    for r in 0.. {
        for c in 0..=(cols - cs) {
            if is_free(occ, r, c, rs, cs) {
                return (r, c);
            }
        }
    }
    (0, 0)
}

/// 拖动放下后自动压缩分组中完全空白的整行，让下方磁贴自然上移（对齐 C# `CompactEmptyRows`）
pub fn compact_empty_rows(group: &mut TileGroup, default_cells: usize, metrics: TileMetrics) -> bool {
    if group.tiles.is_empty() {
        return false;
    }
    let cols = group.effective_cells(default_cells);
    let layout = layout_group_tiles(&group.tiles, cols, metrics, None);
    let total_rows = layout.total_rows;
    if total_rows == 0 {
        return false;
    }

    let mut row_used = vec![false; total_rows];
    for pt in &layout.tiles {
        for r in pt.row..(pt.row + pt.row_span).min(total_rows) {
            row_used[r] = true;
        }
    }

    // 计算每一行上方存在多少个完全空行
    let mut empty_above = vec![0usize; total_rows];
    let mut empties = 0usize;
    for r in 0..total_rows {
        empty_above[r] = empties;
        if !row_used[r] {
            empties += 1;
        }
    }
    if empties == 0 {
        return false;
    }

    let mut changed = false;
    for pt in &layout.tiles {
        let shift = empty_above[pt.row];
        let new_r = (pt.row - shift) as i32;
        let t = &mut group.tiles[pt.tile_index];
        if t.row != Some(new_r) || t.col != Some(pt.col as i32) {
            t.row = Some(new_r);
            t.col = Some(pt.col as i32);
            changed = true;
        }
    }
    changed
}

/// 分组变矮（如取消固定后压缩了空行）时，让同一栏中位于其下方的分组随之上移相同行数，
/// 保持分组间原有的间隔。`before` / `after` 为变更前后用同一可用宽度计算的画布排布，
/// 两者分组数量须一致；返回是否有分组坐标被修改。
pub fn lift_groups_below_shrunk(
    before: &GroupsCanvasLayout,
    after: &GroupsCanvasLayout,
    groups: &mut [TileGroup],
    pitch: f32,
) -> bool {
    if before.groups.len() != after.groups.len() {
        return false;
    }
    lift_groups_after_change(before, after, groups, pitch, Some)
}

/// 分组变矮或被删除后，让同一栏中位于其下方的分组上移相应行数（保持原有间隔）。
///
/// `index_map` 把变更前的分组索引映射到变更后 `groups` 中的索引，返回 `None` 表示该分组已被删除
/// （视为高度变为 0，其下方分组上移它原本占据的全部行数）；变更后换到其他栏的分组同样按离开本栏处理。
pub fn lift_groups_after_change(
    before: &GroupsCanvasLayout,
    after: &GroupsCanvasLayout,
    groups: &mut [TileGroup],
    pitch: f32,
    index_map: impl Fn(usize) -> Option<usize>,
) -> bool {
    if pitch <= 0.0 {
        return false;
    }
    let mut changed = false;
    for col in 0..before.column_count {
        let mut in_col: Vec<&PlacedGroup> =
            before.groups.iter().filter(|pg| pg.column == col).collect();
        in_col.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));

        // 自上而下累计上方各分组缩减的行数
        let mut lift_rows: i32 = 0;
        for old in in_col {
            // 被拖到其他栏的分组在本栏中视同删除：高度按 0 计，且不改动它的新坐标
            let new_idx = index_map(old.group_index).filter(|&ni| {
                after
                    .groups
                    .iter()
                    .find(|pg| pg.group_index == ni)
                    .is_some_and(|pg| pg.column == col)
            });
            let new_height = new_idx
                .and_then(|ni| after.groups.iter().find(|pg| pg.group_index == ni))
                .map(|pg| pg.height);
            if let Some(ni) = new_idx {
                if lift_rows > 0 {
                    if let Some(g) = groups.get_mut(ni) {
                        let new_row = (old.layout_row - lift_rows).max(0);
                        if g.row != Some(new_row) || g.column != Some(col as i32) {
                            g.row = Some(new_row);
                            g.column = Some(col as i32);
                            changed = true;
                        }
                    }
                }
            }
            // 已删除的分组按高度 0 计算；四舍五入多算的部分会被逐栏堆叠自动吸收，不会造成重叠
            let shrink = ((old.height - new_height.unwrap_or(0.0)) / pitch).round() as i32;
            lift_rows += shrink.max(0);
        }
    }
    changed
}

/// 检查所有加宽到 8 格的分组：若其中不再有任何磁贴越过默认 6 格边界，自动收窄回默认宽度
pub fn normalize_group_widths(groups: &mut [TileGroup], default_cells: usize, metrics: TileMetrics) -> bool {
    let mut changed = false;
    for g in groups {
        if g.cells.is_some_and(|c| c as usize > default_cells) {
            let cols = g.effective_cells(default_cells);
            let tl = layout_group_tiles(&g.tiles, cols, metrics, None);
            let needs_wide = tl.tiles.iter().any(|pt| pt.col + pt.col_span > default_cells);
            if !needs_wide {
                g.cells = None;
                changed = true;
            }
        }
    }
    changed
}

/// 单个分组在多栏画布中的排布结果
#[derive(Debug, Clone)]
pub struct PlacedGroup {
    pub group_index: usize,
    pub column: usize,
    pub layout_row: i32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub tile_layout: GroupTileLayout,
}

/// 磁贴区最多排布的栏数
const MAX_COLUMNS: usize = 17;

/// 整个磁贴区的多栏分组排布结果
#[derive(Debug, Clone)]
pub struct GroupsCanvasLayout {
    pub column_count: usize,
    pub col_x: Vec<f32>,
    pub col_w: Vec<f32>,
    pub total_width: f32,
    pub total_height: f32,
    pub groups: Vec<PlacedGroup>,
}

impl GroupsCanvasLayout {
    /// 根据画布 X 坐标查找所在栏索引（与 C# `GroupsPanel.ColumnAt` 对齐）
    pub fn column_at(&self, x: f32) -> usize {
        if self.column_count == 0 {
            return 0;
        }
        for k in 0..self.column_count {
            if x < self.col_x[k] + self.col_w[k] {
                return k;
            }
        }
        self.column_count - 1
    }

    /// 获取某栏内除指定分组外所有其他分组的 `(group_index, top, bottom)` 区间，按 Top 升序
    pub fn other_groups_in_column(&self, col: usize, except: usize) -> Vec<(usize, f32, f32)> {
        let mut list: Vec<(usize, f32, f32)> = self
            .groups
            .iter()
            .filter(|pg| pg.column == col && pg.group_index != except)
            .map(|pg| (pg.group_index, pg.y, pg.y + pg.height))
            .collect();
        list.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        list
    }

    /// 右下角的分组：最右一个有分组的栏中位置最靠下的那个（没有任何分组时返回 `None`）
    ///
    /// 它下方没有其他分组，新磁贴追加进去即使撑高分组，也不会挤动别的分组。
    pub fn bottom_right_group(&self) -> Option<usize> {
        self.groups
            .iter()
            .max_by(|a, b| a.column.cmp(&b.column).then(a.y.total_cmp(&b.y)))
            .map(|pg| pg.group_index)
    }
}


/// 把 `new_tiles` 追加到分组末尾：先按当前排布固定已有磁贴位置，
/// 再从已有磁贴最后一行的下一行开始按顺序从左到右、自上而下放入（不回填前面行的空缺）。
pub fn append_tiles_after_last_row(
    group: &mut TileGroup,
    new_tiles: Vec<Tile>,
    default_cells: usize,
    metrics: TileMetrics,
) {
    if new_tiles.is_empty() {
        return;
    }
    let cols = group.effective_cells(default_cells).max(4);
    let existing = layout_group_tiles(&group.tiles, cols, metrics, None);
    let mut start_row = 0usize;
    for pt in &existing.tiles {
        if let Some(t) = group.tiles.get_mut(pt.tile_index) {
            t.row = Some(pt.row as i32);
            t.col = Some(pt.col as i32);
        }
        start_row = start_row.max(pt.row + pt.row_span);
    }

    // 新区域的占用表（行相对 start_row），游标只前进不后退，保证顺序且不回填
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let (mut cur_r, mut cur_c) = (0usize, 0usize);
    for mut t in new_tiles {
        let rs = t.size.row_span().max(1);
        let cs = t.size.col_span().clamp(1, cols);
        let fits = |occ: &Vec<Vec<bool>>, r: usize, c: usize| {
            c + cs <= cols
                && (r..r + rs).all(|y| occ.get(y).is_none_or(|row| (c..c + cs).all(|x| !row[x])))
        };
        let (mut r, mut c) = (cur_r, cur_c);
        while !fits(&occ, r, c) {
            c += 1;
            if c + cs > cols {
                c = 0;
                r += 1;
            }
        }
        while occ.len() < r + rs {
            occ.push(vec![false; cols]);
        }
        for row in occ.iter_mut().skip(r).take(rs) {
            for cell in row.iter_mut().skip(c).take(cs) {
                *cell = true;
            }
        }
        t.row = Some((start_row + r) as i32);
        t.col = Some(c as i32);
        cur_r = r;
        cur_c = c + cs;
        if cur_c >= cols {
            cur_r += 1;
            cur_c = 0;
        }
        group.tiles.push(t);
    }
}

/// 每栏的自然宽度：取栏内最宽分组的宽度，且不小于默认栏宽（分组可单独加宽，各栏宽度不一定相同）
pub fn natural_column_widths(groups: &[TileGroup], metrics: TileMetrics) -> Vec<f32> {
    let natural_col = |g: &TileGroup, idx: usize| g.column.map_or(idx, |c| c.max(0) as usize);
    let count = groups
        .iter()
        .enumerate()
        .map(|(i, g)| natural_col(g, i) + 1)
        .max()
        .unwrap_or(1);
    let mut widths = vec![metrics.group_column_width(metrics.group_cells); count];
    for (i, g) in groups.iter().enumerate() {
        let slot = &mut widths[natural_col(g, i)];
        *slot = slot.max(metrics.group_column_width(g.effective_cells(metrics.group_cells)));
    }
    widths
}

/// 只显示 `col_count` 栏时分组所在的栏：放不下的栏并入最后一栏，未指定栏位的分组轮流分配
fn column_of_group(group: &TileGroup, idx: usize, col_count: usize) -> usize {
    match group.column {
        Some(c) => (c.max(0) as usize).min(col_count - 1),
        None => idx % col_count,
    }
}

/// 只显示 `col_count` 栏时各栏的实际宽度。
/// 栏数少于自然栏数时，被并入的加宽分组会撑宽所在栏；多出的空栏使用默认栏宽。
fn column_widths_for_count(
    groups: &[TileGroup],
    metrics: TileMetrics,
    col_count: usize,
) -> Vec<f32> {
    let mut widths = natural_column_widths(groups, metrics);
    widths.resize(col_count, metrics.group_column_width(metrics.group_cells));
    for (i, g) in groups.iter().enumerate() {
        let slot = &mut widths[column_of_group(g, i, col_count)];
        *slot = slot.max(metrics.group_column_width(g.effective_cells(metrics.group_cells)));
    }
    widths
}

/// 手动缩放窗口时，将磁贴区宽度贴齐到最接近的整栏总宽。
/// 必须逐栏累加实际宽度，不能用「默认栏宽 × 栏数」：存在加宽分组时，
/// 后者只能停在偏窄（末栏被挤走）或偏宽（右侧留白）的位置，永远贴不到内容右缘。
/// 最多贴齐到最右侧有分组的一栏，拉得再宽也会收回；拖动分组新建右列时窗口会自行加宽，无需预留空栏。
pub fn snap_board_width(groups: &[TileGroup], metrics: TileMetrics, raw_width: f32) -> f32 {
    let content_columns = natural_column_widths(groups, metrics).len().min(MAX_COLUMNS);
    (1..=content_columns)
        .map(|n| column_widths_for_count(groups, metrics, n).iter().sum::<f32>())
        .min_by(|a, b| (a - raw_width).abs().total_cmp(&(b - raw_width).abs()))
        .unwrap_or(raw_width)
}

/// 按可用宽度将所有分组分成多栏并纵向堆叠（对齐 C# `GroupsPanel`）
pub fn layout_groups_canvas(
    groups: &[TileGroup],
    available_width: f32,
    metrics: TileMetrics,
    drag_tile: Option<(usize, DragTileHint)>,
    drag_group: Option<GroupDragHint>,
) -> GroupsCanvasLayout {
    let default_col_w = metrics.group_column_width(metrics.group_cells);
    let tolerance = 4.0;

    // 1. 计算每栏的自然宽度
    let nat_w = natural_column_widths(groups, metrics);

    // 2. 根据可用宽度确定可容纳的栏数
    let mut n = 0usize;
    let mut acc = 0.0f32;
    loop {
        let cw = nat_w.get(n).copied().unwrap_or(default_col_w);
        if acc + cw > available_width + tolerance {
            break;
        }
        acc += cw;
        n += 1;
        if n >= MAX_COLUMNS {
            break;
        }
    }
    let col_count = n.max(1);

    // 3. 确定每栏实际宽度和起始 X
    let col_w = column_widths_for_count(groups, metrics, col_count);
    let col_of = |g: &TileGroup, idx: usize| column_of_group(g, idx, col_count);

    let mut col_x = vec![0.0f32; col_count];
    for k in 1..col_count {
        col_x[k] = col_x[k - 1] + col_w[k - 1];
    }

    // 4. 计算每组内部磁贴布局，并按栏分组
    let mut per_col: Vec<Vec<(usize, GroupTileLayout)>> = vec![Vec::new(); col_count];
    for (i, g) in groups.iter().enumerate() {
        let cells = g.effective_cells(metrics.group_cells);
        let hint = drag_tile.and_then(|(gi, h)| if gi == i { Some(h) } else { None });
        let tl = layout_group_tiles(&g.tiles, cells, metrics, hint);
        per_col[col_of(g, i)].push((i, tl));
    }

    let mut placed_groups = Vec::with_capacity(groups.len());
    let mut max_right = 0.0f32;
    let mut max_bottom = 0.0f32;
    let pitch = metrics.pitch();

    // 拖动中分组的排序键：与其他分组一样按网格行（向下取整）比较。
    // 紧贴堆叠的分组顶边通常不在网格上，其保存的行号是向下取整的；若拖动分组用精确像素比较，
    // 插入到它上方（drag_y 恰为其顶边）时会因取整差被排到它后面，无法插入两个紧挨分组之间。
    // 同一网格行时排序键第 4 项让拖动分组优先。
    let drag_sort_y = |dy: f32| ((dy.max(0.0) / pitch).floor() * pitch * 10.0).round() as i32;

    for k in 0..col_count {
        let mut items = std::mem::take(&mut per_col[k]);
        // 按目标 Y 排序；拖动中的分组优先按 drag_y 定位，同 Y 时排在非拖动分组前以便被占据的分组顺移下推
        items.sort_by(|(idx_a, _), (idx_b, _)| {
            let ga = &groups[*idx_a];
            let gb = &groups[*idx_b];
            let disp_a = ga.column.is_some_and(|c| c.max(0) as usize >= col_count);
            let disp_b = gb.column.is_some_and(|c| c.max(0) as usize >= col_count);
            let drag_a = drag_group.is_some_and(|d| d.group_index == *idx_a);
            let drag_b = drag_group.is_some_and(|d| d.group_index == *idx_b);

            let key_a = (
                if disp_a { 1 } else { 0 },
                if disp_a { ga.column.unwrap_or(0) } else { 0 },
                if drag_a {
                    drag_sort_y(drag_group.unwrap().drag_y)
                } else {
                    (ga.row.unwrap_or(i32::MAX / 20) as f32 * pitch * 10.0).round() as i32
                },
                if drag_a { 0 } else { 1 },
                *idx_a,
            );
            let key_b = (
                if disp_b { 1 } else { 0 },
                if disp_b { gb.column.unwrap_or(0) } else { 0 },
                if drag_b {
                    drag_sort_y(drag_group.unwrap().drag_y)
                } else {
                    (gb.row.unwrap_or(i32::MAX / 20) as f32 * pitch * 10.0).round() as i32
                },
                if drag_b { 0 } else { 1 },
                *idx_b,
            );
            key_a.cmp(&key_b)
        });

        let mut bottom = 0.0f32;
        for (idx, tl) in items {
            let g = &groups[idx];
            let displaced = g.column.is_some_and(|c| c.max(0) as usize >= col_count);
            let is_drag_g = drag_group.is_some_and(|d| d.group_index == idx);
            let target_y = if is_drag_g {
                drag_group.unwrap().drag_y.max(0.0)
            } else {
                g.row.unwrap_or(0).max(0) as f32 * pitch
            };
            let y = if displaced {
                bottom
            } else if is_drag_g {
                target_y.max(bottom)
            } else if target_y - bottom < pitch * 0.5 {
                bottom
            } else {
                target_y
            };
            let h = TileMetrics::GROUP_HEADER_HEIGHT + tl.height;
            let gw = tl.width;

            max_right = max_right.max(col_x[k] + gw + TileMetrics::GROUP_RIGHT_GAP);
            max_bottom = max_bottom.max(y + h);

            placed_groups.push(PlacedGroup {
                group_index: idx,
                column: k,
                layout_row: (y / pitch).floor().max(0.0) as i32,
                x: col_x[k],
                y,
                width: gw,
                height: h,
                tile_layout: tl,
            });
            bottom = y + h;
        }
    }

    placed_groups.sort_by_key(|pg| pg.group_index);

    GroupsCanvasLayout {
        column_count: col_count,
        col_x,
        col_w,
        total_width: max_right.max(default_col_w),
        total_height: max_bottom,
        groups: placed_groups,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, TileSize};

    #[test]
    fn test_tile_layout_auto_fit() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let tiles = vec![
            Tile::new_app("A", "a", TileSize::Wide),   // 4x2 -> (0, 0)
            Tile::new_app("B", "b", TileSize::Medium), // 2x2 -> (0, 4)
            Tile::new_app("C", "c", TileSize::Small),  // 1x1 -> (2, 0)
            Tile::new_app("D", "d", TileSize::Small),  // 1x1 -> (2, 1)
        ];
        let res = layout_group_tiles(&tiles, 6, metrics, None);
        assert_eq!(res.tiles[0].row, 0);
        assert_eq!(res.tiles[0].col, 0);
        assert_eq!(res.tiles[1].row, 0);
        assert_eq!(res.tiles[1].col, 4);
        assert_eq!(res.tiles[2].row, 2);
        assert_eq!(res.tiles[2].col, 0);
        assert_eq!(res.tiles[3].row, 2);
        assert_eq!(res.tiles[3].col, 1);
    }

    #[test]
    fn test_drag_same_row_shift_and_cross_row_swap() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let mut tiles = vec![
            Tile::new_app("A", "a", TileSize::Medium),
            Tile::new_app("B", "b", TileSize::Medium),
            Tile::new_app("C", "c", TileSize::Medium),
        ];
        tiles[0].row = Some(0);
        tiles[0].col = Some(0);
        tiles[1].row = Some(0);
        tiles[1].col = Some(2);
        tiles[2].row = Some(2);
        tiles[2].col = Some(0);

        // 1. 同行右移：把 A(0,0) 拖到 (0,2)，B(0,2) 应自动顺移到 (0,0)
        tiles[0].col = Some(2);
        let hint = DragTileHint {
            tile_index: 0,
            origin_row: Some(0),
            origin_col: Some(0),
            swap_target: None,
        };
        let res = layout_group_tiles(&tiles, 6, metrics, Some(hint));
        assert_eq!((res.tiles[0].row, res.tiles[0].col), (0, 2));
        assert_eq!((res.tiles[1].row, res.tiles[1].col), (0, 0));

        // 2. 跨行交换：把 A(原0,0) 拖到 C(2,0)，指定 swap_target=(2, 0, 0)，C 应让位到 (0,0)
        tiles[0].row = Some(2);
        tiles[0].col = Some(0);
        let hint_swap = DragTileHint {
            tile_index: 0,
            origin_row: Some(0),
            origin_col: Some(0),
            swap_target: Some((2, 0, 0)),
        };
        let res2 = layout_group_tiles(&tiles, 6, metrics, Some(hint_swap));
        assert_eq!((res2.tiles[0].row, res2.tiles[0].col), (2, 0));
        assert_eq!((res2.tiles[2].row, res2.tiles[2].col), (0, 0));
    }

    #[test]
    fn test_compact_empty_rows_and_normalize_width() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let mut g = TileGroup::new("G");
        g.cells = Some(8);
        let mut t1 = Tile::new_app("A", "a", TileSize::Medium);
        t1.row = Some(0);
        t1.col = Some(0);
        let mut t2 = Tile::new_app("B", "b", TileSize::Medium);
        t2.row = Some(4); // 中间空出第 2、3 行
        t2.col = Some(0);
        g.tiles = vec![t1, t2];

        assert!(compact_empty_rows(&mut g, 6, metrics));
        assert_eq!(g.tiles[0].row, Some(0));
        assert_eq!(g.tiles[1].row, Some(2));

        let mut groups = vec![g];
        assert!(normalize_group_widths(&mut groups, 6, metrics));
        assert_eq!(groups[0].cells, None);
    }

    #[test]
    fn test_unpin_compacts_rows_and_lifts_group_below() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let pitch = metrics.pitch();
        let wide = 10_000.0;

        // 同一栏上下两个分组：上方分组第 0 行一个中磁贴、第 2 行三个小磁贴
        let mut top = TileGroup::new("Top");
        top.column = Some(0);
        top.row = Some(0);
        let mut a = Tile::new_app("A", "a", TileSize::Medium);
        a.row = Some(0);
        a.col = Some(0);
        top.tiles.push(a);
        for (i, n) in ["B", "C", "D"].iter().enumerate() {
            let mut t = Tile::new_app(*n, *n, TileSize::Small);
            t.row = Some(2);
            t.col = Some(i as i32);
            top.tiles.push(t);
        }
        let mut below = TileGroup::new("Below");
        below.column = Some(0);
        below.tiles.push(Tile::new_app("E", "e", TileSize::Medium));
        let mut groups = vec![top, below];

        // 先固定下方分组的实际位置（紧贴上方分组）
        let first = layout_groups_canvas(&groups, wide, metrics, None, None);
        groups[1].row = Some(first.groups[1].layout_row);
        let before_groups = groups.clone();
        let before = layout_groups_canvas(&before_groups, wide, metrics, None, None);
        let below_y_before = before.groups[1].y;

        // 取消固定第 0 行的中磁贴 A：小磁贴应上移到第 0 行，分组矮 2 行
        groups[0].tiles.remove(0);
        assert!(compact_empty_rows(&mut groups[0], 6, metrics));
        assert!(groups[0].tiles.iter().all(|t| t.row == Some(0)));

        let after = layout_groups_canvas(&groups, wide, metrics, None, None);
        lift_groups_below_shrunk(&before, &after, &mut groups, pitch);
        let fin = layout_groups_canvas(&groups, wide, metrics, None, None);

        // 下方分组紧贴上方分组，且整体上移了 2 行
        let top_bottom = fin.groups[0].y + fin.groups[0].height;
        assert!((fin.groups[1].y - top_bottom).abs() < 0.5);
        assert!((below_y_before - fin.groups[1].y - 2.0 * pitch).abs() < 0.5);
    }

    #[test]
    fn test_delete_group_lifts_groups_below() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let pitch = metrics.pitch();
        let wide = 10_000.0;

        // 同一栏自上而下三个分组，各含一个中磁贴（高 2 行）
        let mut groups: Vec<TileGroup> = ["G0", "G1", "G2"]
            .iter()
            .map(|n| {
                let mut g = TileGroup::new(*n);
                g.column = Some(0);
                g.tiles.push(Tile::new_app(*n, *n, TileSize::Medium));
                g
            })
            .collect();
        let first = layout_groups_canvas(&groups, wide, metrics, None, None);
        for pg in &first.groups {
            groups[pg.group_index].row = Some(pg.layout_row);
        }
        let before = layout_groups_canvas(&groups, wide, metrics, None, None);

        // 删除中间分组 G1
        groups.remove(1);
        let after = layout_groups_canvas(&groups, wide, metrics, None, None);
        lift_groups_after_change(&before, &after, &mut groups, pitch, |i| match i {
            0 => Some(0),
            1 => None,
            n => Some(n - 1),
        });
        let fin = layout_groups_canvas(&groups, wide, metrics, None, None);

        // 原 G2（现索引 1）应紧贴 G0 下方，即占据原 G1 的位置
        let g0_bottom = fin.groups[0].y + fin.groups[0].height;
        assert!((fin.groups[1].y - g0_bottom).abs() < 0.5);
        assert!((fin.groups[1].y - before.groups[1].y).abs() < 0.5);
    }

    /// 右下角分组 = 最右栏中最靠下的分组，与分组在列表中的先后顺序、其他栏的高度无关
    #[test]
    fn test_bottom_right_group() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let at = |col: i32, row: i32| {
            let mut g = TileGroup::new("G");
            g.column = Some(col);
            g.row = Some(row);
            g
        };
        // 左栏最靠下的分组（索引 3）比右栏更低，但仍应选右栏底部的索引 1
        let groups = vec![at(0, 0), at(1, 6), at(1, 0), at(0, 20)];
        let wide = metrics.group_column_width(metrics.group_cells) * 2.0;
        let canvas = layout_groups_canvas(&groups, wide, metrics, None, None);
        assert_eq!(canvas.bottom_right_group(), Some(1));

        let empty = layout_groups_canvas(&[], wide, metrics, None, None);
        assert_eq!(empty.bottom_right_group(), None);
    }

    /// 移入的磁贴从最后一行之后按顺序放置，不回填前面行的空缺
    #[test]
    fn test_append_tiles_after_last_row_does_not_fill_gaps() {
        let metrics = TileMetrics::from_config(&AppConfig::default());
        let mut g = TileGroup::new("T");
        let mut a = Tile::new_app("A", "a", TileSize::Medium);
        a.row = Some(0);
        a.col = Some(0); // 第 0~1 行右侧留有空缺
        g.tiles.push(a);
        let new_tiles = vec![
            Tile::new_app("N1", "n1", TileSize::Medium),
            Tile::new_app("N2", "n2", TileSize::Small),
            Tile::new_app("N3", "n3", TileSize::Medium),
        ];
        append_tiles_after_last_row(&mut g, new_tiles, 6, metrics);
        let pos: Vec<_> = g.tiles.iter().map(|t| (t.title.clone(), t.row, t.col)).collect();
        assert_eq!(pos[0], ("A".into(), Some(0), Some(0)));
        assert_eq!(pos[1], ("N1".into(), Some(2), Some(0)));
        assert_eq!(pos[2], ("N2".into(), Some(2), Some(2)));
        assert_eq!(pos[3], ("N3".into(), Some(2), Some(3)));
        // 实际排布与保存位置一致
        let lay = layout_group_tiles(&g.tiles, 6, metrics, None);
        for pt in &lay.tiles {
            let t = &g.tiles[pt.tile_index];
            assert_eq!((Some(pt.row as i32), Some(pt.col as i32)), (t.row, t.col), "{}", t.title);
        }
    }

    /// 末栏加宽为 4 个中磁贴时，拖动缩放应能贴齐到内容右缘，且贴齐后栏数不变
    #[test]
    fn test_snap_board_width_with_widened_column() {
        let metrics = TileMetrics { cell: 36.0, gap: 4.0, group_cells: 6, show_titles: true };
        let group = |column: i32, cells: Option<i32>| TileGroup {
            column: Some(column),
            row: Some(0),
            cells,
            ..TileGroup::new("组")
        };
        let normal = metrics.group_column_width(6);
        let wide = metrics.group_column_width(8);
        let groups = [group(0, None), group(1, None), group(2, Some(8))];
        let content = normal * 2.0 + wide;

        // 无论拉宽多少，松手后都应收回到内容右缘
        for extra in [30.0, normal, normal * 3.0] {
            assert_eq!(snap_board_width(&groups, metrics, content + extra), content);
        }
        assert_eq!(snap_board_width(&groups, metrics, content - 30.0), content);
        // 缩到两栏时，并入第二栏的加宽分组仍须完整显示
        assert_eq!(snap_board_width(&groups, metrics, normal * 2.0), normal + wide);

        // 任意宽度贴齐后，实际排布都恰好占满磁贴区，不裁切也不留白
        for raw in (200..2200).step_by(10) {
            let snapped = snap_board_width(&groups, metrics, raw as f32);
            let canvas = layout_groups_canvas(&groups, snapped, metrics, None, None);
            assert_eq!(canvas.col_w.iter().sum::<f32>(), snapped);
        }

        // 所有栏同宽时保持原有的整栏贴齐
        let uniform = [group(0, None), group(1, None)];
        assert_eq!(snap_board_width(&uniform, metrics, normal * 1.4), normal);
        assert_eq!(snap_board_width(&uniform, metrics, normal * 1.6), normal * 2.0);
        assert_eq!(snap_board_width(&uniform, metrics, normal * 2.6), normal * 2.0);
    }
}
