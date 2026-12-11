using System.Windows;
using System.Windows.Controls;

namespace TileStart;

/// <summary>
/// Win10 风格磁贴排布：
/// - 有保存位置（Row/Col）的磁贴放在自己的位置，允许留空；正被拖动的磁贴最优先；
/// - 位置被占用时向下推（同一列），类似 Win10；
/// - 没有位置的磁贴（旧配置 / 新固定的）按顺序首次适配填入空位；
/// - 所有磁贴都以小磁贴的一格为最小单位定位（横纵均可按单格摆放）。
/// 列数 = 分组宽度（Columns：6 或 8 个小格）。
/// </summary>
public class TilePanel : Panel
{
    public static readonly DependencyProperty ColumnsProperty = DependencyProperty.Register(
        nameof(Columns), typeof(int), typeof(TilePanel),
        new FrameworkPropertyMetadata(6, FrameworkPropertyMetadataOptions.AffectsMeasure));

    public int Columns
    {
        get => (int)GetValue(ColumnsProperty);
        set => SetValue(ColumnsProperty, value);
    }

    /// <summary>本次排布实际使用的列数</summary>
    public int ActualColumns { get; private set; } = 6;
    /// <summary>除正在拖动的磁贴外，其余磁贴占用的行数（拖动时最多放到紧挨其下方）</summary>
    public int OtherRows { get; private set; }

    readonly Dictionary<UIElement, Rect> rects = new();

    protected override Size MeasureOverride(Size available)
    {
        rects.Clear();
        // 列数由分组宽度决定（3 或 4 个中磁贴），不随可用宽度变化
        int cols = Math.Max(4, Columns);
        ActualColumns = cols;

        var occ = new List<bool[]>();
        int maxRow = 0, otherRows = 0;

        bool Free(int r, int c, int rs, int cs)
        {
            for (int y = r; y < r + rs; y++)
            {
                if (y >= occ.Count) continue;
                for (int x = c; x < c + cs; x++) if (occ[y][x]) return false;
            }
            return true;
        }

        void Put(UIElement ch, Tile? t, int r, int c, int rs, int cs)
        {
            while (occ.Count < r + rs) occ.Add(new bool[cols]);
            for (int y = r; y < r + rs; y++)
                for (int x = c; x < c + cs; x++) occ[y][x] = true;
            maxRow = Math.Max(maxRow, r + rs);
            if (t is not { IsDragging: true }) otherRows = Math.Max(otherRows, r + rs);
            var rect = new Rect(c * TileLayout.Pitch, r * TileLayout.Pitch,
                cs * TileLayout.Pitch - TileLayout.Gap, rs * TileLayout.Pitch - TileLayout.Gap);
            rects[ch] = rect;
            ch.Measure(rect.Size);
            if (t != null) { t.LayoutRow = r; t.LayoutCol = c; }
        }

        var items = new List<(UIElement ch, Tile? t, int i)>();
        for (int i = 0; i < InternalChildren.Count; i++)
            items.Add((InternalChildren[i], (InternalChildren[i] as FrameworkElement)?.DataContext as Tile, i));

        static int Rank(Tile? t) => t is { Row: not null, Col: not null } ? (t.IsDragging ? 0 : 1) : 2;

        // 正在拖动的磁贴（在本分组内）及其起点
        var owner = ItemsControl.GetItemsOwner(this)?.DataContext;
        var drag = items.Select(x => x.t).FirstOrDefault(x => x is { IsDragging: true, Row: not null, Col: not null });
        int dr = drag?.Row ?? -1, dc = drag?.Col ?? -1, drs = drag?.RowSpan ?? 0, dcs = drag == null ? 0 : Math.Min(drag.ColSpan, cols);
        // 同一行内移动：起点与当前位置在同一行
        bool sameRowMove = drag != null && drag.DragOriginGroup != null && drag.DragOriginGroup == owner && drag.DragOriginRow == dr;
        int oc = sameRowMove ? drag!.DragOriginCol : -1;

        // 同一行内移动时，夹在起点与新位置之间的同行磁贴向空出的一侧顺移（与 Win10 一致），而不是被推到下面
        int TargetCol(Tile t, int col)
        {
            if (!sameRowMove || t.Row != dr || t.RowSpan != drs || oc == dc) return col;
            if (dc < oc && col >= dc && col < oc) return col + dcs;              // 向左插入：其间的磁贴右移
            if (dc > oc && col > oc && col < dc + dcs) return col - dcs;          // 向右插入：其间的磁贴左移
            return col;
        }

        foreach (var (ch, t, _) in items.OrderBy(x => Rank(x.t))
                     .ThenBy(x => Rank(x.t) < 2 ? (x.t!.SwapRow ?? x.t!.Row) : 0)
                     .ThenBy(x => Rank(x.t) == 1 ? TargetCol(x.t!, x.t!.Col!.Value) : Rank(x.t) == 0 ? x.t!.Col : 0)
                     .ThenBy(x => x.i))
        {
            int cs = Math.Min(t?.ColSpan ?? 2, cols), rs = t?.RowSpan ?? 2;
            const int step = 1; // 最小单位：小磁贴的一格

            if (t is { Row: { } row, Col: { } col0 } && col0 + cs <= cols)
            {
                int r = Math.Max(0, t.SwapRow ?? row);
                int c = t.IsDragging ? Math.Max(0, col0)
                      : t.SwapCol is { } sc ? Math.Clamp(sc, 0, cols - cs)         // 跨行交换：让到被拖磁贴的起点
                      : Math.Clamp(TargetCol(t, col0), 0, cols - cs);
                if (!Free(r, c, rs, cs) && drag != null && !t.IsDragging)
                {
                    // 拖动中被占位：先在同一行向右顺移（后面的磁贴会依次跟着右移），放不下再向下推
                    for (int cc = c + 1; cc + cs <= cols; cc++)
                        if (Free(r, cc, rs, cs)) { c = cc; break; }
                }
                // 固定位置：若被占用则向下推
                while (!Free(r, c, rs, cs)) r += step;
                Put(ch, t, r, c, rs, cs);
                continue;
            }

            // 首次适配
            int pr = 0, pc = 0;
            for (int r = 0; ; r += step)
            {
                bool placed = false;
                for (int c = 0; c + cs <= cols; c += step)
                    if (Free(r, c, rs, cs)) { pr = r; pc = c; placed = true; break; }
                if (placed) break;
            }
            Put(ch, t, pr, pc, rs, cs);
        }

        OtherRows = otherRows;
        return new Size(cols * TileLayout.Pitch - TileLayout.Gap,
            Math.Max(0, maxRow * TileLayout.Pitch - TileLayout.Gap));
    }

    protected override Size ArrangeOverride(Size finalSize)
    {
        foreach (UIElement ch in InternalChildren)
            if (rects.TryGetValue(ch, out var r)) ch.Arrange(r);
        return finalSize;
    }
}
/// <summary>
/// Win10 风格的分组排布：磁贴区按宽度分成若干栏，分组在各自的栏里从上往下堆叠。
/// 分组有 Column 时放在该栏，否则按顺序轮流分配（与原先按行排列时的位置一致）。
/// </summary>
public class GroupsPanel : Panel
{
    /// <summary>一个分组栏的宽度（由「分组宽度」设置决定）</summary>
    public static double MinColumnWidth => TileLayout.GroupColumnWidth;

    public int ColumnCount { get; private set; } = 1;
    /// <summary>判断能否容纳一栏时允许的超出量</summary>
    public const double ColumnFitTolerance = 4;
    public double ColumnWidth { get; private set; } = TileLayout.GroupColumnWidth;
    /// <summary>实际有分组的栏数（最右侧有分组的栏 + 1）</summary>
    public int UsedColumns { get; private set; } = 1;
    /// <summary>可容纳的栏数变化（旧值, 新值）</summary>
    public event Action<int, int>? ColumnCountChanged;

    readonly Dictionary<UIElement, Rect> rects = new();

    double[] colX = { 0 }, colW = { TileLayout.GroupColumnWidth };

    /// <summary>某栏左边缘（超出已有栏时按默认栏宽向右延伸）</summary>
    public double ColumnLeft(int k) =>
        k < colX.Length ? colX[k] : colX[^1] + colW[^1] + (k - colX.Length) * TileLayout.GroupColumnWidth;

    /// <summary>前 count 栏的总宽度</summary>
    public double WidthOf(int count) => count <= 0 ? 0 : ColumnLeft(count - 1) + (count - 1 < colW.Length ? colW[count - 1] : TileLayout.GroupColumnWidth);

    /// <summary>
    /// 小磁贴基准尺寸改变后调用（TileLayout 已是新值）：分组的 Row 以小格为单位，而标题栏高度固定，
    /// 直接沿用旧行号会让分组间出现或丢失空隙；这里按原来的上下间隔（整格数）换算成新行号。
    /// </summary>
    public void Rescale(double oldPitch)
    {
        double pitch = TileLayout.Pitch;
        var placed = new List<(TileGroup g, int col, double h)>();
        for (int i = 0; i < InternalChildren.Count; i++)
            if ((InternalChildren[i] as FrameworkElement)?.DataContext is TileGroup g && lastHeights.TryGetValue(g, out double h))
                placed.Add((g, ColumnOf(g, i), h));

        // 并入最后一栏的分组（原栏放不下）只更新高度，它的 Row 属于原栏，保持不变
        foreach (var column in placed.GroupBy(x => x.col))
        {
            double oldBottom = 0, bottom = 0;
            foreach (var (g, _, h) in column.OrderBy(x => x.g.LayoutY))
            {
                // 固定的标题栏高度不变，只有磁贴区随格子缩放
                double newH = h + Math.Round((h - GroupHeaderHeight + TileLayout.Gap) / oldPitch) * (pitch - oldPitch);
                int gapRows = (int)Math.Floor(Math.Max(0, g.LayoutY - oldBottom) / oldPitch + 0.001);
                double y = bottom + gapRows * pitch;
                oldBottom = g.LayoutY + h;
                if (g.Row != null && (g.Column ?? 0) < ColumnCount)
                {
                    // 有间隔时向上取整（保证仍被视为有间隔），紧贴时向下取整（排布时自动贴合）
                    g.Row = gapRows > 0 ? (int)Math.Ceiling(Math.Round(y / pitch, 3)) : (int)Math.Floor(Math.Round(y / pitch, 3));
                    if (gapRows > 0) y = g.Row.Value * pitch;
                }
                g.LayoutY = y;
                lastHeights[g] = Math.Round(newH, 2); // 与下次排布的高度一致，不会被当成内容变化去推动下方分组
                bottom = y + newH;
            }
        }
        InvalidateMeasure();
    }

    /// <summary>分组标题栏占用的高度（26 + 下边距 8）</summary>
    const double GroupHeaderHeight = 34;

    /// <summary>按各分组当前的栏和宽度，容纳全部分组所需的宽度</summary>
    public double RequiredWidth(IEnumerable<TileGroup> groups)
    {
        var widths = new Dictionary<int, double>();
        int i = 0;
        foreach (var g in groups)
        {
            int col = g.Column ?? i % Math.Max(1, ColumnCount);
            widths[col] = Math.Max(widths.GetValueOrDefault(col, TileLayout.GroupColumnWidth), g.ColumnWidth);
            i++;
        }
        if (widths.Count == 0) return TileLayout.GroupColumnWidth;
        int max = widths.Keys.Max();
        double sum = 0;
        for (int k = 0; k <= max; k++) sum += widths.GetValueOrDefault(k, TileLayout.GroupColumnWidth);
        return sum;
    }

    /// <summary>各栏宽度（栏内最宽的分组，空栏用默认宽度）；columnCount 用于没有指定栏的分组</summary>
    static double[] NaturalWidths(IList<TileGroup> groups, int columnCount)
    {
        int Col(int i) => groups[i].Column ?? i % Math.Max(1, columnCount);
        int count = 1;
        for (int i = 0; i < groups.Count; i++) count = Math.Max(count, Col(i) + 1);
        var widths = new double[count];
        Array.Fill(widths, TileLayout.GroupColumnWidth);
        for (int i = 0; i < groups.Count; i++) widths[Col(i)] = Math.Max(widths[Col(i)], groups[i].ColumnWidth);
        return widths;
    }

    /// <summary>宽度 width 内能放下几栏（至少 1，最多为最右侧有分组的栏）</summary>
    public static int FittingColumns(IList<TileGroup> groups, int columnCount, double width)
    {
        double acc = 0;
        int n = 0;
        foreach (double cw in NaturalWidths(groups, columnCount))
        {
            if (acc + cw > width + ColumnFitTolerance) break;
            acc += cw;
            n++;
        }
        return Math.Max(1, n);
    }

    /// <summary>只显示前 n 栏时所需的宽度；放不下的栏会并入第 n 栏，其中较宽的分组会撑宽该栏</summary>
    public static double WidthOfColumns(IList<TileGroup> groups, int columnCount, int n)
    {
        var widths = NaturalWidths(groups, columnCount);
        n = Math.Clamp(n, 1, widths.Length);
        return widths.Take(n - 1).Sum() + widths.Skip(n - 1).Max();
    }

    protected override Size MeasureOverride(Size available)
    {
        double w = double.IsInfinity(available.Width) ? MinColumnWidth * 2 : available.Width;
        var items = new List<(UIElement ch, TileGroup? g, int i)>();
        for (int i = 0; i < InternalChildren.Count; i++)
            items.Add((InternalChildren[i], (InternalChildren[i] as FrameworkElement)?.DataContext as TileGroup, i));

        // 各栏宽度：栏内最宽的分组（3 或 4 个中磁贴），空栏用默认宽度
        int natural = items.Count == 0 ? 1 : items.Max(x => (x.g?.Column ?? x.i) + 1);
        var nat = new double[Math.Max(1, natural)];
        for (int k = 0; k < nat.Length; k++) nat[k] = TileLayout.GroupColumnWidth;
        foreach (var x in items)
            if (x.g?.Column is { } gc && gc < nat.Length) nat[gc] = Math.Max(nat[gc], x.g.ColumnWidth);

        // 能容纳的栏数
        int n = 0;
        double acc = 0;
        while (true)
        {
            double cw = n < nat.Length ? nat[n] : TileLayout.GroupColumnWidth;
            // 容差 4：窗口按物理像素取整（150% 缩放下 1 像素 = 0.67）可能差零点几，不能因此少一栏；
            // 每栏右侧本就留有 24 的间距，超出几像素看不出来
            if (acc + cw > w + ColumnFitTolerance) break;
            acc += cw;
            n++;
        }
        n = Math.Max(1, n);
        int oldN = ColumnCount;
        ColumnCount = n;
        if (oldN != n) Dispatcher.BeginInvoke(() => ColumnCountChanged?.Invoke(oldN, n));

        // 被并入最后一栏的分组也计入该栏宽度
        colW = new double[n];
        for (int k = 0; k < n; k++) colW[k] = k < nat.Length ? nat[k] : TileLayout.GroupColumnWidth;
        foreach (var x in items)
            if (x.g != null && ColumnOf(x.g, x.i) is var dc) colW[dc] = Math.Max(colW[dc], x.g.ColumnWidth);
        colX = new double[n];
        for (int k = 1; k < n; k++) colX[k] = colX[k - 1] + colW[k - 1];
        ColumnWidth = TileLayout.GroupColumnWidth;

        rects.Clear();
        double maxRight = 0, maxBottom = 0;
        othersBottom = new int[n];
        othersBottomPx = new double[n];
        var cols = new List<(UIElement ch, TileGroup? g, int i, double h)>[n];
        for (int k = 0; k < n; k++) cols[k] = new();
        foreach (var (ch, g, i) in items)
        {
            int dc = ColumnOf(ch, i);
            ch.Measure(new Size(colW[dc], double.PositiveInfinity));
            cols[dc].Add((ch, g, i, SlotHeight(ch.DesiredSize.Height)));
        }

        // 分组高度变化（磁贴移入 / 移出）时，同一栏中位于其下方的分组随之上移 / 下移，保持相对距离
        for (int k = 0; k < n; k++)
            foreach (var it in cols[k])
            {
                if (it.g is not { } g) continue;
                if (lastHeights.TryGetValue(g, out double last) && Math.Abs(last - it.h) > 0.5 && g.Row is { } gr)
                {
                    int delta = (int)Math.Round((it.h - last) / TileLayout.Pitch);
                    int oldBottomRow = gr + (int)Math.Floor(Math.Round(last, 2) / TileLayout.Pitch);
                    int newBottomRow = gr + (int)Math.Floor(Math.Round(it.h, 2) / TileLayout.Pitch);
                    if (delta != 0)
                        foreach (var o in cols[k])
                            if (o.g is { Row: { } orow } og && og != g && !og.IsDragging && orow >= oldBottomRow)
                                og.Row = Math.Max(newBottomRow, orow + delta);
                }
                lastHeights[g] = it.h;
            }
        for (int k = 0; k < n; k++) cols[k] = new();
        for (int i = 0; i < InternalChildren.Count; i++)
        {
            var ch = InternalChildren[i];
            ch.Measure(new Size(colW[ColumnOf(ch, i)], double.PositiveInfinity));
            cols[ColumnOf(ch, i)].Add((ch, (ch as FrameworkElement)?.DataContext as TileGroup, i, SlotHeight(ch.DesiredSize.Height)));
        }

        for (int k = 0; k < n; k++)
        {
            // 正被拖动的分组优先占据自己的位置（支持精确像素 DragY），其余分组紧贴或按行排列，重叠时向下推开
            var reserved = new List<(double top, double bottom)>();
            void Place((UIElement ch, TileGroup? g, int i, double h) it, double y)
            {
                var d = it.ch.DesiredSize;
                // 分组按自己的宽度（3 或 4 个中磁贴）排布，不依赖子元素尚未更新的期望尺寸
                double gw = it.g != null ? it.g.ColumnWidth : d.Width;
                rects[it.ch] = new Rect(colX[k], y, Math.Min(gw, colW[k]), d.Height);
                if (it.g != null)
                {
                    it.g.LayoutY = y;
                    it.g.LayoutRow = (int)Math.Floor(Math.Round(y, 2) / TileLayout.Pitch);
                }
                maxRight = Math.Max(maxRight, colX[k] + d.Width);
                maxBottom = Math.Max(maxBottom, y + it.h);
            }

            foreach (var it in cols[k].Where(x => x.g is { IsDragging: true }))
            {
                double y = it.g!.DragY ?? Math.Max(0, it.g.Row ?? 0) * TileLayout.Pitch;
                reserved.Add((y, y + it.h));
                Place(it, y);
            }
            // 宽度不够时被并入本栏的分组（原栏在右侧放不下）排在本栏原有分组的下方
            bool Displaced(TileGroup? g) => g is { Column: { } gc } && gc >= n;
            double bottom = 0;
            foreach (var it in cols[k].Where(x => x.g is not { IsDragging: true })
                         .OrderBy(x => Displaced(x.g) ? 1 : 0).ThenBy(x => Displaced(x.g) ? x.g!.Column : 0)
                         .ThenBy(x => x.g?.Row ?? int.MaxValue).ThenBy(x => x.i))
            {
                double targetY = (it.g?.Row ?? 0) * TileLayout.Pitch;
                // 若仅比上方分组底部多出不足一格，视为紧贴（消除旧配置因向上取整留下的 22px 缝隙）
                double y = Displaced(it.g) || targetY - bottom < TileLayout.Pitch ? bottom : targetY;
                bool moved = true;
                while (moved)
                {
                    moved = false;
                    foreach (var (top, bot) in reserved)
                        if (y < bot - 0.5 && y + it.h > top + 0.5) { y = bot; moved = true; }
                }
                Place(it, y);
                bottom = y + it.h;
                othersBottomPx[k] = Math.Max(othersBottomPx[k], bottom);
                othersBottom[k] = Math.Max(othersBottom[k], (int)Math.Floor(Math.Round(bottom, 2) / TileLayout.Pitch));
            }
        }
        int used = 0;
        for (int k = 0; k < n; k++) if (cols[k].Count > 0) used = k + 1;
        UsedColumns = Math.Max(1, used);
        // 拖动期间高度只增不减：内容变矮时滚动区域会把偏移夹回去，整块内容随之移动，
        // 鼠标下的位置跟着变，占位又换回来 —— 形成上下来回跳动
        if (HoldHeight) { heldHeight = Math.Max(heldHeight, maxBottom); maxBottom = heldHeight; }
        return new Size(double.IsInfinity(available.Width) ? maxRight : w, maxBottom);
    }

    bool holdHeight;
    double heldHeight;
    /// <summary>拖动期间保持高度不缩小；结束后恢复按内容计算</summary>
    public bool HoldHeight
    {
        get => holdHeight;
        set { if (holdHeight == value) return; holdHeight = value; heldHeight = 0; InvalidateMeasure(); }
    }

    int[] othersBottom = Array.Empty<int>();
    double[] othersBottomPx = Array.Empty<double>();
    /// <summary>上次排布时各分组的像素高度，用于高度变化时带动下方分组</summary>
    readonly Dictionary<TileGroup, double> lastHeights = new();

    /// <summary>某栏中除正被拖动的分组外，其余分组占到的行数</summary>
    public int OthersBottom(int col) => col >= 0 && col < othersBottom.Length ? othersBottom[col] : 0;

    /// <summary>某栏中除正被拖动的分组外，其余分组占到的像素高度</summary>
    public double OthersBottomPx(int col) => col >= 0 && col < othersBottomPx.Length ? othersBottomPx[col] : 0;

    /// <summary>拖动分组时允许的最低像素位置：所有栏中其余分组的最低处（栏里只有它自己时也能上下移动）</summary>
    public double MaxYFor(int col) => Math.Max(OthersBottomPx(col), othersBottomPx.Length > 0 ? othersBottomPx.Max() : 0);

    /// <summary>分组当前占用的纵向像素高度</summary>
    public double HeightOf(TileGroup g) => lastHeights.TryGetValue(g, out double h) ? Math.Max(TileLayout.Pitch, h) : TileLayout.Pitch * 3;

    /// <summary>
    /// 计算第 col 栏中除 except 外其余分组的自然排布像素区间（(Group, Top, Bottom)，按 Top 升序）。
    /// 不受正在拖动分组占位的影响，用于拖动分组时稳定判断双向过中线换位，避免来回抖动。
    /// </summary>
    public List<(TileGroup Group, double Top, double Bottom)> OtherGroupItems(int col, TileGroup except)
    {
        var list = new List<(TileGroup g, int i)>();
        for (int i = 0; i < InternalChildren.Count; i++)
        {
            if ((InternalChildren[i] as FrameworkElement)?.DataContext is not TileGroup g || g == except) continue;
            if (ColumnOf(g, i) == col) list.Add((g, i));
        }

        bool Displaced(TileGroup g) => g is { Column: { } gc } && gc >= ColumnCount;
        var result = new List<(TileGroup Group, double Top, double Bottom)>();
        double bottom = 0;
        foreach (var (g, _) in list
                     .OrderBy(x => Displaced(x.g) ? 1 : 0)
                     .ThenBy(x => Displaced(x.g) ? x.g.Column : 0)
                     .ThenBy(x => x.g.Row ?? int.MaxValue)
                     .ThenBy(x => x.i))
        {
            double targetY = (g.Row ?? 0) * TileLayout.Pitch;
            double top = Displaced(g) || targetY - bottom < TileLayout.Pitch ? bottom : targetY;
            double h = HeightOf(g);
            result.Add((g, top, top + h));
            bottom = top + h;
        }
        return result;
    }
    int ColumnOf(UIElement ch, int index) =>
        (ch as FrameworkElement)?.DataContext is TileGroup g ? ColumnOf(g, index) : index % ColumnCount;

    /// <summary>分组实际所在的栏（Column 超出当前栏数时取最后一栏）</summary>
    public int ColumnOf(TileGroup g, int index) =>
        g.Column is { } c ? Math.Clamp(c, 0, ColumnCount - 1) : index % ColumnCount;

    /// <summary>分组占用的纵向高度（直接按内容实际高度，不再向上补齐 22px 留白）</summary>
    public static double SlotHeight(double h) => Math.Round(h, 2);

    /// <summary>给定面板内的横坐标所在的栏</summary>
    public int ColumnAt(double x)
    {
        for (int k = ColumnCount - 1; k > 0; k--)
            if (x >= ColumnLeft(k)) return k;
        return 0;
    }

    protected override Size ArrangeOverride(Size finalSize)
    {
        foreach (UIElement ch in InternalChildren)
            if (rects.TryGetValue(ch, out var r)) ch.Arrange(r);
        return finalSize;
    }
}

public class TileTemplateSelector : DataTemplateSelector
{
    public DataTemplate? App { get; set; }
    public DataTemplate? Clock { get; set; }
    public DataTemplate? Calendar { get; set; }
    public DataTemplate? System { get; set; }
    public DataTemplate? Photos { get; set; }

    public override DataTemplate? SelectTemplate(object item, DependencyObject container) =>
        (item as Tile)?.Kind switch
        {
            TileKind.Clock => Clock,
            TileKind.Calendar => Calendar,
            TileKind.System => System,
            TileKind.Photos => Photos,
            _ => App,
        };
}
