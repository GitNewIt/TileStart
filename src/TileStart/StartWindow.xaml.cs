using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Data;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Threading;

namespace TileStart;

public partial class StartWindow : Window
{
    const string TileFormat = "TileStart.Tile";
    const string AppFormat = "TileStart.App";
    const string GroupFormat = "TileStart.Group";

    internal static readonly (string Name, string? Hex)[] Palette =
    [
        ("主题色", null), ("蓝色", "#0078D7"), ("深蓝", "#003E92"), ("青色", "#008575"),
        ("绿色", "#107C10"), ("紫色", "#5C2D91"), ("洋红", "#B4009E"), ("红色", "#C42B1C"),
        ("橙色", "#CA5010"), ("灰色", "#4C4A48"), ("半透明", "#33FFFFFF"),
    ];

    readonly AppConfig cfg;
    ObservableCollection<AppNode> appItems = new();
    List<AppNode> appRoots = new(), allApps = new();
    bool appsLoaded, appsLoading, listIconsCleared;
    DispatcherTimer? idleTrimTimer;
    int dialogDepth;
    ContextMenu? openMenu;

    // 拖拽状态
    Point pressPoint;
    FrameworkElement? pressed;
    bool dragging;

    public LiveTileService? Live { get; set; }

    bool snapOnShow;

    public StartWindow(AppConfig cfg)
    {
        TileLayout.Cell = cfg.TileCell; // 须在创建界面前设置，栏宽等初值由它推算
        // 配置里的尺寸超出可调范围而被修正时，保存的窗口宽度不再匹配，首次显示时重新贴合
        snapOnShow = cfg.TileCell != TileLayout.Cell;
        cfg.TileCell = TileLayout.Cell;
        InitializeComponent();
        this.cfg = cfg;
        ApplyListState();
        GroupsHost.ItemsSource = cfg.Groups;

        AppList.ItemsSource = appItems;
        BuildLetterGrid();

        SourceInitialized += (_, _) =>
        {
            ApplyAppearance();
            HwndSource.FromHwnd(Hwnd)?.AddHook(SizeMoveHook);
        };
        PreviewMouseMove += (_, _) => ResizeMove();
        PreviewMouseLeftButtonUp += (_, e) => { if (resizeHit != 0) { EndResize(); e.Handled = true; } };
        LostMouseCapture += (_, _) => EndResize();
        RootGrid.SizeChanged += (_, _) => { UpdateCorners(); UpdateBgWidth(); };
        DpiChanged += (_, _) => { UpdateCorners(); ApplyBackgroundImage(); };
        Deactivated += (_, _) =>
        {
            // 焦点转到自己的所有者窗口（启动设置及其文件对话框）时不关闭，等前台窗口更新后再判断
            if (CanAutoDismiss) Dispatcher.BeginInvoke(DismissIfForegroundOutside, DispatcherPriority.Input);
        };

        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles) LoadIcon(t);
    }

    /// <summary>Win 键 / 热键 / 托盘等没有明确开始按钮时使用的锚点</summary>
    public Func<ShowAnchor>? DefaultAnchor { get; set; }
    /// <summary>打开设置中心</summary>
    public Action? OpenSettings { get; set; }
    public Action? ExitApp { get; set; }
    /// <summary>设置中心预览时保持显示，不因失去焦点而隐藏</summary>
    public bool KeepOpen { get; set; }

    volatile bool shown;
    /// <summary>当前窗口可见且允许因点击外部 / 失焦而自动关闭（可安全在钩子线程读取）</summary>
    public bool CanAutoDismiss => shown && dialogDepth == 0 && !dragging && dragGroup == null && !userResizing && !KeepOpen;

    /// <summary>由全局鼠标钩子在检测到点击窗口外部时调用</summary>
    public void DismissByOutsideClick()
    {
        if (IsVisible && CanAutoDismiss) HideStart();
    }

    /// <summary>前台窗口既不是开始屏幕也不属于它的所有者链时自动关闭</summary>
    void DismissIfForegroundOutside()
    {
        if (!IsVisible || !CanAutoDismiss) return;
        var fg = Native.GetForegroundWindow();
        if (fg == IntPtr.Zero || fg == Hwnd || Native.IsOwnedBy(fg, Hwnd)) return;
        HideStart();
    }

    /// <summary>当前打开的启动设置窗口：关闭开始屏幕时隐藏保留，再次打开时还原</summary>
    Window? startupDialog;

    void OpenStartupSettings(Tile t)
    {
        startupDialog?.Close();
        Window w = null!;
        w = StartupSettingsDialog.Create(this, t, ThemeResources.IsLight(cfg), () =>
        {
            t.Icon = null;
            LoadIcon(t);
            ConfigStore.Save(cfg);
        });
        w.Deactivated += (_, _) => Dispatcher.BeginInvoke(DismissIfForegroundOutside, DispatcherPriority.Input);
        w.Closed += (_, _) =>
        {
            if (startupDialog != w) return;
            startupDialog = null;
            if (IsVisible) Activate();
        };
        startupDialog = w;
        w.Show();
    }

    void RestoreStartupDialog()
    {
        if (startupDialog is not { } w) return;
        if (!w.IsVisible) w.Show();
        w.Activate();
    }

    IntPtr Hwnd => new WindowInteropHelper(this).Handle;
    ShowAnchor? currentAnchor;

    // ===================== 显示 / 隐藏 =====================

    ShowAnchor ResolveAnchor(ShowAnchor? a) =>
        a ?? DefaultAnchor?.Invoke() ?? new ShowAnchor(Monitors.Primary(), null);

    /// <summary>同一显示器上再次触发 → 隐藏；在另一块显示器上触发 → 移过去</summary>
    public void Toggle(ShowAnchor? anchor = null)
    {
        anchor = ResolveAnchor(anchor);
        if (IsVisible && currentAnchor?.Monitor.Handle == anchor.Monitor.Handle) HideStart();
        else ShowStart(anchor);
    }

    public void ShowStart(ShowAnchor? anchor = null)
    {
        idleTrimTimer?.Stop();
        RefreshPinned();
        // 刚登录时 Shell 未就绪而没取到的磁贴图标，在这里补取
        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles)
                if (t.Icon == null) LoadIcon(t);
        if (!IsVisible && listPeek) { listPeek = false; ApplyListState(); }
        if (!ListHidden)
        {
            if (!appsLoaded) _ = EnsureAppsLoadedAsync();
            else if (listIconsCleared) EnsureVisibleAppIcons();
        }
        anchor = ResolveAnchor(anchor);
        currentAnchor = anchor;
        var rect = ComputeRect(anchor);


        if (IsVisible)
        {
            Place(rect);
            Activate();
            RestoreStartupDialog();
            return;
        }

        SearchBox.Text = "";
        LetterOverlay.Visibility = Visibility.Collapsed;
        // 分层窗口显示时会先贴出上次隐藏前的旧画面、亚克力模糊也比 WPF 内容早出现；
        // 所以先用 DWM 隐身（cloak）显示，等内容画好后再取消隐身并开始滑入
        Cloak(true);
        Place(rect);           // 先移到目标显示器（触发 DPI 切换）
        Show();
        shown = true;
        Live?.Start();
        UpdateLayout();
        if (snapOnShow) { snapOnShow = false; SnapWidthToGroups(); }
        Place(ComputeRect(anchor)); // DPI 切换、完成首次排版后再精确定位
        Activate();
        Native.ForceForeground(Hwnd);
        SearchBox.Focus();
        if (string.IsNullOrEmpty(SearchBox.Text)) AppList.SelectedIndex = -1; // 不搜索时没有选中项
        if (AppList.Items.Count > 0) AppList.ScrollIntoView(AppList.Items[0]);
        TileScroller.ScrollToTop();
        PlayShowAnimation(anchor.Monitor.Edge);
        RestoreStartupDialog();
    }

    public void HideStart()
    {
        shown = false;
        if (!IsVisible) return;
        StopSlide();
        CloseOpenMenus();
        CloseUndo();
        Live?.Stop();
        DragGhost.Visibility = Visibility.Collapsed;
        DragGhost.Source = null;
        if (listClock != null) ApplyListState(); // 动画中途隐藏：直接到终态
        startupDialog?.Hide(); // 保留未保存的内容，下次打开开始屏幕时还原
        Hide();
        ConfigStore.Save(cfg);
        ScheduleIdleTrim();
    }

    /// <summary>窗口隐藏 5 秒后仍处于后台时，释放应用列表临时图标并裁剪进程工作集</summary>
    public void ScheduleIdleTrim()
    {
        idleTrimTimer ??= new DispatcherTimer { Interval = TimeSpan.FromSeconds(5) };
        idleTrimTimer.Stop();
        idleTrimTimer.Tick -= IdleTrim_Tick;
        idleTrimTimer.Tick += IdleTrim_Tick;
        idleTrimTimer.Start();
    }

    void IdleTrim_Tick(object? sender, EventArgs e)
    {
        idleTrimTimer?.Stop();
        if (IsVisible || KeepOpen) return;
        TrimMemoryWhenIdle();
    }

    void TrimMemoryWhenIdle()
    {
        // 清理应用列表的临时图标缓存（磁贴图标保留在常驻缓存中，下次打开仍瞬间显示）
        if (appsLoaded)
        {
            foreach (var a in allApps) a.Icon = null;
            foreach (var r in appRoots) r.Icon = null;
            listIconsCleared = true;
        }
        IconLoader.ClearTransientCache();

        // 强制回收并压缩托管堆（含大对象堆），再通知操作系统将闲置页移出工作集
        GCSettings.LargeObjectHeapCompactionMode = GCLargeObjectHeapCompactionMode.CompactOnce;
        GC.Collect(GC.MaxGeneration, GCCollectionMode.Aggressive, blocking: true, compacting: true);
        GC.WaitForPendingFinalizers();
        GC.Collect(GC.MaxGeneration, GCCollectionMode.Aggressive, blocking: true, compacting: true);
        try { Native.EmptyWorkingSet(Native.GetCurrentProcess()); } catch { }
    }

    /// <summary>DWM 隐身：窗口照常渲染，但不合成到屏幕上（含亚克力模糊）</summary>
    void Cloak(bool on)
    {
        var h = new WindowInteropHelper(this).EnsureHandle();
        cloaked = on;
        int v = on ? 1 : 0;
        Native.DwmSetWindowAttribute(h, 13 /* DWMWA_CLOAK */, ref v, sizeof(int));
    }

    const uint SWP_NOZORDER = 0x4, SWP_NOSIZE = 0x1;
    const int WM_NCHITTEST = 0x0084, WM_NCLBUTTONDOWN = 0x00A1, WM_SETCURSOR = 0x0020,
              HTLEFT = 10, HTRIGHT = 11, HTTOP = 12, HTTOPLEFT = 13, HTTOPRIGHT = 14,
              HTBOTTOM = 15, HTBOTTOMLEFT = 16, HTBOTTOMRIGHT = 17;

    /// <summary>窗口外沿 6px（按 DPI 缩放）为调整大小区域，四角放大到 12px 方便抓取</summary>
    int ResizeHitTest(IntPtr hwnd, IntPtr lParam)
    {
        int x = (short)(lParam.ToInt64() & 0xFFFF), y = (short)((lParam.ToInt64() >> 16) & 0xFFFF);
        if (!Native.GetWindowRect(hwnd, out var r)) return 0;
        double s = VisualTreeHelper.GetDpi(this).DpiScaleX;
        int b = (int)Math.Ceiling(6 * s), corner = (int)Math.Ceiling(12 * s);
        bool left = x < r.l + b, right = x >= r.r - b, top = y < r.t + b, bottom = y >= r.b - b;
        bool nearL = x < r.l + corner, nearR = x >= r.r - corner, nearT = y < r.t + corner, nearB = y >= r.b - corner;
        if ((top && nearL) || (left && nearT)) return HTTOPLEFT;
        if ((top && nearR) || (right && nearT)) return HTTOPRIGHT;
        if ((bottom && nearL) || (left && nearB)) return HTBOTTOMLEFT;
        if ((bottom && nearR) || (right && nearB)) return HTBOTTOMRIGHT;
        if (left) return HTLEFT;
        if (right) return HTRIGHT;
        if (top) return HTTOP;
        if (bottom) return HTBOTTOM;
        return 0;
    }
    bool userResizing;

    IntPtr SizeMoveHook(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        // 不用 WindowChrome（它会重设窗口区域，覆盖圆角裁剪），自行把边缘报告为调整大小区域
        if (msg == WM_NCHITTEST && IsVisible)
        {
            int hit = ResizeHitTest(hwnd, lParam);
            if (hit != 0) { handled = true; return hit; }
        }
        else if (msg == WM_SETCURSOR && resizeHit == 0)
        {
            // 悬停在边缘时就显示调整大小光标（WPF 默认会把光标重置为箭头）
            int ht = (short)(lParam.ToInt64() & 0xFFFF);
            int id = ht switch
            {
                HTLEFT or HTRIGHT => 32644,             // IDC_SIZEWE
                HTTOP or HTBOTTOM => 32645,             // IDC_SIZENS
                HTTOPLEFT or HTBOTTOMRIGHT => 32642,    // IDC_SIZENWSE
                HTTOPRIGHT or HTBOTTOMLEFT => 32643,    // IDC_SIZENESW
                _ => 0,
            };
            if (id != 0)
            {
                Native.SetCursor(Native.LoadCursor(IntPtr.Zero, id));
                handled = true;
                return (IntPtr)1;
            }
        }
        else if (msg == WM_NCLBUTTONDOWN && wParam.ToInt32() is >= HTLEFT and <= HTBOTTOMRIGHT)
        {
            // 窗口没有 WS_THICKFRAME（否则系统边框会破坏圆角），系统不会进入调整大小循环，自己处理
            handled = true;
            BeginResize(wParam.ToInt32());
        }
        return IntPtr.Zero;
    }

    int resizeHit;
    Native.RECT resizeStartRect;
    Native.POINT resizeStartPt;

    void BeginResize(int hit)
    {
        if (!Native.GetWindowRect(Hwnd, out resizeStartRect) || !Native.GetCursorPos(out resizeStartPt)) return;
        resizeHit = hit;
        userResizing = true;
        FreezeGroupPositions(); // 固定各分组所在栏，宽度变化时才能“并入前一栏 / 回到原栏”
        HookGroupsPanel();
        Mouse.OverrideCursor = hit switch
        {
            HTLEFT or HTRIGHT => Cursors.SizeWE,
            HTTOP or HTBOTTOM => Cursors.SizeNS,
            HTTOPLEFT or HTBOTTOMRIGHT => Cursors.SizeNWSE,
            _ => Cursors.SizeNESW,
        };
        CaptureMouse();
    }

    void ResizeMove()
    {
        if (resizeHit == 0 || !Native.GetCursorPos(out var p)) return;
        int dx = p.x - resizeStartPt.x, dy = p.y - resizeStartPt.y;
        var r = resizeStartRect;
        double s = VisualTreeHelper.GetDpi(this).DpiScaleX;
        int minW = (int)(MinWidth * s), minH = (int)(MinHeight * s);
        int l = r.l, t = r.t, rr = r.r, b = r.b;
        if (resizeHit is HTLEFT or HTTOPLEFT or HTBOTTOMLEFT) l = Math.Min(r.l + dx, r.r - minW);
        if (resizeHit is HTRIGHT or HTTOPRIGHT or HTBOTTOMRIGHT) rr = Math.Max(r.r + dx, r.l + minW);
        if (resizeHit is HTTOP or HTTOPLEFT or HTTOPRIGHT) t = Math.Min(r.t + dy, r.b - minH);
        if (resizeHit is HTBOTTOM or HTBOTTOMLEFT or HTBOTTOMRIGHT) b = Math.Max(r.b + dy, r.t + minH);
        Native.SetWindowPos(Hwnd, IntPtr.Zero, l, t, rr - l, b - t, SWP_NOZORDER | Native.SWP_NOACTIVATE);
    }

    /// <summary>
    /// 松开鼠标：把新尺寸（DIP，与显示器缩放无关）写入配置，
    /// 再按对齐方式重新贴靠任务栏（例如拖了底边也会回到任务栏上方）。
    /// </summary>
    void EndResize()
    {
        if (resizeHit == 0) return;
        bool verticalOnly = resizeHit is HTTOP or HTBOTTOM;
        resizeHit = 0;
        userResizing = false;
        Mouse.OverrideCursor = null;
        if (IsMouseCaptured) ReleaseMouseCapture();
        // 只拖了上 / 下边时不改宽度：窗口可能正受屏幕宽度限制，实际宽度小于设定宽度
        if (!verticalOnly) cfg.Width = Math.Round(ActualWidth + ListOffset);
        cfg.Height = Math.Round(ActualHeight);
        SnapWidthToGroups(); // 宽度收到最右侧有分组的那一栏
        ConfigStore.Save(cfg);
        Relayout();
    }

    GroupsPanel? hookedGroupsPanel;

    void HookGroupsPanel()
    {
        var gp = FindChild<GroupsPanel>(GroupsHost);
        if (gp == null || gp == hookedGroupsPanel) return;
        if (hookedGroupsPanel != null) hookedGroupsPanel.ColumnCountChanged -= GroupColumnsChanged;
        hookedGroupsPanel = gp;
        gp.ColumnCountChanged += GroupColumnsChanged;
    }

    /// <summary>
    /// 拖动加宽到能多放一栏时：原先因宽度不够并入前一栏的分组自动回到原栏（面板按 Column 自动处理）；
    /// 若新栏仍是空的，把前一栏最下面的分组移过去（前一栏至少有 2 个分组时）。
    /// </summary>
    void GroupColumnsChanged(int oldN, int newN)
    {
        if (resizeHit == 0 || newN <= oldN || hookedGroupsPanel is not { } gp) return;
        bool changed = false;
        for (int k = oldN; k < newN; k++)
        {
            bool Occupied(int col) => cfg.Groups.Select((g, i) => gp.ColumnOf(g, i)).Contains(col);
            if (Occupied(k) || k == 0) continue;
            var prev = cfg.Groups.Where((g, i) => gp.ColumnOf(g, i) == k - 1).ToList();
            if (prev.Count < 2) continue;
            var last = prev.OrderBy(g => g.LayoutRow).Last();
            last.Column = k;
            last.Row = 0;
            changed = true;
        }
        if (changed) gp.InvalidateMeasure();
    }

    /// <summary>
    /// 能否在分组 g 右侧新开一栏放拖动中的磁贴（x 为鼠标相对 g 左边缘的横坐标）。
    /// 新建后 g 若会收回默认宽度，鼠标须已越过收回后的栏宽；屏幕也须放得下新栏。
    /// 否则新建后鼠标仍落在 g 上，会立刻移回并再次加宽，反复跳动。
    /// </summary>
    bool CanOpenColumnRightOf(TileGroup g, Tile t, double x)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp) return false;
        // 与 ShrinkWidenedGroups 的条件一致（t 会被移走，不计入）
        bool WillShrink(TileGroup o) => o.Cells > TileLayout.GroupCells
            && !o.Tiles.Any(y => y != t && (y.Col ?? y.LayoutCol) + y.ColSpan > TileLayout.GroupCells);
        int col = gp.ColumnOf(g, cfg.Groups.IndexOf(g));
        var widths = ColumnWidths(gp, col + 2, o => WillShrink(o) ? TileLayout.GroupColumnWidth : o.ColumnWidth);
        return (!WillShrink(g) || x >= widths[col]) && FitsScreen(widths.Sum());
    }

    /// <summary>分组 g 加宽为 4 个中磁贴后屏幕是否仍放得下现有各栏（放不下时最右一栏会被并入前一栏，占位随之来回跳动）</summary>
    bool CanWiden(TileGroup g)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp) return false;
        double wide = g.ColumnWidth + (8 - g.EffectiveCells) * TileLayout.Pitch;
        return FitsScreen(ColumnWidths(gp, gp.UsedColumns, o => o == g ? wide : o.ColumnWidth).Sum());
    }

    /// <summary>前 count 栏各自的宽度，分组宽度由 widthOf 给出</summary>
    double[] ColumnWidths(GroupsPanel gp, int count, Func<TileGroup, double> widthOf)
    {
        var widths = new double[count];
        Array.Fill(widths, TileLayout.GroupColumnWidth);
        for (int i = 0; i < cfg.Groups.Count; i++)
        {
            var o = cfg.Groups[i];
            int k = o.Column ?? gp.ColumnOf(o, i);
            if (k < count) widths[k] = Math.Max(widths[k], widthOf(o));
        }
        return widths;
    }

    /// <summary>分组区总宽为 boardWidth 时，窗口在当前显示器上是否放得下</summary>
    bool FitsScreen(double boardWidth)
    {
        if (currentAnchor is not { } a) return true;
        double s = a.Monitor.Scale;
        double maxWidth = (a.Monitor.Work.W - 2 * (int)Math.Round(cfg.Margin * s)) / s + ListOffset;
        return BoardChrome() + boardWidth <= maxWidth + GroupsPanel.ColumnFitTolerance;
    }

    /// <summary>在分组 g 右侧一栏实时新建分组（与 g 顶部对齐），把拖动中的磁贴放进去，窗口随之加宽</summary>
    void NewGroupRightOf(TileGroup g, Tile t)
    {
        CancelWiden();
        ClearSwap();
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp) return;
        if (g == tempGroup) return; // 已经在新建的分组里
        int col = gp.ColumnOf(g, cfg.Groups.IndexOf(g)) + 1;
        if (tempGroup != null && tempGroup.Column == col && tempGroup.Tiles.Contains(t)) return; // 已在右侧新栏，不重复移入
        FreezeGroupPositions();
        GroupOf(t)?.Tiles.Remove(t);
        t.Row = 0;
        t.Col = 0;
        tempGroup ??= new TileGroup { Name = "新分组" };
        tempGroup.Column = col;
        tempGroup.Row = Math.Max(0, g.Row ?? g.LayoutRow);
        if (!cfg.Groups.Contains(tempGroup)) cfg.Groups.Add(tempGroup);
        if (!tempGroup.Tiles.Contains(t)) tempGroup.Tiles.Add(t);
        boardHoverSince = null;
        gp.InvalidateMeasure();
        ShrinkWidenedGroups(null, true);
        EnsureWidthForGroups();
    }

    /// <summary>
    /// 拖动中实时收回：已加宽为 4 个中磁贴、但第 7、8 列已没有磁贴的分组恢复默认宽度，窗口宽度随之收回。
    /// current 为拖动磁贴当前所在的分组，currentAllowed 为 false 时暂不收回它（影像仍压在加宽区域上）。
    /// </summary>
    void ShrinkWidenedGroups(TileGroup? current, bool currentAllowed)
    {
        bool changed = false;
        foreach (var g in cfg.Groups)
        {
            if (g.Cells is not { } cells || cells <= TileLayout.GroupCells) continue;
            if (g == current && !currentAllowed) continue;
            if (g.Tiles.Any(x => (x.Col ?? x.LayoutCol) + x.ColSpan > TileLayout.GroupCells)) continue;
            g.Cells = null;
            changed = true;
        }
        if (!changed || FindChild<GroupsPanel>(GroupsHost) is not { } gp) return;
        gp.InvalidateMeasure();
        double old = cfg.Width;
        SnapWidthToGroups();
        if (cfg.Width != old) Relayout();
    }

    /// <summary>磁贴大小改变后重新排布所在分组（与其重叠的磁贴被推开），并保存新的位置</summary>
    void RelayoutGroupOf(Tile t)
    {
        if (GroupOf(t) is not { } g) return;
        if (GroupsHost.ItemContainerGenerator.ContainerFromItem(g) is DependencyObject box && FindChild<TilePanel>(box) is { } panel)
            panel.InvalidateMeasure();
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        UpdateLayout();
        foreach (var x in g.Tiles)
            if (x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }
        if (CompactEmptyRows(g))
        {
            FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
            UpdateLayout();
        }
    }

    /// <summary>
    /// 消除分组中的完全空行（以最小单元格 1 行为单位）：
    /// 找出没有任何磁贴覆盖的行并删除，将其下方的磁贴按上方累计空行数整体上移，
    /// 保持各磁贴之间的相对位置不变且不会产生重叠。
    /// </summary>
    bool CompactEmptyRows(TileGroup g)
    {
        if (g.Tiles.Count == 0) return false;
        // 确保参与计算的磁贴都有确定的行号
        foreach (var x in g.Tiles)
            if (x.Row == null && x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }

        int maxRow = 0;
        foreach (var x in g.Tiles)
            if (x.Row is { } r) maxRow = Math.Max(maxRow, r + x.RowSpan);
        if (maxRow <= 0) return false;

        // 标记每一个单元格行是否被任意磁贴占用
        var occupied = new bool[maxRow];
        foreach (var x in g.Tiles)
        {
            if (x.Row is not { } r) continue;
            int from = Math.Max(0, r), to = Math.Min(maxRow, r + x.RowSpan);
            for (int y = from; y < to; y++) occupied[y] = true;
        }

        // 计算每一行上方累计有多少个完全空白的行
        var shift = new int[maxRow];
        int empty = 0;
        for (int y = 0; y < maxRow; y++)
        {
            shift[y] = empty;
            if (!occupied[y]) empty++;
        }
        if (empty == 0) return false;

        bool changed = false;
        foreach (var x in g.Tiles)
        {
            if (x.Row is { } r && r >= 0 && r < maxRow && shift[r] > 0)
            {
                x.Row = r - shift[r];
                changed = true;
            }
        }
        if (changed && GroupsHost.ItemContainerGenerator.ContainerFromItem(g) is DependencyObject box && FindChild<TilePanel>(box) is { } panel)
            panel.InvalidateMeasure();
        return changed;
    }

    /// <summary>分组变宽后窗口放不下时立即加宽窗口，避免最右侧的分组被并入前一栏</summary>
    void EnsureWidthForGroups()
    {
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp || gp.ActualWidth <= 0) return;
        double need = BoardChrome() + gp.RequiredWidth(cfg.Groups) - cfg.Width;
        if (need <= 0.5) return; // 设定宽度已足够（实际窗口可能受屏幕宽度限制）
        cfg.Width = Math.Round(cfg.Width + need + 0.5);
        Relayout();
    }

    /// <summary>分组里已没有放到第 7、8 列的磁贴时，恢复为默认宽度</summary>
    void NormalizeGroupWidths()
    {
        foreach (var g in cfg.Groups)
        {
            if (g.Cells is not { } cells || cells <= TileLayout.GroupCells) continue;
            bool needs = g.Tiles.Any(t => (t.Col ?? t.LayoutCol) + t.ColSpan > TileLayout.GroupCells);
            if (!needs) g.Cells = null;
        }
    }

    /// <summary>把窗口宽度收到最右侧有分组的那一栏（松开鼠标 / 改分组宽度后）</summary>
    void SnapWidthToGroups()
    {
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp || gp.ActualWidth <= 0) return;
        UpdateLayout();
        // 按设定宽度（而不是窗口实际宽度）计算：受屏幕限制时保留设定值，空间足够后能恢复原来的栏数
        double target = SnappedWidth(cfg.Width);
        double delta = cfg.Width - target;
        if (delta >= 0 && delta < 1) return;                      // 已贴合
        if (delta < 0 && delta > -GroupsPanel.ColumnFitTolerance / 2) return; // 略窄但在容差内，栏数不受影响
        // 向上取整，保证不会因取整比所需宽度窄
        cfg.Width = Math.Max(MinWidth, Math.Ceiling(target));
    }

    /// <summary>取消固定 / 删除分组后：收回不再需要的加宽，并把窗口宽度收到最右侧有分组的那一栏</summary>
    void SnapAfterRemoval()
    {
        NormalizeGroupWidths();
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        if (!IsVisible) { snapOnShow = true; return; } // 未显示时没有可靠的布局尺寸，下次显示时再贴合
        double old = cfg.Width;
        SnapWidthToGroups();
        if (cfg.Width != old) Relayout();
    }

    double boardChrome = 363;
    /// <summary>窗口宽度中除分组区以外的部分（左侧栏、应用列表、边距；按列表展开计算，与 cfg.Width 一致）</summary>
    double BoardChrome()
    {
        // 列表收起 / 展开动画期间尺寸是临时的，沿用上次的值
        if (listClock == null && FindChild<GroupsPanel>(GroupsHost) is { ActualWidth: > 0 } gp && ActualWidth > 0)
            boardChrome = ActualWidth - ListColumn.ActualWidth + ListWidth - gp.ActualWidth;
        return boardChrome;
    }

    /// <summary>窗口宽度不超过 width（含应用列表）时，刚好容纳放得下的各栏所需的窗口宽度</summary>
    double SnappedWidth(double width)
    {
        int count = FindChild<GroupsPanel>(GroupsHost)?.ColumnCount ?? 1;
        double chrome = BoardChrome();
        int n = GroupsPanel.FittingColumns(cfg.Groups, count, width - chrome);
        return chrome + GroupsPanel.WidthOfColumns(cfg.Groups, count, n);
    }

    /// <summary>设置改变后，若正在显示则按新尺寸 / 位置重新摆放</summary>
    public void Relayout()
    {
        if (IsVisible && currentAnchor != null)
        {
            // 重新读取显示器信息（工作区可能已变化）
            var a = currentAnchor with { Monitor = Monitors.FromHandle(currentAnchor.Monitor.Handle) };
            Place(ComputeRect(a));
        }
    }

    // 弹出动画：移动整个窗口（而不是窗口内容），这样窗口级的亚克力模糊背景与内容一起滑入，
    // 不会先出现一层背景、内容再滑进来
    Rect32 slideTarget;
    (int dx, int dy) slideFrom;
    Stopwatch? slideClock;
    const double SlideMs = 200;

    void PlayShowAnimation(TaskbarEdge edge)
    {
        StopSlide();
        double s = VisualTreeHelper.GetDpi(this).DpiScaleX;
        int d = (int)Math.Round(36 * s);
        slideFrom = edge switch
        {
            TaskbarEdge.Top => (0, -d),
            TaskbarEdge.Left => (-d, 0),
            TaskbarEdge.Right => (d, 0),
            _ => (0, d),
        };
        Native.GetWindowRect(Hwnd, out var r);
        slideTarget = new Rect32(r.l, r.t, r.r, r.b);
        MoveSlide(0);
        sliding = true;
        slideWarmup = 3;
        slideClock = null;
        CompositionTarget.Rendering += SlideFrame;
    }

    bool sliding;
    int slideWarmup;

    void SlideFrame(object? sender, EventArgs e)
    {
        if (slideWarmup > 0)
        {
            // 隐身状态下等几帧，让内容在起始位置画好并提交，再取消隐身开始滑入
            if (--slideWarmup == 0) { Reveal(); slideClock = Stopwatch.StartNew(); }
            return;
        }
        if (slideClock == null) return;
        double t = Math.Min(1, slideClock.ElapsedMilliseconds / SlideMs);
        MoveSlide(1 - Math.Pow(1 - t, 3)); // cubic ease-out
        if (t >= 1) StopSlide();
    }

    void MoveSlide(double progress)
    {
        int x = slideTarget.L + (int)Math.Round(slideFrom.dx * (1 - progress));
        int y = slideTarget.T + (int)Math.Round(slideFrom.dy * (1 - progress));
        Native.SetWindowPos(Hwnd, IntPtr.Zero, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | Native.SWP_NOACTIVATE);
    }

    void StopSlide()
    {
        if (!sliding) return;
        sliding = false;
        slideClock = null;
        CompositionTarget.Rendering -= SlideFrame;
        MoveSlide(1);
        if (IsVisible) Reveal();
    }

    bool cloaked;

    /// <summary>
    /// 取消隐身并重新激活：隐身状态下的窗口无法成为前台窗口（之前的 Activate 会失败），
    /// 不是前台就收不到失去焦点事件，点击桌面等外部区域也就不会收起。
    /// </summary>
    void Reveal()
    {
        if (!cloaked) return;
        Cloak(false);
        Activate();
        Native.ForceForeground(Hwnd);
        SearchBox.Focus();
    }

    /// <summary>计算窗口在目标显示器上的物理像素矩形：贴着该显示器的任务栏，按对齐方式水平（或竖直）摆放</summary>
    Rect32 ComputeRect(ShowAnchor a)
    {
        var m = a.Monitor;
        var w = m.Work;
        double s = m.Scale;
        int gap = (int)Math.Round(cfg.Margin * s);
        int maxWidth = w.W - 2 * gap;
        int width = (int)((cfg.Width - ListOffset) * s);
        if (width > maxWidth)
        {
            // 屏幕放不下全部栏：收到放得下的那几栏，右侧不留空白（设定宽度不变，调小磁贴或换大屏后自动恢复）
            double fit = Math.Max(MinWidth, SnappedWidth(maxWidth / s + ListOffset) - ListOffset);
            width = Math.Min(maxWidth, (int)Math.Ceiling(fit * s));
        }
        int height = (int)Math.Min(cfg.Height * s, w.H - 2 * gap);

        string align = cfg.Alignment == "Auto"
            ? (ThemeHelper.IsTaskbarCentered() ? "Center" : "Left")
            : cfg.Alignment;

        static int Clamp(int v, int min, int max) => Math.Max(min, Math.Min(v, max));

        int x, y;
        if (m.Edge is TaskbarEdge.Bottom or TaskbarEdge.Top)
        {
            int minX = w.L + gap, maxX = w.R - width - gap;
            x = align switch
            {
                "Center" => w.L + (w.W - width) / 2,
                "Right" => maxX,
                "Button" when a.Button is { } b => Clamp(b.L, minX, maxX),
                _ => minX,
            };
            y = m.Edge == TaskbarEdge.Top ? w.T + gap : w.B - height - gap;
        }
        else
        {
            // 竖向任务栏（第三方工具可实现）：贴边，竖直方向按对齐方式
            int minY = w.T + gap, maxY = w.B - height - gap;
            y = align switch
            {
                "Center" => w.T + (w.H - height) / 2,
                "Right" => maxY,
                "Button" when a.Button is { } b => Clamp(b.T, minY, maxY),
                _ => minY,
            };
            x = m.Edge == TaskbarEdge.Left ? w.L + gap : w.R - width - gap;
        }
        return new Rect32(x, y, x + width, y + height);
    }

    /// <summary>
    /// 移动到目标矩形。跨越不同 DPI 的显示器时，WPF 会在 WM_DPICHANGED 中按比例改写窗口大小，
    /// 因此移动后校验实际矩形，不一致就再设置一次。
    /// </summary>
    void Place(Rect32 r)
    {
        StopSlide();
        for (int i = 0; i < 3; i++)
        {
            Native.SetWindowPos(Hwnd, Native.HWND_TOPMOST, r.L, r.T, r.W, r.H, Native.SWP_NOACTIVATE);
            Native.GetWindowRect(Hwnd, out var a);
            if (a.l == r.L && a.t == r.T && a.r == r.R && a.b == r.B) break;
        }
        UpdateCorners();
    }

    /// <summary>
    /// Win11 圆角：内容用圆角几何裁剪；窗口本身设置圆角区域，
    /// 这样亚克力模糊（按整个窗口矩形绘制）也会被裁成圆角。
    /// </summary>
    void UpdateCorners()
    {
        bool round = cfg.Style != "Win10";
        double r = ThemeResources.WindowRadius;
        RootGrid.Clip = round && RootGrid.ActualWidth > 0
            ? new RectangleGeometry(new Rect(0, 0, RootGrid.ActualWidth, RootGrid.ActualHeight), r - 1, r - 1)
            : null;

        if (Hwnd == IntPtr.Zero || listRootAnim) return;
        // Win11：让 DWM 自己给窗口（含亚克力模糊）做圆角；分层窗口的模糊不受 SetWindowRgn 裁剪
        int pref = round ? 2 /* DWMWCP_ROUND */ : 1 /* DWMWCP_DONOTROUND */;
        Native.DwmSetWindowAttribute(Hwnd, 33 /* DWMWA_WINDOW_CORNER_PREFERENCE */, ref pref, sizeof(int));
        if (!round)
        {
            Native.SetWindowRgn(Hwnd, IntPtr.Zero, true);
            return;
        }
        Native.GetWindowRect(Hwnd, out var wr);
        double scale = VisualTreeHelper.GetDpi(this).DpiScaleX;
        int d = (int)Math.Round(r * 2 * scale);
        var rgn = Native.CreateRoundRectRgn(0, 0, wr.r - wr.l + 1, wr.b - wr.t + 1, d, d);
        if (Native.SetWindowRgn(Hwnd, rgn, true) == 0) Native.DeleteObject(rgn); // 成功后区域归系统所有
    }

    // ===================== 外观 =====================

    uint accentTint;

    /// <summary>
    /// 模糊保持常开：在窗口可见时重新开启模糊，系统会忽略窗口的圆角区域、按矩形绘制。
    /// 弹出时用 DWM 隐身遮住尚未画好的内容，而不是开关模糊。
    /// </summary>
    void SetBlur()
    {
        if (Hwnd == IntPtr.Zero) return;
        Native.SetAccent(Hwnd, cfg.BlurBackground, accentTint);
        UpdateCorners();
    }

    int appliedGroupCells;

    /// <summary>应用小磁贴基准尺寸：磁贴、图标、分组宽度按比例变化，窗口宽度同步增减以保持原有栏数</summary>
    void ApplyTileCell()
    {
        if (TileLayout.Normalize(cfg.TileCell) == TileLayout.Cell) return;
        var gp = FindChild<GroupsPanel>(GroupsHost);
        double oldPitch = TileLayout.Pitch;
        // 按设定宽度能放下的栏数增减窗口宽度，与是否受屏幕限制无关
        int count = gp?.ColumnCount ?? 1;
        int columns = GroupsPanel.FittingColumns(cfg.Groups, count, cfg.Width - BoardChrome());
        double oldWidth = GroupsPanel.WidthOfColumns(cfg.Groups, count, columns);
        TileLayout.Cell = cfg.TileCell;
        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles) t.RefreshSize();
        if (gp == null) return;
        gp.Rescale(oldPitch);
        // 磁贴位置由面板按格子计算，尺寸变化不会自动触发重排
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(gp); i++)
            FindChild<TilePanel>(VisualTreeHelper.GetChild(gp, i))?.InvalidateMeasure();
        cfg.Width = Math.Max(560, cfg.Width + GroupsPanel.WidthOfColumns(cfg.Groups, count, columns) - oldWidth);
    }

    /// <summary>磁贴当前显示尺寸需要的图标像素：普通按 2 倍取（200% DPI 下也清晰），大磁贴图标本身较大，约 1.3 倍即可</summary>
    int IconPixelsFor(Tile t)
    {
        double dip = cfg.TileContentLayout == "Fill" ? t.PixelHeight - 2 * t.FillPadding.Top : t.IconSize;
        double want = dip * (t.Size == TileSize.Large ? 1.33 : 2);
        return want <= 64 ? 64 : want <= 96 ? 96 : want <= 128 ? 128 : 256;
    }

    /// <summary>布局或基准尺寸改变后，按新尺寸重新取图标（取到之前先用旧图标，避免闪烁）</summary>
    void ReloadResizedIcons()
    {
        var stale = cfg.Groups.SelectMany(g => g.Tiles)
            .Where(t => t.Kind == TileKind.App && t.IconPixels != 0 && t.IconPixels != IconPixelsFor(t)).ToList();
        if (stale.Count == 0) return;
        IconLoader.ClearPersistentCache(); // 旧尺寸不再需要；其余磁贴仍持有自己的图标
        foreach (var t in stale) LoadIcon(t);
    }

    public void ApplyAppearance()
    {
        ApplyTileCell();
        ThemeResources.Apply(Resources, cfg);
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        if (appliedGroupCells != 0 && appliedGroupCells != TileLayout.GroupCells)
            foreach (var g in cfg.Groups) g.Cells = null;
        foreach (var g in cfg.Groups) g.RefreshCells();
        if (appliedGroupCells != 0 && appliedGroupCells != TileLayout.GroupCells && IsVisible)
        {
            // 分组宽度改了：栏宽随之变化，窗口宽度重新收到最右侧有分组的栏
            Dispatcher.BeginInvoke(DispatcherPriority.Loaded, () =>
            {
                SnapWidthToGroups();
                ConfigStore.Save(cfg);
                Relayout();
            });
        }
        appliedGroupCells = TileLayout.GroupCells;
        bool light = ThemeResources.IsLight(cfg);
        var c = ThemeHelper.ParseColor(cfg.BackgroundColor) ?? ThemeResources.DefaultBackground(light);
        UpdateCorners();
        byte alpha = (byte)Math.Round(Math.Clamp(cfg.BackgroundOpacity, 0, 1) * 255);

        accentTint = ((uint)alpha << 24) | ((uint)c.B << 16) | ((uint)c.G << 8) | c.R;
        SetBlur();
        // 开启模糊时颜色由亚克力着色提供；分层窗口中 alpha=0 的像素会被鼠标穿透，因此至少保留 1
        Root.Background = new SolidColorBrush(cfg.BlurBackground
            ? Color.FromArgb(1, 0, 0, 0)
            : Color.FromArgb(Math.Max(alpha, (byte)1), c.R, c.G, c.B));

        // 左侧栏按钮（电源按钮固定显示）
        RailUserBtn.Visibility = cfg.RailUser ? Visibility.Visible : Visibility.Collapsed;
        RailDocsBtn.Visibility = cfg.RailDocs ? Visibility.Visible : Visibility.Collapsed;
        RailPicsBtn.Visibility = cfg.RailPics ? Visibility.Visible : Visibility.Collapsed;
        RailSettingsBtn.Visibility = cfg.RailSettings ? Visibility.Visible : Visibility.Collapsed;

        ApplyBackgroundImage();
        UpdateBgWidth();
        BgImage.Opacity = Math.Clamp(cfg.BackgroundImageOpacity, 0, 1);

        ThemeHelper.DefaultTileBrush = ThemeHelper.ParseColor(cfg.TileColor) is { } tc
            ? new SolidColorBrush(tc)
            : ThemeHelper.AccentBrush;
        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles)
            {
                t.RefreshBackground();
                t.RefreshTitle();
            }

        ReloadResizedIcons();
    }

    string? loadedImagePath;
    ImageSource? loadedImage;
    Size loadedImagePixels;     // 原图像素尺寸（解码时会缩放，平铺 / 居中要按原尺寸显示）

    void ApplyBackgroundImage()
    {
        var image = LoadBackgroundImage(cfg.BackgroundImage);
        BgImage.Background = image == null ? null : CreateBackgroundBrush(image);
    }

    Brush CreateBackgroundBrush(ImageSource image)
    {
        var dpi = VisualTreeHelper.GetDpi(this);
        var natural = new Rect(0, 0, loadedImagePixels.Width / dpi.DpiScaleX, loadedImagePixels.Height / dpi.DpiScaleY);
        switch (cfg.BackgroundImageFit)
        {
            case "Fit":
                return new ImageBrush(image) { Stretch = Stretch.Uniform };
            case "Stretch":
                return new ImageBrush(image) { Stretch = Stretch.Fill };
            case "Tile":
                return new ImageBrush(image) { TileMode = TileMode.Tile, ViewportUnits = BrushMappingMode.Absolute, Viewport = natural };
            case "Center":
                return new ImageBrush(new DrawingImage(new ImageDrawing(image, natural))) { Stretch = Stretch.None };
            default:
                return new ImageBrush(image) { Stretch = Stretch.UniformToFill };
        }
    }

    ImageSource? LoadBackgroundImage(string? path)
    {
        if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return null;
        if (path == loadedImagePath) return loadedImage;
        try
        {
            var bi = new System.Windows.Media.Imaging.BitmapImage();
            bi.BeginInit();
            bi.CacheOption = System.Windows.Media.Imaging.BitmapCacheOption.OnLoad;
            bi.DecodePixelWidth = 2400;
            bi.UriSource = new Uri(path);
            bi.EndInit();
            bi.Freeze();
            using (var fs = File.OpenRead(path))
            {
                var frame = System.Windows.Media.Imaging.BitmapDecoder.Create(fs,
                    System.Windows.Media.Imaging.BitmapCreateOptions.DelayCreation,
                    System.Windows.Media.Imaging.BitmapCacheOption.None).Frames[0];
                loadedImagePixels = new Size(frame.PixelWidth, frame.PixelHeight);
            }
            loadedImagePath = path;
            return loadedImage = bi;
        }
        catch (Exception ex)
        {
            App.Log(ex);
            return null;
        }
    }

    void CloseOpenMenus()
    {
        if (openMenu is { IsOpen: true } m) m.IsOpen = false;
    }

    T WithDialog<T>(Func<T> f)
    {
        dialogDepth++;
        try { return f(); }
        finally
        {
            dialogDepth--;
            Activate();
        }
    }

    // ===================== 键盘 / 焦点 =====================

    protected override void OnPreviewMouseDown(MouseButtonEventArgs e)
    {
        // 分组重命名输入框激活时，点击窗口内其他区域（包括不可聚焦的空白区域）自动退出编辑并保存
        if (Keyboard.FocusedElement is TextBox tb && tb != SearchBox
            && FindAncestor<TextBox>(e.OriginalSource as DependencyObject) != tb)
        {
            tb.GetBindingExpression(TextBox.TextProperty)?.UpdateSource();
            FocusManager.SetFocusedElement(this, null);
            Keyboard.ClearFocus();
        }
        base.OnPreviewMouseDown(e);
    }

    protected override void OnPreviewKeyDown(KeyEventArgs e)
    {
        base.OnPreviewKeyDown(e);
        if (e.Key == Key.Escape && LetterOverlay.Visibility == Visibility.Visible)
        {
            LetterOverlay.Visibility = Visibility.Collapsed;
            e.Handled = true;
        }
        else if (e.Key == Key.Escape)
        {
            if (SearchBox.IsKeyboardFocused && SearchBox.Text.Length > 0) SearchBox.Text = "";
            else if (Keyboard.FocusedElement is TextBox tb && tb != SearchBox) SearchBox.Focus();
            else HideStart();
            e.Handled = true;
        }
        else if (e.Key == Key.Enter)
        {
            if (SearchBox.IsKeyboardFocused)
            {
                var first = appItems.FirstOrDefault(n => n.Kind == AppNodeKind.App);
                if (first != null) LaunchApp(first);
                e.Handled = true;
            }
            else if (AppList.IsKeyboardFocusWithin && AppList.SelectedItem is AppNode a)
            {
                ActivateNode(a);
                e.Handled = true;
            }
        }
        else if (e.Key == Key.Down && SearchBox.IsKeyboardFocused && AppList.Items.Count > 0)
        {
            AppList.SelectedIndex = 0;
            AppList.UpdateLayout();
            (AppList.ItemContainerGenerator.ContainerFromIndex(0) as ListBoxItem)?.Focus();
            e.Handled = true;
        }
    }

    protected override void OnPreviewTextInput(TextCompositionEventArgs e)
    {
        // 任何位置直接打字 → 进入搜索
        if (Keyboard.FocusedElement is not TextBox && !string.IsNullOrEmpty(e.Text) && !char.IsControl(e.Text[0]))
        {
            SearchBox.Focus();
            SearchBox.Text += e.Text;
            SearchBox.CaretIndex = SearchBox.Text.Length;
            e.Handled = true;
        }
        base.OnPreviewTextInput(e);
    }

    void SearchBox_TextChanged(object sender, TextChangedEventArgs e)
    {
        bool has = SearchBox.Text.Length > 0;
        // 列表收起时：有搜索内容就临时展开，清空后再收起
        if (cfg.AppListCollapsed && IsVisible && has != listPeek)
        {
            listPeek = has;
            AnimateList();
        }
        if (has && !appsLoaded) _ = EnsureAppsLoadedAsync();
        SearchHint.Visibility = has ? Visibility.Collapsed : Visibility.Visible;
        ListHeader.Text = has ? "最佳匹配" : "所有应用";
        LetterOverlay.Visibility = Visibility.Collapsed;
        RebuildAppList();
        if (has && AppList.Items.Count > 0) AppList.SelectedIndex = 0;
        else AppList.SelectedIndex = -1;
    }

    // ===================== 应用列表 =====================

    /// <summary>按需加载应用列表：仅在列表展开、搜索或手动刷新时扫描，避免启动时浪费内存</summary>
    public Task EnsureAppsLoadedAsync() => appsLoaded || appsLoading ? Task.CompletedTask : RefreshAppsAsync();

    public async Task RefreshAppsAsync()
    {
        if (appsLoading) return;
        appsLoading = true;
        LoadingText.Text = "正在加载应用…";
        LoadingText.Visibility = Visibility.Visible;
        try
        {
            var result = await AppCatalog.ScanAsync();
            appRoots = result.Roots;
            allApps = result.AllApps;
            appsLoaded = true;
            listIconsCleared = false;
            RefreshPinned();
            // 不再一次性为全部几百个应用预加载图标，改为由列表可视项 Loaded / DataContextChanged 按需加载
            RebuildAppList();
        }
        catch (Exception ex)
        {
            App.Log(ex);
        }
        finally
        {
            appsLoading = false;
            LoadingText.Visibility = allApps.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
            if (allApps.Count == 0) LoadingText.Text = "无法读取应用列表";
        }
    }

    void AppItem_Loaded(object sender, RoutedEventArgs e)
    {
        if (sender is not ListBoxItem item) return;
        item.DataContextChanged -= AppItem_DataContextChanged;
        item.DataContextChanged += AppItem_DataContextChanged;
        if (item.DataContext is AppNode node) EnsureNodeIcon(node);
    }

    void AppItem_DataContextChanged(object sender, DependencyPropertyChangedEventArgs e)
    {
        if (e.NewValue is AppNode node) EnsureNodeIcon(node);
    }

    /// <summary>仅为当前已生成的列表可视项补加载图标（例如后台闲置清理后重新打开时）</summary>
    void EnsureVisibleAppIcons()
    {
        listIconsCleared = false;
        for (int i = 0; i < AppList.Items.Count; i++)
        {
            if (AppList.ItemContainerGenerator.ContainerFromIndex(i) is ListBoxItem item
                && item.DataContext is AppNode node)
                EnsureNodeIcon(node);
        }
    }

    void EnsureNodeIcon(AppNode node)
    {
        if (ListHidden || node.Kind == AppNodeKind.Header || node.Icon != null || string.IsNullOrWhiteSpace(node.Target))
            return;
        IconLoader.Request(node.Target, 48, img => node.Icon = img, persistent: false);
    }

    /// <summary>浏览模式：字母标题 + 文件夹 + 应用；搜索模式：只列匹配的应用（支持拼音首字母）</summary>
    void RebuildAppList()
    {
        var q = SearchBox.Text.Trim();
        var list = new List<AppNode>();
        if (q.Length == 0)
        {
            string? cur = null;
            foreach (var n in appRoots)
            {
                if (n.Letter != cur)
                {
                    cur = n.Letter;
                    list.Add(new AppNode { Kind = AppNodeKind.Header, Name = cur });
                }
                n.Indented = false;
                list.Add(n);
                if (n.Kind == AppNodeKind.Folder && n.IsExpanded)
                    foreach (var c in n.Children) { c.Indented = true; list.Add(c); }
            }
        }
        else
        {
            var upper = q.ToUpperInvariant();
            int Score(AppNode a) =>
                a.Name.StartsWith(q, StringComparison.OrdinalIgnoreCase) ? 4 :
                a.Initials.StartsWith(upper, StringComparison.Ordinal) ? 3 :
                a.Name.Contains(q, StringComparison.OrdinalIgnoreCase) ? 2 :
                a.Initials.Contains(upper, StringComparison.Ordinal) ? 1 : 0;

            foreach (var a in allApps
                         .Select(a => (a, s: Score(a)))
                         .Where(x => x.s > 0)
                         .OrderByDescending(x => x.s)
                         .ThenBy(x => x.a.Name, AppCatalog.NameComparer)
                         .Select(x => x.a))
            {
                a.Indented = false;
                list.Add(a);
            }
        }
        appItems = new ObservableCollection<AppNode>(list);
        AppList.ItemsSource = appItems;
    }

    void ToggleFolder(AppNode folder)
    {
        int idx = appItems.IndexOf(folder);
        if (idx < 0) return;
        folder.IsExpanded = !folder.IsExpanded;
        if (folder.IsExpanded)
        {
            for (int i = 0; i < folder.Children.Count; i++)
            {
                folder.Children[i].Indented = true;
                appItems.Insert(idx + 1 + i, folder.Children[i]);
            }
        }
        else
        {
            foreach (var c in folder.Children) appItems.Remove(c);
        }
    }

    // ---- 字母跳转 ----

    const string JumpLetters = "#ABCDEFGHIJKLMNOPQRSTUVWXYZ";

    void BuildLetterGrid()
    {
        foreach (var ch in JumpLetters)
        {
            var b = new Button { Content = ch.ToString(), Style = (Style)FindResource("LetterButton") };
            b.Click += Letter_Click;
            LetterPanel.Children.Add(b);
        }
    }

    void ShowLetterGrid()
    {
        var present = appRoots.Select(n => n.Letter).ToHashSet();
        foreach (Button b in LetterPanel.Children) b.IsEnabled = present.Contains((string)b.Content);
        LetterOverlay.Visibility = Visibility.Visible;
    }

    void LetterOverlay_MouseUp(object sender, MouseButtonEventArgs e)
    {
        if (e.OriginalSource == LetterOverlay) LetterOverlay.Visibility = Visibility.Collapsed;
    }

    void Letter_Click(object sender, RoutedEventArgs e)
    {
        LetterOverlay.Visibility = Visibility.Collapsed;
        var letter = (string)((Button)sender).Content;
        var header = appItems.FirstOrDefault(n => n.Kind == AppNodeKind.Header && n.Name == letter);
        if (header == null) return;
        // 先滚到底，再 ScrollIntoView，让标题出现在列表顶部
        if (FindChild<ScrollViewer>(AppList) is { } sv)
        {
            sv.ScrollToBottom();
            AppList.UpdateLayout();
        }
        AppList.ScrollIntoView(header);
    }

    static T? FindChild<T>(DependencyObject parent) where T : DependencyObject
    {
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
        {
            var c = VisualTreeHelper.GetChild(parent, i);
            if (c is T t) return t;
            if (FindChild<T>(c) is { } r) return r;
        }
        return null;
    }

    // ---- 点击 / 拖拽 / 右键 ----

    void ActivateNode(AppNode n)
    {
        switch (n.Kind)
        {
            case AppNodeKind.Header: ShowLetterGrid(); break;
            case AppNodeKind.Folder: ToggleFolder(n); break;
            default: LaunchApp(n); break;
        }
    }

    void LaunchApp(AppNode a)
    {
        HideStart();
        Launcher.Launch(a.Target);
    }

    void AppItem_MouseDown(object sender, MouseButtonEventArgs e)
    {
        pressed = (FrameworkElement)sender;
        pressPoint = e.GetPosition(this);
        dragging = false;
        // 鼠标点击不改变列表选中项：选中高亮只用于键盘导航 / 搜索结果，否则点击后会一直停在高亮状态
        e.Handled = true;
    }

    void AppItem_MouseMove(object sender, MouseEventArgs e)
    {
        if (e.LeftButton != MouseButtonState.Pressed || pressed != sender || dragging) return;
        if (!MovedEnough(e.GetPosition(this))) return;
        if (((FrameworkElement)sender).DataContext is not AppNode { Kind: AppNodeKind.App, Target: not null } a) return;
        var el = (FrameworkElement)sender;
        dragging = true;
        if (IsPinned(a.Target))
        {
            // 已固定：影像标注「已固定」，任何位置都不接受放下（光标显示禁止）
            ShowPinnedGhost(a.Icon);
            el.GiveFeedback += Tile_GiveFeedback;
            dragSource = el;
            try { DragDrop.DoDragDrop(el, new DataObject("TileStart.Pinned", a), DragDropEffects.Copy); }
            finally
            {
                el.GiveFeedback -= Tile_GiveFeedback;
                dragSource = null;
                DragGhost.Visibility = Visibility.Collapsed;
                DragGhost.Source = null;
                dragging = false;
                pressed = null;
            }
            return;
        }
        // 临时磁贴：拖进磁贴区时实时插入作为放置占位，离开磁贴区或取消时移除
        var nt = Tile.CreateApp(a.Name, a.Target!);
        LoadIcon(nt);
        BeginTileDrag(el, nt, isNew: true, icon: a.Icon);
        var result = DragDropEffects.None;
        try { result = DragDrop.DoDragDrop(el, new DataObject(AppFormat, a), DragDropEffects.Copy); }
        finally
        {
            EndTileDrag(result != DragDropEffects.None);
            dragging = false;
            pressed = null;
        }
    }

    void AppItem_MouseUp(object sender, MouseButtonEventArgs e)
    {
        if (pressed == sender && !dragging && ((FrameworkElement)sender).DataContext is AppNode n)
        {
            e.Handled = true;
            ActivateNode(n);
        }
        pressed = null;
    }

    void AppItem_RightClick(object sender, MouseButtonEventArgs e)
    {
        if (((FrameworkElement)sender).DataContext is not AppNode n || n.Kind == AppNodeKind.Header) return;
        e.Handled = true;
        var menu = new ContextMenu();
        if (n.Kind == AppNodeKind.Folder)
        {
            menu.Items.Add(MI(n.IsExpanded ? "折叠" : "展开", () => ToggleFolder(n), glyph: n.IsExpanded ? "\uE70E" : "\uE70D"));
            menu.Items.Add(MI("打开文件夹位置", () => { HideStart(); Launcher.Launch(n.Target); }, glyph: "\uE838"));
        }
        else
        {
            menu.Items.Add(MI("打开", () => LaunchApp(n), glyph: "\uE8A7"));
            if (IsPinned(n.Target))
            {
                menu.Items.Add(new MenuItem { Header = "已固定到开始屏幕", IsEnabled = false, Icon = Glyph("\uE718") });
                menu.Items.Add(MI("从开始屏幕取消固定", () => UnpinTarget(n.Target!), glyph: "\uE77A"));
            }
            else menu.Items.Add(MI("固定到开始屏幕", () => Pin(n.Name, n.Target!), glyph: "\uE718"));
            if (Launcher.IsFileSystemPath(n.Target))
            {
                menu.Items.Add(MI("以管理员身份运行", () => { HideStart(); Launcher.Launch(n.Target, admin: true); }, glyph: "\uE7EF"));
                menu.Items.Add(MI("打开文件位置", () => { HideStart(); Launcher.OpenLocation(n.Target); }, glyph: "\uE838"));
            }
            // 商店应用没有快捷方式文件，不提供删除
            if (AppCatalog.IsInStartMenu(n.Target))
            {
                menu.Items.Add(new Separator());
                menu.Items.Add(MI("删除", () => DeleteApp(n), glyph: "\uE74D"));
            }
        }
        OpenMenu(menu, (FrameworkElement)sender);
    }

    /// <summary>把应用在开始菜单中的快捷方式移到回收站，并从列表和磁贴区移除；不卸载程序本身</summary>
    void DeleteApp(AppNode n)
    {
        string path = n.Target!;
        bool pinned = IsPinned(path);
        string message = "会把它在开始菜单中的快捷方式移到回收站，不会卸载程序。"
                         + (pinned ? "\n已固定的磁贴也会一并取消固定。" : "");
        bool deleted = WithDialog(() =>
        {
            if (!ConfirmDialog.Ask(this, "删除", $"删除「{n.Name}」？", message, "删除", ThemeResources.IsLight(cfg))) return false;
            try
            {
                // 公共开始菜单中的快捷方式可能需要管理员权限，由系统自行弹出授权
                if (File.Exists(path))
                    Microsoft.VisualBasic.FileIO.FileSystem.DeleteFile(path,
                        Microsoft.VisualBasic.FileIO.UIOption.OnlyErrorDialogs,
                        Microsoft.VisualBasic.FileIO.RecycleOption.SendToRecycleBin);
            }
            catch (OperationCanceledException) { } // 用户取消了授权
            catch (Exception ex)
            {
                App.Log(ex);
                MessageBox.Show(this, $"无法删除「{n.Name}」：{ex.Message}", "TileStart", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
            return !File.Exists(path);
        });
        if (!deleted) return;
        RemoveFromAppList(n);
        if (pinned) UnpinTarget(path);
    }

    /// <summary>只移除这一项（以及因此变空的文件夹、字母标题），不重新扫描，保留滚动位置和文件夹展开状态</summary>
    void RemoveFromAppList(AppNode n)
    {
        allApps.Remove(n);
        appItems.Remove(n);
        var root = n;
        if (appRoots.FirstOrDefault(r => r.Children.Contains(n)) is { } folder)
        {
            folder.Children.Remove(n);
            if (folder.Children.Count > 0) return;
            root = folder;
            appItems.Remove(folder);
        }
        appRoots.Remove(root);
        if (appRoots.Any(r => r.Letter == root.Letter)) return;
        if (appItems.FirstOrDefault(i => i.Kind == AppNodeKind.Header && i.Name == root.Letter) is { } header) appItems.Remove(header);
    }

    /// <summary>磁贴区是否已有指向该目标的应用磁贴（拖动中的临时磁贴不算）</summary>
    bool IsPinned(string? target) =>
        !string.IsNullOrEmpty(target) && cfg.Groups.SelectMany(g => g.Tiles)
            .Any(t => t.Kind == TileKind.App && !(dragIsNew && t == dragTile) && string.Equals(t.Target, target, StringComparison.OrdinalIgnoreCase));

    /// <summary>刷新应用列表中的「已固定」标记</summary>
    void RefreshPinned()
    {
        var pinned = cfg.Groups.SelectMany(g => g.Tiles).Where(t => t.Kind == TileKind.App && t.Target != null)
            .Select(t => t.Target!).ToHashSet(StringComparer.OrdinalIgnoreCase);
        foreach (var a in allApps) a.IsPinned = a.Target != null && pinned.Contains(a.Target);
    }

    /// <summary>从外部（如资源管理器右键菜单）固定程序、快捷方式或文件夹；是否弹出开始屏幕并高亮由设置决定</summary>
    public void PinFromExternal(string rawPath)
    {
        if (string.IsNullOrWhiteSpace(rawPath)) return;
        string path = rawPath.Trim().Trim('"');
        if (string.IsNullOrWhiteSpace(path)) return;

        // 统一去掉普通文件夹末尾的反斜杠（根目录如 C:\ 保留），避免同一路径重复固定
        bool isDir = Directory.Exists(path);
        bool isFile = !isDir && File.Exists(path);
        if (!isDir && !isFile) return;

        if (isDir)
            path = Path.TrimEndingDirectorySeparator(path);

        if (cfg.ShowAfterPin) ShowStart();
        else if (!IsVisible)
        {
            PinSilently(path, isDir);
            return;
        }

        // 若已固定过，则直接滚动并闪烁已有磁贴，不重复添加
        foreach (var g in cfg.Groups)
        {
            var existing = g.Tiles.FirstOrDefault(t =>
                t.Kind == TileKind.App && string.Equals(t.Target, path, StringComparison.OrdinalIgnoreCase));
            if (existing != null)
            {
                RevealTile(g, existing);
                return;
            }
        }

        Pin(PinName(path, isDir), path);
    }

    static string PinName(string path, bool isDir)
    {
        string name = isDir
            ? new DirectoryInfo(path).Name
            : Path.GetFileNameWithoutExtension(path);
        return string.IsNullOrWhiteSpace(name) ? Path.GetFileName(path) : name;
    }

    /// <summary>开始屏幕未显示时在后台固定：新磁贴的位置取决于实际排布，所以隐身显示（不抢焦点）完成排布后再隐藏</summary>
    void PinSilently(string path, bool isDir)
    {
        if (!IsPinned(path))
        {
            idleTrimTimer?.Stop();
            ShowActivated = false;
            Cloak(true);
            try
            {
                var anchor = ResolveAnchor(null);
                Place(ComputeRect(anchor));
                Show();
                UpdateLayout();
                Place(ComputeRect(anchor)); // 首次排版、DPI 切换后再按实际尺寸排布
                Pin(PinName(path, isDir), path);
            }
            finally
            {
                Hide();
                ShowActivated = true;
            }
        }
        ScheduleIdleTrim();
    }

    void Pin(string title, string target)
    {
        if (IsPinned(target)) return; // 已固定，不重复添加
        UpdateLayout();
        var g = BottomGroup();
        if (g == null) cfg.Groups.Add(g = new TileGroup { Name = "新分组" });
        var t = Tile.CreateApp(title, target);
        (t.Row, t.Col) = EndSlot(g, t);
        g.Tiles.Add(t);
        LoadIcon(t);
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        UpdateLayout();
        foreach (var x in g.Tiles)
            if (x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }
        ConfigStore.Save(cfg);
        RefreshPinned();
        RevealTile(g, t);
    }

    /// <summary>仿 Win10：屏幕上最下方的分组（底边相同取最右侧的一栏）</summary>
    TileGroup? BottomGroup()
    {
        var gp = FindChild<GroupsPanel>(GroupsHost);
        TileGroup? best = null;
        int bestBottom = -1, bestCol = -1;
        for (int i = 0; i < GroupsHost.Items.Count; i++)
        {
            if (GroupsHost.Items[i] is not TileGroup g || g.LayoutRow < 0) continue;
            double h = (GroupsHost.ItemContainerGenerator.ContainerFromIndex(i) as FrameworkElement)?.ActualHeight ?? 0;
            int bottom = g.LayoutRow + (int)Math.Round(GroupsPanel.SlotHeight(h) / TileLayout.Pitch);
            int col = gp?.ColumnOf(g, i) ?? 0;
            if (bottom > bestBottom || (bottom == bestBottom && col > bestCol)) { best = g; bestBottom = bottom; bestCol = col; }
        }
        return best ?? cfg.Groups.LastOrDefault();
    }

    /// <summary>分组末尾的位置：最后一排最右侧磁贴之后放得下就接在后面，否则另起一排</summary>
    static (int row, int col) EndSlot(TileGroup g, Tile t)
    {
        int cols = Math.Max(4, g.EffectiveCells);
        var tiles = g.Tiles.Where(x => x.LayoutRow >= 0).ToList();
        if (tiles.Count == 0) return (0, 0);
        int bottom = tiles.Max(x => x.LayoutRow + x.RowSpan);
        int r0 = Math.Max(0, bottom - t.RowSpan);
        // 与该排相交的磁贴中最靠右的右边缘
        int right = tiles.Where(x => x.LayoutRow < r0 + t.RowSpan && x.LayoutRow + x.RowSpan > r0)
                         .Select(x => x.LayoutCol + x.ColSpan).DefaultIfEmpty(0).Max();
        return right + t.ColSpan <= cols ? (r0, right) : (bottom, 0);
    }

    /// <summary>滚动到新磁贴并闪烁两下提示位置</summary>
    void RevealTile(TileGroup g, Tile t)
    {
        Dispatcher.BeginInvoke(DispatcherPriority.Loaded, () =>
        {
            if (GroupsHost.ItemContainerGenerator.ContainerFromItem(g) is not DependencyObject box) return;
            if (FindChild<ItemsControl>(box) is not { } tiles || tiles.ItemContainerGenerator.ContainerFromItem(t) is not FrameworkElement el) return;
            el.BringIntoView();
            var blink = new System.Windows.Media.Animation.DoubleAnimation(1, 0.25, TimeSpan.FromMilliseconds(220))
            {
                AutoReverse = true,
                RepeatBehavior = new System.Windows.Media.Animation.RepeatBehavior(2),
                BeginTime = TimeSpan.FromMilliseconds(150),
            };
            blink.Completed += (_, _) => el.BeginAnimation(OpacityProperty, null);
            el.BeginAnimation(OpacityProperty, blink);
        });
    }

    // ===================== 磁贴：点击 / 拖拽 =====================

    void Tile_MouseDown(object sender, MouseButtonEventArgs e)
    {
        pressed = (FrameworkElement)sender;
        pressPoint = e.GetPosition(this);
        dragging = false;
        SetPressed(pressed, true);
    }

    void Tile_MouseMove(object sender, MouseEventArgs e)
    {
        if (e.LeftButton != MouseButtonState.Pressed || pressed != sender || dragging) return;
        if (!MovedEnough(e.GetPosition(this))) return;
        if (((FrameworkElement)sender).DataContext is not Tile t) return;

        var el = (FrameworkElement)sender;
        if (el.RenderTransform is ScaleTransform st && !st.IsFrozen)
        {
            // 立即复原按下时的缩小，避免影像截到缩小状态
            st.BeginAnimation(ScaleTransform.ScaleXProperty, null);
            st.BeginAnimation(ScaleTransform.ScaleYProperty, null);
            st.ScaleX = st.ScaleY = 1;
        }
        dragging = true;
        BeginTileDrag(el, t);
        var result = DragDropEffects.None;
        try { result = DragDrop.DoDragDrop(el, new DataObject(TileFormat, t), DragDropEffects.Move); }
        finally
        {
            EndTileDrag(result != DragDropEffects.None);
            dragging = false;
            pressed = null;
        }
    }

    // ---------- 磁贴拖拽：影像跟随 + 实时重排 ----------

    Tile? dragTile;
    TileGroup? dragOrigGroup;
    int dragOrigIndex;
    Point dragGrabOffset;
    int? dragOrigRow, dragOrigCol;
    Dictionary<TileGroup, int?> dragOrigCells = new(); // 拖动开始时各分组的宽度，取消时还原
    TileGroup? tempGroup;          // 拖到空白区时实时新建的分组
    TileGroup? widenGroup;         // 正等待停留加宽的分组
    DispatcherTimer? widenTimer;   // 停留计时，到时加宽
    const int WidenDelayMs = 400;  // 加宽为 4 个宽前需停留的时间

    void CancelWiden()
    {
        widenGroup = null;
        widenTimer?.Stop();
    }

    /// <summary>在分组第一行右边缘外停留够久：分组加宽为 4 个中磁贴，磁贴放到第一行最右侧，窗口随之加宽</summary>
    void WidenTimer_Tick(object? sender, EventArgs e)
    {
        var g = widenGroup;
        CancelWiden();
        if (g == null || dragTile is not { } t || g.EffectiveCells >= 8) return;
        g.Cells = 8;
        t.Row = 0;
        t.Col = Math.Max(0, 8 - t.ColSpan);
        if (GroupOf(t) != g)
        {
            GroupOf(t)?.Tiles.Remove(t);
            g.Tiles.Add(t);
            DropTempGroupIfEmpty();
        }
        if (GroupsHost.ItemContainerGenerator.ContainerFromItem(g) is DependencyObject box && FindChild<TilePanel>(box) is { } panel)
            panel.InvalidateMeasure();
        ShrinkWidenedGroups(g, false);              // 其他临时加宽的分组收回
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure(); // 栏宽随分组变宽
        EnsureWidthForGroups();
    }
    DateTime? boardHoverSince;     // 在空白区停留的起始时间（停留片刻才新建分组，避免掠过时闪现）
    FrameworkElement? dragSource;

    bool dragIsNew;

    /// <summary>已固定应用的拖动影像：图标底板 + 下方「已固定」字样</summary>
    void ShowPinnedGhost(ImageSource? icon)
    {
        const double box = 64, iconSize = 44, w = 88, h = 92;
        var dpi = VisualTreeHelper.GetDpi(this);
        bool light = ThemeResources.IsLight(cfg);
        var dv = new DrawingVisual();
        using (var dc = dv.RenderOpen())
        {
            var plate = new SolidColorBrush(light ? Color.FromArgb(0xCC, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0xCC, 0x2C, 0x2C, 0x2C));
            double r = Resources["TileCorner"] is CornerRadius cr0 ? Math.Max(cr0.TopLeft, 6) : 6;
            double x0 = (w - box) / 2;
            dc.PushOpacity(0.6);
            dc.DrawRoundedRectangle(plate, null, new Rect(x0, 0, box, box), r, r);
            if (icon != null) dc.DrawImage(icon, new Rect(x0 + (box - iconSize) / 2, (box - iconSize) / 2, iconSize, iconSize));
            dc.Pop();
            var fg = light ? Brushes.Black : Brushes.White;
            var ft = new FormattedText("已固定", System.Globalization.CultureInfo.CurrentUICulture, FlowDirection.LeftToRight,
                new Typeface(FontFamily, FontStyles.Normal, FontWeights.SemiBold, FontStretches.Normal), 12, fg, dpi.PixelsPerDip);
            var tr = new Rect((w - ft.Width - 16) / 2, box + 4, ft.Width + 16, ft.Height + 6);
            dc.DrawRoundedRectangle(plate, null, tr, tr.Height / 2, tr.Height / 2);
            dc.DrawText(ft, new Point(tr.X + 8, tr.Y + 3));
        }
        var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(w * dpi.DpiScaleX), (int)Math.Ceiling(h * dpi.DpiScaleY),
            96 * dpi.DpiScaleX, 96 * dpi.DpiScaleY, PixelFormats.Pbgra32);
        bmp.Render(dv);
        bmp.Freeze();
        dragGrabOffset = new Point(w / 2, box / 2);
        DragGhost.Source = bmp;
        DragGhost.Width = w;
        DragGhost.Height = h;
        DragGhost.Visibility = Visibility.Visible;
        MoveGhost();
    }

    void BeginTileDrag(FrameworkElement el, Tile t, bool isNew = false, ImageSource? icon = null)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is { } holdGp) holdGp.HoldHeight = true;
        dragTile = t;
        dragIsNew = isNew;
        CancelWiden();
        dragOrigGroup = GroupOf(t);
        dragOrigIndex = dragOrigGroup?.Tiles.IndexOf(t) ?? 0;
        dragOrigRow = t.Row;
        dragOrigCol = t.Col;
        t.DragOriginGroup = isNew ? null : dragOrigGroup;
        t.DragOriginRow = t.LayoutRow;
        t.DragOriginCol = t.LayoutCol;
        dragOrigCells = cfg.Groups.ToDictionary(g => g, g => g.Cells);
        tempGroup = null;
        boardHoverSince = null;
        FreezeGroupPositions(); // 分组自动加宽 / 窗口加宽时，其余分组不换栏
        // 把当前自动排列的结果固定为各磁贴的位置，拖动时其余磁贴保持不动（只有被占位的才让开）
        foreach (var g in cfg.Groups)
            foreach (var x in g.Tiles)
                if ((x.Row == null || x.Col == null) && x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }

        var dpi = VisualTreeHelper.GetDpi(this);
        var dv = new DrawingVisual();
        Size size;
        using (var dc = dv.RenderOpen())
        {
            if (isNew)
            {
                // 从应用列表拖：影像只用应用图标（放在一块小圆角底板上，鼠标位于图标中心）
                const double box = 64, iconSize = 44;
                size = new Size(box, box);
                bool light = ThemeResources.IsLight(cfg);
                var plate = new SolidColorBrush(light ? Color.FromArgb(0xCC, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0xCC, 0x2C, 0x2C, 0x2C));
                double r = Resources["TileCorner"] is CornerRadius cr0 ? Math.Max(cr0.TopLeft, 6) : 6;
                dc.DrawRoundedRectangle(plate, null, new Rect(size), r, r);
                if (icon != null)
                    dc.DrawImage(icon, new Rect((box - iconSize) / 2, (box - iconSize) / 2, iconSize, iconSize));
                dragGrabOffset = new Point(box / 2, box / 2);
            }
            else
            {
                // 拍下磁贴当前外观作为跟随影像（透明样式下补一层底色，否则影像只有图标）
                size = new Size(el.ActualWidth, el.ActualHeight);
                var rect = new Rect(size);
                double radius = Resources["TileCorner"] is CornerRadius cr ? cr.TopLeft : 0;
                if (ThemeHelper.TileMode == "Transparent" && string.IsNullOrEmpty(t.Color))
                    dc.DrawRoundedRectangle((Brush)Resources["TileHoverFill"], null, rect, radius, radius);
                dc.DrawRectangle(new VisualBrush(el) { Stretch = Stretch.None, AlignmentX = AlignmentX.Left, AlignmentY = AlignmentY.Top }, null, rect);
                dragGrabOffset = Mouse.GetPosition(el);
            }
        }
        int w = (int)Math.Ceiling(size.Width * dpi.DpiScaleX), h = (int)Math.Ceiling(size.Height * dpi.DpiScaleY);
        var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap(Math.Max(1, w), Math.Max(1, h), 96 * dpi.DpiScaleX, 96 * dpi.DpiScaleY, PixelFormats.Pbgra32);
        bmp.Render(dv);
        bmp.Freeze();
        DragGhost.Source = bmp;
        DragGhost.Width = size.Width;
        DragGhost.Height = size.Height;
        DragGhost.Visibility = Visibility.Visible;
        MoveGhost();

        t.IsDragging = true; // 原位置变为加深的放置占位
        dragSource = el;
        el.GiveFeedback += Tile_GiveFeedback;
    }

    void EndTileDrag(bool dropped)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is { } holdGp) holdGp.HoldHeight = false;
        CancelWiden();
        if (dragSource != null) dragSource.GiveFeedback -= Tile_GiveFeedback;
        dragSource = null;
        DragGhost.Visibility = Visibility.Collapsed;
        DragGhost.Source = null;
        if (dragTile is not { } t) return;

        if (dragIsNew)
        {
            // 从应用列表拖入：只有放下且已在某个分组里才保留
            if (!dropped) GroupOf(t)?.Tiles.Remove(t);
        }
        else if (!dropped && dragOrigGroup != null && cfg.Groups.Contains(dragOrigGroup))
        {
            // 取消（Esc / 放到无效位置）：放回原处
            GroupOf(t)?.Tiles.Remove(t);
            t.Row = dragOrigRow;
            t.Col = dragOrigCol;
            dragOrigGroup.Tiles.Insert(Math.Clamp(dragOrigIndex, 0, dragOrigGroup.Tiles.Count), t);
        }
        if (!dropped)
        {
            ClearSwap();
            // 取消：各分组宽度回到拖动前，窗口随之调整
            foreach (var (og2, cells) in dragOrigCells)
                if (cfg.Groups.Contains(og2)) og2.Cells = cells;
            FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
            UpdateLayout();
            EnsureWidthForGroups();
        }

        var home = GroupOf(t);
        if (dropped && home != null)
        {
            // 放下：把目标分组里所有磁贴的实际位置（含被推开的）保存下来
            UpdateLayout();
            foreach (var x in home.Tiles)
                if (x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }
        }
        ClearSwap();
        t.IsDragging = false;
        t.DragOriginGroup = null;
        // 只清理被这次拖拽拖空的原分组 / 临时分组，不动用户原本就空着的分组
        if (dragOrigGroup is { Tiles.Count: 0 } og && og != home) cfg.Groups.Remove(og);
        if (tempGroup is { Tiles.Count: 0 } tg && tg != home) cfg.Groups.Remove(tg);
        if (dropped)
        {
            // 拖动放下后自动删掉目标分组和原分组中出现的空行，下方图标整体上移
            if (home != null) CompactEmptyRows(home);
            if (dragOrigGroup != null && dragOrigGroup != home && cfg.Groups.Contains(dragOrigGroup))
                CompactEmptyRows(dragOrigGroup);
        }
        tempGroup = null;
        dragTile = null;
        dragOrigGroup = null;
        dragIsNew = false;
        UpdateLayout();
        NormalizeGroupWidths();
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        UpdateLayout();
        double oldWidth = cfg.Width;
        SnapWidthToGroups();
        ConfigStore.Save(cfg);
        RefreshPinned();
        if (cfg.Width != oldWidth) Relayout();
    }

    /// <summary>拖拽期间持续触发（即使鼠标在不接受放置的区域）：移动影像、自定义光标、边缘自动滚动</summary>
    void Tile_GiveFeedback(object sender, GiveFeedbackEventArgs e)
    {
        MoveGhost();
        e.UseDefaultCursors = false;
        Mouse.SetCursor(e.Effects == DragDropEffects.None ? Cursors.No : Cursors.Arrow);
        e.Handled = true;

        var p = CursorIn(TileScroller);
        bool inBoard = p.X >= 0 && p.Y >= 0 && p.X <= TileScroller.ActualWidth && p.Y <= TileScroller.ActualHeight;
        if (dragIsNew && !inBoard && dragTile is { } nt && GroupOf(nt) is { } ng)
        {
            ng.Tiles.Remove(nt);
            DropTempGroupIfEmpty();
        }
        if (p.X >= 0 && p.X <= TileScroller.ActualWidth)
        {
            const double zone = 48;
            if (p.Y < zone && p.Y > -zone) TileScroller.ScrollToVerticalOffset(TileScroller.VerticalOffset - 8);
            else if (p.Y > TileScroller.ActualHeight - zone && p.Y < TileScroller.ActualHeight + zone)
                TileScroller.ScrollToVerticalOffset(TileScroller.VerticalOffset + 8);
        }
    }

    Point CursorIn(Visual v)
    {
        Native.GetCursorPos(out var sp);
        return v.PointFromScreen(new Point(sp.x, sp.y));
    }

    void MoveGhost()
    {
        var p = CursorIn(DragLayer);
        Canvas.SetLeft(DragGhost, p.X - dragGrabOffset.X);
        Canvas.SetTop(DragGhost, p.Y - dragGrabOffset.Y);
    }

    /// <summary>
    /// 自由摆放：按影像左上角所在的网格单元定位占位（中/宽/大磁贴对齐 2x2），
    /// 占用该处的其他磁贴由面板临时向下推开；可以放在空格子里留出间隙。
    /// </summary>
    void LivePlace(TilePanel? panel, TileGroup? g, DragEventArgs e, bool dropping = false)
    {
        if (dragTile is not { } t || panel == null || g == null) return;
        var p = e.GetPosition(panel);
        double ox = dragIsNew ? t.PixelWidth / 2 : dragGrabOffset.X;
        double oy = dragIsNew ? t.PixelHeight / 2 : dragGrabOffset.Y;
        // 以小磁贴的一格为最小单位
        double fx = (p.X - ox) / TileLayout.Pitch, fy = (p.Y - oy) / TileLayout.Pitch;
        int c = (int)Math.Round(fx);
        int r = (int)Math.Round(fy);
        // 迟滞：影像需偏离当前占位超过 0.6 格才换位置，避免停在两格分界处时手抖导致占位（及被挤开的磁贴）来回跳动
        if (GroupOf(t) == g)
        {
            const double stick = 0.6;
            if (t.Row is { } curR && Math.Abs(fy - curR) < stick) r = curR;
            if (t.Col is { } curC && Math.Abs(fx - curC) < stick) c = curC;
        }
        int panelCols = panel.ActualColumns;
        double ghostRight = p.X - ox + t.PixelWidth;
        if (g.EffectiveCells >= 8 && ghostRight > panel.ActualWidth + TileLayout.Pitch / 2 && CanOpenColumnRightOf(g, t, p.X))
        {
            // 已是 4 个中磁贴宽仍继续往右拖：在右侧新建一个分组栏，磁贴放进新分组
            NewGroupRightOf(g, t);
            return;
        }
        // 在分组第一行拖到右边缘之外（阈值比收回时多几像素，避免在边界上来回加宽 / 收回）
        bool wantWiden = !dropping && g.EffectiveCells < 8 && r <= 0 && ghostRight > panel.ActualWidth + TileLayout.Pitch * 0.6 && p.X <= panel.ActualWidth + 2 * TileLayout.Pitch + 24 && CanWiden(g);
        // 拖动中只是掠过时不加宽：需在该位置停留片刻（由计时器触发，鼠标静止也能生效；松手时不加宽），避免窗口跳动
        if (!wantWiden) CancelWiden();
        else if (widenGroup != g)
        {
            widenGroup = g;
            widenTimer ??= new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(WidenDelayMs) };
            widenTimer.Tick -= WidenTimer_Tick;
            widenTimer.Tick += WidenTimer_Tick;
            widenTimer.Stop();
            widenTimer.Start();
        }
        int maxC = Math.Max(0, panelCols - Math.Min(t.ColSpan, panelCols));
        c = Math.Clamp(c, 0, maxC);
        bool sameGroup = GroupOf(t) == g;
        // 只允许放到其余磁贴紧挨着的下一行；按其余磁贴计算，不受占位本身撑高分组的影响
        int maxR = panel.OtherRows;
        bool hasOthers = panel.OtherRows > 0;
        if (r > maxR && hasOthers)
        {
            // 超出分组下方一排：视为空白区，停留片刻后新建分组（松手时立即新建）
            HoverEmpty(dropping);
            return;
        }
        boardHoverSince = null;
        r = Math.Clamp(r, 0, Math.Max(0, maxR));
        c = RowStepCol(g, t, r, c, fx, panelCols);
        (r, c) = SnapAgainstTiles(panel, g, t, r, c, fy, fx, panelCols);

        // 占位已回到 3 个宽的范围内即可收回
        bool shrinkCurrent = c + t.ColSpan <= TileLayout.GroupCells;
        if (sameGroup && t.Row == r && t.Col == c)
        {
            // 位置没变也要检查：影像可能刚完全回到 3 个宽的范围内
            ShrinkWidenedGroups(g, shrinkCurrent);
            return;
        }
        t.Row = r;
        t.Col = c;
        if (!sameGroup)
        {
            GroupOf(t)?.Tiles.Remove(t);
            g.Tiles.Add(t);
            DropTempGroupIfEmpty();
        }
        else panel.InvalidateMeasure();
        // 当前分组只有在影像完全回到 3 个宽的范围内时才收回，避免在边界来回加宽 / 收窄
        ShrinkWidenedGroups(g, shrinkCurrent);
    }

    /// <summary>
    /// 压到同尺寸磁贴时，占位只停在「与它对齐的交换位」或「紧贴它的相邻位」，取离影像最近的一个；
    /// 不会停在与其他磁贴错开半格的位置（左右、上下都一样）。落在交换位时与该磁贴交换。
    /// </summary>
    (int r, int c) SnapAgainstTiles(TilePanel panel, TileGroup g, Tile t, int r, int c, double fy, double fx, int cols)
    {
        int rs = t.RowSpan, cs = Math.Min(t.ColSpan, cols);
        static int Inter(Tile o, int r0, int c0, int rs0, int cs0)
        {
            int ox = Math.Max(0, Math.Min(c0 + cs0, o.Col!.Value + o.ColSpan) - Math.Max(c0, o.Col.Value));
            int oy = Math.Max(0, Math.Min(r0 + rs0, o.Row!.Value + o.RowSpan) - Math.Max(r0, o.Row.Value));
            return ox * oy;
        }
        var others = g.Tiles.Where(o => o != t && o.Row != null && o.Col != null).ToList();
        var hits = others.Where(o => Inter(o, r, c, rs, cs) > 0).ToList();
        Tile? swapWith = null;
        if (hits.Count > 0 && hits.All(o => o.ColSpan == t.ColSpan && o.RowSpan == rs))
        {
            // 候选位置：每个被压到的磁贴本身（交换）及其上下左右紧贴的位置
            var cands = new List<(int r, int c)>();
            foreach (var o in hits)
            {
                int orow = o.Row!.Value, ocol = o.Col!.Value;
                cands.Add((orow, ocol));
                cands.Add((orow, ocol - cs)); cands.Add((orow, ocol + o.ColSpan));
                cands.Add((orow - rs, ocol)); cands.Add((orow + o.RowSpan, ocol));
            }
            double best = double.MaxValue; (int r, int c)? pick = null; Tile? pickSwap = null;
            foreach (var (cr, cc) in cands.Distinct())
            {
                if (cr < 0 || cc < 0 || cc + cs > cols) continue;
                var over = others.Where(x => Inter(x, cr, cc, rs, cs) > 0).ToList();
                Tile? sw = null;
                if (over.Count == 1 && over[0].Row == cr && over[0].Col == cc && over[0].ColSpan == t.ColSpan && over[0].RowSpan == rs) sw = over[0];
                else if (over.Count > 0) continue;
                double d = (cr - fy) * (cr - fy) + (cc - fx) * (cc - fx);
                if (t.Row == cr && t.Col == cc && GroupOf(t) == g) d -= 0.05; // 等距时保持当前位置，避免来回切换
                if (d < best) { best = d; pick = (cr, cc); pickSwap = sw; }
            }
            if (pick is { } p) { (r, c) = p; swapWith = pickSwap; }
        }
        // 跨行交换：对方让到被拖磁贴的起点（同一行内的交换由排布面板的顺移完成）
        if (swapWith != null && t.DragOriginGroup == g && t.DragOriginRow >= 0 && t.DragOriginRow != r)
            SetSwap(panel, swapWith, t.DragOriginRow, t.DragOriginCol);
        else
            SetSwap(panel, null, 0, 0);
        return (r, c);
    }
    /// <summary>
    /// 所在行已排满（除被拖磁贴自身的位置外没有空格）时，水平方向按磁贴自身宽度步进，并与该行其他磁贴对齐；
    /// 行内还有空位时才以小磁贴的一格为步长自由移动。
    /// </summary>
    int RowStepCol(TileGroup g, Tile t, int r, int c, double fx, int cols)
    {
        int rs = t.RowSpan, cs = Math.Min(t.ColSpan, cols);
        if (cs <= 1) return c;
        var band = g.Tiles.Where(o => o != t && o.Row is { } or && o.Col != null && or < r + rs && or + o.RowSpan > r).ToList();
        if (band.Count == 0) return c;
        int free = 0;
        for (int x = 0; x < cols; x++)
            if (!band.Any(o => x >= o.Col!.Value && x < o.Col.Value + o.ColSpan)) free++;
        if (free > cs) return c; // 未排满：保持一格步进
        // 对齐基准：该行同宽磁贴的列
        int off = band.FirstOrDefault(o => o.ColSpan == t.ColSpan)?.Col is { } bc ? ((bc % cs) + cs) % cs : 0;
        int maxC = cols - cs;
        int snapped = off + (int)Math.Round((fx - off) / cs) * cs;
        // 迟滞：已在对齐位置时，影像需越过两格中点再多 0.1 格才换位
        if (GroupOf(t) == g && t.Col is { } cur && t.Row == r && ((cur - off) % cs == 0) && Math.Abs(fx - cur) < cs / 2.0 + 0.1) snapped = cur;
        while (snapped > maxC) snapped -= cs;
        while (snapped < 0) snapped += cs;
        return Math.Clamp(snapped, 0, Math.Max(0, maxC));
    }

    Tile? swapTile;
    void SetSwap(TilePanel? panel, Tile? o, int r, int c)
    {
        if (swapTile == o && (o == null || (o.SwapRow == r && o.SwapCol == c))) return;
        if (swapTile != null) { swapTile.SwapRow = null; swapTile.SwapCol = null; }
        swapTile = o;
        if (o != null) { o.SwapRow = r; o.SwapCol = c; }
        panel?.InvalidateMeasure();
    }

    void ClearSwap()
    {
        if (swapTile == null) return;
        var g = GroupOf(swapTile);
        swapTile.SwapRow = null; swapTile.SwapCol = null; swapTile = null;
        if (g != null && GroupsHost.ItemContainerGenerator.ContainerFromItem(g) is DependencyObject box && FindChild<TilePanel>(box) is { } p)
            p.InvalidateMeasure();
    }

    void DropTempGroupIfEmpty()
    {
        if (tempGroup is { Tiles.Count: 0 } tg)
        {
            cfg.Groups.Remove(tg);
            tempGroup = null;
        }
    }

    /// <summary>鼠标若在某个分组的磁贴区正下方一排以内（水平方向在该分组范围内），返回该分组</summary>
    (TilePanel?, TileGroup?) GroupBelow(DragEventArgs e, TileGroup? except = null)
    {
        var gp = FindChild<GroupsPanel>(GroupsHost);
        int cursorCol = gp?.ColumnAt(e.GetPosition(gp).X) ?? 0;
        // 鼠标所在栏里是否有别的分组。只含拖动磁贴的临时分组也算：否则刚在右侧新栏建好分组，
        // 磁贴又被判回左侧分组（加宽 → 再新建），占位会在两栏之间反复跳动
        bool ColumnHasGroups(int col)
        {
            if (gp == null) return false;
            for (int j = 0; j < GroupsHost.Items.Count; j++)
                if (GroupsHost.Items[j] is TileGroup o && gp.ColumnOf(o, j) == col) return true;
            return false;
        }
        for (int i = 0; i < GroupsHost.Items.Count; i++)
        {
            if (GroupsHost.ItemContainerGenerator.ContainerFromIndex(i) is not FrameworkElement box) continue;
            if (FindChild<TilePanel>(box) is not { } panel || GroupsHost.Items[i] is not TileGroup g || g == except) continue;
            var p = e.GetPosition(panel);
            double width = Math.Max(panel.ActualWidth, panel.ActualColumns * TileLayout.Pitch - TileLayout.Gap);
            // 以其余磁贴的底部为准（不含正被拖动的占位）：影像左上角落在紧挨着的下一行内属于该分组
            double bottom = panel.OtherRows * TileLayout.Pitch;
            double oy = dragIsNew && dragTile != null ? dragTile.PixelHeight / 2 : dragGrabOffset.Y;
            int row = (int)Math.Round((p.Y - oy) / TileLayout.Pitch);
            if (panel.OtherRows > 0 && p.X >= 0 && p.X <= width && p.Y >= bottom - TileLayout.Gap && row <= panel.OtherRows)
                return (panel, g);            // 分组右侧紧挨着的空白（两格内，磁贴区高度范围内）：仍属于该分组（3 个宽时可把它加宽到 4 个中磁贴）
            // 只在鼠标仍处于本栏（或右侧是没有分组的空栏）时成立，不侵入右侧相邻分组栏
            if (p.X > width && p.X <= width + 2 * TileLayout.Pitch + 24 && p.Y >= 0 && p.Y <= Math.Max(panel.ActualHeight, TileLayout.Pitch)
                && (gp == null || cursorCol == gp.ColumnOf(g, i) || !ColumnHasGroups(cursorCol)))
                return (panel, g);
        }
        return (null, null);
    }

    /// <summary>从磁贴或分组元素找到其所在的排布面板与分组</summary>
    static (TilePanel?, TileGroup?) PanelOf(object sender)
    {
        var el = (DependencyObject)sender;
        var panel = el is FrameworkElement { DataContext: TileGroup } ? FindChild<TilePanel>(el) : FindAncestor<TilePanel>(el);
        var group = panel != null ? (ItemsControl.GetItemsOwner(panel)?.DataContext as TileGroup) : null;
        return (panel, group);
    }
    void Tile_MouseUp(object sender, MouseButtonEventArgs e)
    {
        var el = (FrameworkElement)sender;
        SetPressed(el, false);
        if (pressed == sender && !dragging && el.DataContext is Tile t)
        {
            e.Handled = true;
            ActivateTile(t);
        }
        pressed = null;
    }

    void Tile_MouseLeave(object sender, MouseEventArgs e) => SetPressed((FrameworkElement)sender, false);

    static void SetPressed(FrameworkElement el, bool down)
    {
        if (el.RenderTransform is not ScaleTransform st || st.IsFrozen)
        {
            if (!down) return;
            el.RenderTransform = st = new ScaleTransform();
        }
        double to = down ? 0.95 : 1.0;
        var anim = new DoubleAnimation(to, TimeSpan.FromMilliseconds(down ? 80 : 140));
        st.BeginAnimation(ScaleTransform.ScaleXProperty, anim);
        st.BeginAnimation(ScaleTransform.ScaleYProperty, anim);
    }

    bool MovedEnough(Point p) =>
        Math.Abs(p.X - pressPoint.X) > SystemParameters.MinimumHorizontalDragDistance ||
        Math.Abs(p.Y - pressPoint.Y) > SystemParameters.MinimumVerticalDragDistance;

    void ActivateTile(Tile t)
    {
        switch (t.Kind)
        {
            case TileKind.App:
                HideStart();
                Launcher.Launch(t.LaunchTarget, t.Arguments, workingDirectory: t.WorkingDirectory);
                break;
            case TileKind.Clock:
                HideStart();
                Launcher.Launch("ms-clock:");
                break;
            case TileKind.Calendar:
                HideStart();
                Launcher.Launch("outlookcal:");
                break;
            case TileKind.System:
                HideStart();
                Launcher.Launch(Path.Combine(Environment.SystemDirectory, "Taskmgr.exe"));
                break;
            case TileKind.Photos:
                HideStart();
                Launcher.Launch(t.Target ?? Environment.GetFolderPath(Environment.SpecialFolder.MyPictures));
                break;
        }
    }

    // ===================== 分组：按住标题栏拖动调整位置 =====================

    FrameworkElement? groupPressed;
    Point groupPressPoint;
    TileGroup? dragGroup;
    int dragGroupOrigIndex;
    int? dragGroupOrigColumn, dragGroupOrigRow;
    double dragGroupOrigY;
    Dictionary<TileGroup, int?> dragGroupOrigRows = new();
    List<(TileGroup Group, double Top, double Bottom)> dragOrigColRanges = new();

    /// <summary>把各分组当前所在的栏和行固定下来，之后移动其中一个时其余分组保持不动</summary>
    void FreezeGroupPositions()
    {
        if (FindChild<GroupsPanel>(GroupsHost) is not { } gp) return;
        for (int i = 0; i < cfg.Groups.Count; i++)
        {
            var g = cfg.Groups[i];
            g.Column ??= gp.ColumnOf(g, i);
            if (g.Row == null && g.LayoutRow >= 0) g.Row = g.LayoutRow;
        }
    }

    void GroupHeader_MouseDown(object sender, MouseButtonEventArgs e)
    {
        // 删除按钮照常点击；正在编辑分组名时在文本框里拖动是选择文字
        if (FindAncestor<ButtonBase>(e.OriginalSource as DependencyObject) != null) { groupPressed = null; return; }
        if (FindAncestor<TextBox>(e.OriginalSource as DependencyObject) is { IsKeyboardFocused: true }) { groupPressed = null; return; }
        groupPressed = (FrameworkElement)sender;
        groupPressPoint = e.GetPosition(this);
    }

    void GroupHeader_MouseUp(object sender, MouseButtonEventArgs e) => groupPressed = null;

    void GroupHeader_MouseMove(object sender, MouseEventArgs e)
    {
        if (e.LeftButton != MouseButtonState.Pressed || groupPressed != sender || dragGroup != null) return;
        var p = e.GetPosition(this);
        if (Math.Abs(p.X - groupPressPoint.X) <= SystemParameters.MinimumHorizontalDragDistance &&
            Math.Abs(p.Y - groupPressPoint.Y) <= SystemParameters.MinimumVerticalDragDistance) return;
        if (((FrameworkElement)sender).DataContext is not TileGroup g) return;
        groupPressed = null;
        var root = (FrameworkElement?)FindAncestor<Border>((DependencyObject)sender) ?? (FrameworkElement)sender;
        while (root.Name != "GroupRoot" && VisualTreeHelper.GetParent(root) is FrameworkElement up) root = up;

        Mouse.Capture(null); // 文本框按下时会捕获鼠标
        if (Keyboard.FocusedElement is TextBox ftb && ftb != SearchBox) { SearchBox.Focus(); root.UpdateLayout(); } // 影像不要截到名称编辑状态
        BeginGroupDrag(root, g);
        var result = DragDropEffects.None;
        try { result = DragDrop.DoDragDrop(root, new DataObject(GroupFormat, g), DragDropEffects.Move); }
        finally { EndGroupDrag(result != DragDropEffects.None); }
        e.Handled = true;
    }

    void BeginGroupDrag(FrameworkElement root, TileGroup g)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is { } holdGp) holdGp.HoldHeight = true;
        dragGroup = g;
        dragGroupOrigColumn = g.Column;
        dragGroupOrigRow = g.Row;
        FreezeGroupPositions(); // 拖动时其余分组不换栏、不移动（只有被占位的才让开）
        dragGroupOrigIndex = cfg.Groups.IndexOf(g);
        dragGroupOrigY = g.LayoutY;
        g.DragY = g.LayoutY;
        dragGroupOrigRows = cfg.Groups.ToDictionary(x => x, x => x.Row);
        dragOrigColRanges = FindChild<GroupsPanel>(GroupsHost) is { } gp0 && g.Column is { } oc
            ? gp0.OtherGroupItems(oc, g)
            : new();

        // 整个分组的影像跟随鼠标（补一层底色，避免透明样式下影像只有图标）
        var dpi = VisualTreeHelper.GetDpi(this);
        var size = new Size(root.ActualWidth, root.ActualHeight);
        var dv = new DrawingVisual();
        using (var dc = dv.RenderOpen())
        {
            double radius = Resources["TileCorner"] is CornerRadius cr ? Math.Max(cr.TopLeft, 6) : 6;
            var rect = new Rect(size);
            dc.DrawRoundedRectangle((Brush)Resources["TileHoverFill"], null, rect, radius, radius);
            dc.DrawRectangle(new VisualBrush(root) { Stretch = Stretch.None, AlignmentX = AlignmentX.Left, AlignmentY = AlignmentY.Top }, null, rect);
        }
        var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap(
            Math.Max(1, (int)Math.Ceiling(size.Width * dpi.DpiScaleX)), Math.Max(1, (int)Math.Ceiling(size.Height * dpi.DpiScaleY)),
            96 * dpi.DpiScaleX, 96 * dpi.DpiScaleY, PixelFormats.Pbgra32);
        bmp.Render(dv);
        bmp.Freeze();
        dragGrabOffset = Mouse.GetPosition(root);
        DragGhost.Source = bmp;
        DragGhost.Width = size.Width;
        DragGhost.Height = size.Height;
        DragGhost.Visibility = Visibility.Visible;
        MoveGhost();

        g.IsDragging = true; // 原位置变为同尺寸的加深占位
        dragSource = root;
        root.GiveFeedback += Tile_GiveFeedback;
    }

    void EndGroupDrag(bool dropped)
    {
        if (FindChild<GroupsPanel>(GroupsHost) is { } holdGp) holdGp.HoldHeight = false;
        if (dragSource != null) dragSource.GiveFeedback -= Tile_GiveFeedback;
        dragSource = null;
        DragGhost.Visibility = Visibility.Collapsed;
        DragGhost.Source = null;
        if (dragGroup is { } g)
        {
            if (!dropped)
            {
                // 取消：回到原来的栏和行（同时还原拖动期间临时上移让位的其他分组）
                g.DragY = null;
                g.Column = dragGroupOrigColumn;
                g.Row = dragGroupOrigRow;
                foreach (var (og, orow) in dragGroupOrigRows)
                    if (og != g && cfg.Groups.Contains(og)) og.Row = orow;
                FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
            }
            else
            {
                // 放下：保存所有分组的实际位置（含被推开或上移让位的）
                UpdateLayout();
                foreach (var x in cfg.Groups)
                    if (x.LayoutRow >= 0) x.Row = x.LayoutRow;
                g.DragY = null;
            }
            g.IsDragging = false;
        }
        dragGroup = null;
        dragGroupOrigRows.Clear();
        dragOrigColRanges.Clear();
        if (Keyboard.FocusedElement is TextBox tb && tb != SearchBox) SearchBox.Focus(); // 不要停在分组名编辑状态
        ConfigStore.Save(cfg);
    }

    /// <summary>拖动分组时：占位实时移到影像所在的栏和位置，双向过中线后才与目标分组换位</summary>
    void GroupLivePlace()
    {
        if (dragGroup is not { } g || FindChild<GroupsPanel>(GroupsHost) is not { } gp) return;
        var p = CursorIn(gp);
        // 影像中心决定所在栏；影像顶部决定目标纵向像素位置
        int col = gp.ColumnAt(p.X - dragGrabOffset.X + DragGhost.Width / 2);
        double fy = p.Y - dragGrabOffset.Y;
        double snappedY = Math.Round(fy / TileLayout.Pitch) * TileLayout.Pitch;

        double maxY = gp.MaxYFor(col);
        double h = gp.HeightOf(g);
        const double stick = 8; // 中线附近小幅迟滞（像素），防止鼠标停在中线时抖动

        // 记录本次要应用到原栏其他分组的目标行（默认全部恢复为拖动开始时的原始行）
        var desiredOtherRows = new Dictionary<TileGroup, int?>();
        foreach (var o in dragOrigColRanges)
            desiredOtherRows[o.Group] = dragGroupOrigRows.GetValueOrDefault(o.Group, (int)Math.Floor(o.Top / TileLayout.Pitch));

        double targetY;
        if (col == dragGroupOrigColumn)
        {
            // 同栏拖动：以拖动开始时的稳定像素区间为基准，分别处理向上越过与向下越过
            var above = dragOrigColRanges.Where(o => o.Top < dragGroupOrigY - 0.5).ToList();
            var below = dragOrigColRanges.Where(o => o.Top >= dragGroupOrigY - 0.5).ToList();

            // 1. 检查是否向上越过上方某分组的中线（用影像顶部 fy 判断）
            double? insertAboveY = null;
            foreach (var o in above)
            {
                double mid = (o.Top + o.Bottom) / 2.0;
                double curY = g.DragY ?? g.LayoutY;
                double threshold = g.Column == col && curY <= o.Top + 0.5 ? mid + stick : mid - stick;
                if (fy < threshold) { insertAboveY = o.Top; break; }
            }

            if (insertAboveY is { } ay)
            {
                targetY = ay;
            }
            else
            {
                // 2. 检查是否向下越过下方某些分组的中线（用影像底部 fy + h 判断）
                var passed = new List<(TileGroup Group, double Top, double Bottom)>();
                foreach (var o in below)
                {
                    double mid = (o.Top + o.Bottom) / 2.0;
                    bool alreadyShifted = o.Group.LayoutY < o.Top - 0.5;
                    double threshold = alreadyShifted ? mid - stick : mid + stick;
                    if (fy + h > threshold) passed.Add(o);
                    else break;
                }

                if (passed.Count > 0)
                {
                    // 被越过的下方分组依次上移到拖动分组原来的起始位置，腾出下方空间给拖动分组
                    double cursor = dragGroupOrigY;
                    foreach (var o in passed)
                    {
                        desiredOtherRows[o.Group] = (int)Math.Floor(Math.Round(cursor, 2) / TileLayout.Pitch);
                        cursor += o.Bottom - o.Top;
                    }
                    double nextTop = passed.Count < below.Count ? below[passed.Count].Top : double.PositiveInfinity;
                    targetY = double.IsFinite(nextTop)
                        ? Math.Clamp(snappedY, cursor, Math.Max(cursor, nextTop - h))
                        : Math.Max(cursor, snappedY);
                }
                else
                {
                    // 未越过任何上下分组的中线：停留在上下分组之间的可用区域内
                    double minY = above.Count > 0 ? above[^1].Bottom : 0;
                    double maxAvailY = below.Count > 0 ? Math.Max(minY, below[0].Top - h) : maxY;
                    targetY = Math.Clamp(snappedY, minY, maxAvailY);
                }
            }
            targetY = Math.Clamp(targetY, 0, maxY);
        }
        else
        {
            // 跨栏拖动：在目标栏按过中线规则决定放在目标分组上方或紧下方
            targetY = SnapCrossColumnY(gp, g, col, fy, snappedY, h, maxY, stick);
        }

        int row = (int)Math.Floor(Math.Round(targetY, 2) / TileLayout.Pitch);
        bool changed = g.Column != col || g.Row != row || Math.Abs((g.DragY ?? -1) - targetY) > 0.5;
        foreach (var (og, targetRow) in desiredOtherRows)
        {
            if (og.Row != targetRow) { og.Row = targetRow; changed = true; }
        }
        if (!changed) return;
        g.Column = col;
        g.Row = row;
        g.DragY = targetY;
        gp.InvalidateMeasure();
    }

    /// <summary>跨栏拖动分组时的过中线换位判定：未过目标分组中线前不提前挤开它</summary>
    static double SnapCrossColumnY(GroupsPanel gp, TileGroup g, int col, double fy, double snappedY, double h, double maxY, double stick)
    {
        double targetY = Math.Clamp(snappedY, 0, maxY);
        var others = gp.OtherGroupItems(col, g);
        if (others.Count == 0) return targetY;

        double curY = g.DragY ?? g.LayoutY;
        // 影像顶部落在某分组区间内：过中线放到其顶部，否则停在其紧下方
        for (int i = 0; i < others.Count; i++)
        {
            var (_, top, bot) = others[i];
            if (fy >= top && fy < bot)
            {
                double mid = (top + bot) / 2.0;
                double threshold = g.Column == col && Math.Abs(curY - top) < 0.5 ? mid + stick
                                 : g.Column == col && Math.Abs(curY - bot) < 0.5 ? mid - stick
                                 : mid;
                targetY = fy < threshold ? top : bot;
                return Math.Clamp(targetY, 0, maxY);
            }
        }

        // 影像底部侵入某分组但未过中线：若上方空间足够，停在其紧上方
        for (int i = 0; i < others.Count; i++)
        {
            var (_, top, bot) = others[i];
            if (fy < top && fy + h > top)
            {
                double mid = (top + bot) / 2.0;
                if (fy + h <= mid)
                {
                    double prevBot = i > 0 ? others[i - 1].Bottom : 0;
                    if (top - prevBot >= h - 0.5) targetY = Math.Min(targetY, top - h);
                }
                break;
            }
        }

        return Math.Clamp(targetY, 0, maxY);
    }
    void Board_PreviewDragOver(object sender, DragEventArgs e)
    {
        if (dragGroup == null) return;
        e.Effects = DragDropEffects.Move;
        e.Handled = true;
        GroupLivePlace();
    }

    void Board_PreviewDrop(object sender, DragEventArgs e)
    {
        if (dragGroup == null) return;
        GroupLivePlace();
        e.Effects = DragDropEffects.Move;
        e.Handled = true;
    }

    // ===================== 拖放 =====================

    static DragDropEffects EffectFor(IDataObject d) =>
        d.GetDataPresent(TileFormat) ? DragDropEffects.Move :
        d.GetDataPresent(AppFormat) || d.GetDataPresent(DataFormats.FileDrop) ? DragDropEffects.Copy :
        DragDropEffects.None;

    void Tile_DragOver(object sender, DragEventArgs e)
    {
        e.Effects = EffectFor(e.Data);
        e.Handled = true;
        if (dragTile != null) { var (p, g) = PanelOf(sender); RouteLivePlace(p, g, e); }
    }

    void Group_DragOver(object sender, DragEventArgs e)
    {
        e.Effects = EffectFor(e.Data);
        e.Handled = true;
        if (dragTile != null) { var (p, g) = PanelOf(sender); RouteLivePlace(p, g, e); }
    }

    /// <summary>
    /// 指向只含拖动磁贴的临时分组时，若影像已回到上方某分组紧挨着的下一行，则回到那个分组
    /// （临时分组就排在原分组正下方，否则一旦新建就再也拖不回原分组）
    /// </summary>
    void RouteLivePlace(TilePanel? panel, TileGroup? g, DragEventArgs e, bool dropping = false)
    {
        if (g != null && g == tempGroup && dragTile is { } t && g.Tiles.All(x => x == t)
            && GroupBelow(e, g) is ({ } np, { } ng))
        {
            LivePlace(np, ng, e, dropping);
            return;
        }
        LivePlace(panel, g, e, dropping);
    }

    /// <summary>拖到分组以外的空白区：停留片刻后实时新建分组，占位出现在新分组里</summary>
    void Board_DragOver(object sender, DragEventArgs e)
    {
        e.Effects = EffectFor(e.Data);
        e.Handled = true;
        if (dragTile is not { } t || e.Effects == DragDropEffects.None) return;

        // 分组正下方一排（2 格）范围内仍属于该分组：放到它的下一排，而不是新建分组
        if (GroupBelow(e) is ({ } np, { } ng)) { LivePlace(np, ng, e); return; }

        HoverEmpty();
    }


    /// <summary>鼠标在空白区：停留片刻后把占位移入实时新建的分组</summary>
    void HoverEmpty(bool immediate = false)
    {
        CancelWiden();
        ClearSwap();
        if (dragTile is not { } t) return;
        // 新分组放在鼠标所在的栏，纵向以小格为步长跟随（最多放到该栏其余分组紧下方）
        var gp = FindChild<GroupsPanel>(GroupsHost);
        int col = 0, row = 0;
        if (gp != null)
        {
            var cp = CursorIn(gp);
            col = gp.ColumnAt(cp.X);
            row = (int)Math.Round((cp.Y - (dragIsNew ? t.PixelHeight / 2 : dragGrabOffset.Y)) / TileLayout.Pitch);
        }
        if (tempGroup != null && tempGroup.Tiles.Contains(t))
        {
            int maxRow = gp == null ? 0 : OthersBottomExcept(gp, col, tempGroup);
            row = Math.Clamp(row, 0, maxRow);
            if (tempGroup.Column != col || tempGroup.Row != row)
            {
                tempGroup.Column = col; // 移到另一栏或另一行：临时分组跟过去
                tempGroup.Row = row;
                gp?.InvalidateMeasure();
            }
            return;
        }
        boardHoverSince ??= DateTime.Now;
        if (!immediate && (DateTime.Now - boardHoverSince.Value).TotalMilliseconds < 350) return;

        // 固定现有分组的栏和行，插入新分组后其他分组不换位置
        FreezeGroupPositions();

        GroupOf(t)?.Tiles.Remove(t);
        t.Row = 0;
        t.Col = 0;
        tempGroup ??= new TileGroup { Name = "新分组" };
        tempGroup.Column = col;
        tempGroup.Row = gp == null ? 0 : Math.Clamp(row, 0, OthersBottomExcept(gp, col, tempGroup));
        if (!cfg.Groups.Contains(tempGroup)) cfg.Groups.Add(tempGroup);
        tempGroup.Tiles.Add(t);
        gp?.InvalidateMeasure();
        ShrinkWidenedGroups(null, true);
    }

    /// <summary>除指定分组外其余分组占到的最低行（取各栏最低处）</summary>
    int OthersBottomExcept(GroupsPanel gp, int col, TileGroup except)
    {
        int bottom = 0;
        for (int i = 0; i < cfg.Groups.Count; i++)
        {
            var o = cfg.Groups[i];
            if (o == except || o.LayoutRow < 0) continue;
            double h = GroupsPanel.SlotHeight((GroupsHost.ItemContainerGenerator.ContainerFromItem(o) as FrameworkElement)?.ActualHeight ?? 0);
            bottom = Math.Max(bottom, o.LayoutRow + (int)Math.Round(h / TileLayout.Pitch));
        }
        return bottom;
    }

    void Tile_Drop(object sender, DragEventArgs e)
    {
        var el = (FrameworkElement)sender;
        if (el.DataContext is not Tile target) return;
        if (dragTile != null)
        {
            var (p, g) = PanelOf(sender);
            RouteLivePlace(p, g, e, dropping: true); // 通常已实时就位；未就位时（直接松手）按当前位置放入
            e.Handled = true;
            return;
        }
        var group = GroupOf(target);
        if (group == null) return;
        int idx = group.Tiles.IndexOf(target);
        if (e.GetPosition(el).X > el.ActualWidth / 2) idx++;
        InsertDropped(e.Data, group, idx);
        e.Handled = true;
    }

    void Group_Drop(object sender, DragEventArgs e)
    {
        if (((FrameworkElement)sender).DataContext is not TileGroup g) return;
        if (dragTile != null)
        {
            var (p, pg) = PanelOf(sender);
            RouteLivePlace(p, pg, e, dropping: true);
            e.Handled = true;
            return;
        }
        InsertDropped(e.Data, g, g.Tiles.Count);
        e.Handled = true;
    }

    void Board_Drop(object sender, DragEventArgs e)
    {
        if (e.Handled || EffectFor(e.Data) == DragDropEffects.None) return;
        if (dragTile is { } dt)
        {
            e.Handled = true;
            if (GroupBelow(e) is ({ } np, { } ng)) { LivePlace(np, ng, e, dropping: true); return; }
            HoverEmpty(immediate: true); // 停留时间不够就松手：立即在鼠标所在栏新建分组
            return;
        }
        var g = new TileGroup { Name = "新分组" };
        cfg.Groups.Add(g);
        InsertDropped(e.Data, g, 0);
        e.Handled = true;
    }

    void InsertDropped(IDataObject data, TileGroup group, int index)
    {
        index = Math.Clamp(index, 0, group.Tiles.Count);

        if (data.GetDataPresent(TileFormat) && data.GetData(TileFormat) is Tile t)
        {
            var src = GroupOf(t);
            if (src == null) return;
            int old = src.Tiles.IndexOf(t);
            if (src == group)
            {
                if (old < index) index--;
                if (old != index) src.Tiles.Move(old, Math.Clamp(index, 0, src.Tiles.Count - 1));
            }
            else
            {
                src.Tiles.RemoveAt(old);
                group.Tiles.Insert(Math.Min(index, group.Tiles.Count), t);
            }
        }
        else if (data.GetDataPresent(AppFormat) && data.GetData(AppFormat) is AppNode { Target: not null } a)
        {
            if (IsPinned(a.Target)) return;
            var nt = Tile.CreateApp(a.Name, a.Target!);
            group.Tiles.Insert(index, nt);
            LoadIcon(nt);
        }
        else if (data.GetDataPresent(DataFormats.FileDrop) && data.GetData(DataFormats.FileDrop) is string[] files)
        {
            foreach (var f in files)
            {
                if (IsPinned(f)) continue; // 已固定的不重复添加
                string name = Directory.Exists(f) ? new DirectoryInfo(f).Name : Path.GetFileNameWithoutExtension(f);
                var nt = Tile.CreateApp(name, f);
                group.Tiles.Insert(index++, nt);
                LoadIcon(nt);
            }
        }

        // 移除拖空的分组（保留目标分组）
        foreach (var g in cfg.Groups.Where(g => g.Tiles.Count == 0 && g != group).ToList())
            cfg.Groups.Remove(g);
        ConfigStore.Save(cfg);
        RefreshPinned();
    }

    TileGroup? GroupOf(Tile t) => cfg.Groups.FirstOrDefault(g => g.Tiles.Contains(t));

    void LoadIcon(Tile t)
    {
        if (t.Kind != TileKind.App) return;
        int px = IconPixelsFor(t);
        if (t.Icon != null && t.IconPixels == px) return;
        t.IconPixels = px;
        // 连续调整尺寸时，较早请求的结果可能后到，尺寸不符则丢弃
        IconLoader.Request(t.LaunchTarget, px, img => { if (t.IconPixels == px) t.Icon = img; }, persistent: true);
    }

    // ===================== 右键菜单 =====================

    void Tile_RightClick(object sender, MouseButtonEventArgs e)
    {
        var el = (FrameworkElement)sender;
        if (el.DataContext is not Tile t) return;
        e.Handled = true;
        SetPressed(el, false);
        pressed = null;

        var menu = new ContextMenu();
        menu.Items.Add(MI("打开", () => ActivateTile(t), glyph: "\uE8A7"));

        if (t.Kind == TileKind.App && !(t.Target?.StartsWith("shell:", StringComparison.OrdinalIgnoreCase) ?? true))
        {
            menu.Items.Add(MI("以管理员身份运行", () => { HideStart(); Launcher.Launch(t.LaunchTarget, t.Arguments, admin: true, workingDirectory: t.WorkingDirectory); }, glyph: "\uE7EF"));
            if (Launcher.IsFileSystemPath(t.LaunchTarget))
                menu.Items.Add(MI("打开文件位置", () => { HideStart(); Launcher.OpenLocation(t.LaunchTarget); }, glyph: "\uE838"));
        }
        menu.Items.Add(new Separator());

        if (t.Kind != TileKind.App)
            menu.Items.Add(MI(t.LiveEnabled ? "关闭动态磁贴" : "打开动态磁贴", () =>
            {
                t.LiveEnabled = !t.LiveEnabled;
                if (!t.LiveEnabled && t.Kind == TileKind.Photos) t.LiveImage = null; // 释放图片
                if (t.LiveEnabled) Live?.Start();                                    // 立即刷新并按需开启定时器
                else Live?.Start();                                                  // 若已无其他动态磁贴则停止定时器
                ConfigStore.Save(cfg);
            }, glyph: "\uE8B1"));

        var sizeMenu = MI("调整大小", glyph: "\uE740");
        foreach (var (name, size) in new[] { ("小", TileSize.Small), ("中", TileSize.Medium), ("宽", TileSize.Wide), ("大", TileSize.Large) })
        {
            var s = size;
            sizeMenu.Items.Add(MI(name, () =>
            {
                t.Size = s;
                if (t.Kind == TileKind.App) { t.Icon = null; LoadIcon(t); }
                RelayoutGroupOf(t);
                ConfigStore.Save(cfg);
            }, t.Size == s));
        }
        menu.Items.Add(sizeMenu);

        var colorMenu = MI("颜色", glyph: "\uE790");
        foreach (var (name, hex) in Palette)
        {
            var h = hex;
            var item = MI(name, () => { t.Color = h; ConfigStore.Save(cfg); }, t.Color == h);
            item.Icon = new Border
            {
                Width = 14, Height = 14,
                Background = ThemeHelper.BrushFromHex(h),
                BorderBrush = new SolidColorBrush(Color.FromArgb(0x40, 0x80, 0x80, 0x80)), BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(3),
            };
            colorMenu.Items.Add(item);
        }
        menu.Items.Add(colorMenu);

        if (t.Kind is TileKind.App or TileKind.Photos)
        {
            var showTitle = MI("显示标题", () => { t.ShowTitle = !t.ShowTitle; ConfigStore.Save(cfg); }, t.ShowTitle);
            showTitle.IsEnabled = cfg.ShowTileTitles; // 全局已隐藏标题时单独设置不起作用
            menu.Items.Add(showTitle);
        }

        menu.Items.Add(MI("重命名…", () =>
        {
            var name = WithDialog(() => InputDialog.Ask(this, "重命名磁贴", t.Title));
            if (!string.IsNullOrWhiteSpace(name)) { t.Title = name.Trim(); ConfigStore.Save(cfg); }
        }, glyph: "\uE8AC"));

        if (t.Kind == TileKind.App)
            menu.Items.Add(MI("启动设置…", () =>
            {
                try { OpenStartupSettings(t); }
                catch (Exception ex)
                {
                    App.Log(ex);
                    MessageBox.Show(this, $"无法读取启动设置：{ex.Message}", "TileStart", MessageBoxButton.OK, MessageBoxImage.Warning);
                }
            }, glyph: "\uE70F"));

        if (t.Kind == TileKind.Photos)
            menu.Items.Add(MI("选择照片文件夹…", () =>
            {
                var dlg = new Microsoft.Win32.OpenFolderDialog { Title = "选择照片文件夹", InitialDirectory = t.Target ?? "" };
                if (WithDialog(() => dlg.ShowDialog(this)) == true)
                {
                    t.Target = dlg.FolderName;
                    Live?.ResetPhotos(t);
                    ConfigStore.Save(cfg);
                }
            }, glyph: "\uE8B9"));

        menu.Items.Add(new Separator());
        menu.Items.Add(MI("从开始屏幕取消固定", () =>
        {
            var g = GroupOf(t);
            g?.Tiles.Remove(t);
            if (g is { Tiles.Count: 0 }) cfg.Groups.Remove(g);
            else if (g != null) CompactEmptyRows(g);
            SnapAfterRemoval();
            ConfigStore.Save(cfg);
            RefreshPinned();
        }, glyph: "\uE77A"));

        OpenMenu(menu, el);
    }

    void UnpinTarget(string target)
    {
        foreach (var g in cfg.Groups.ToList())
        {
            bool removed = false;
            foreach (var x in g.Tiles.Where(x => x.Kind == TileKind.App && string.Equals(x.Target, target, StringComparison.OrdinalIgnoreCase)).ToList())
            {
                g.Tiles.Remove(x);
                removed = true;
            }
            if (g.Tiles.Count == 0) cfg.Groups.Remove(g);
            else if (removed) CompactEmptyRows(g);
        }
        SnapAfterRemoval();
        ConfigStore.Save(cfg);
        RefreshPinned();
    }

    void Board_RightClick(object sender, MouseButtonEventArgs e)
    {
        if (e.Handled || FindAncestor<TextBox>(e.OriginalSource as DependencyObject) != null) return;
        e.Handled = true;
        OpenMenu(BuildBoardMenu(), TileScroller);
    }

    ContextMenu BuildBoardMenu()
    {
        var menu = new ContextMenu();
        menu.Items.Add(MI("新建分组", () =>
        {
            cfg.Groups.Add(new TileGroup { Name = "新分组" });
            ConfigStore.Save(cfg);
            TileScroller.ScrollToBottom();
        }, glyph: "\uE710"));

        var live = MI("添加动态磁贴", glyph: "\uECA5");
        foreach (var (name, kind, gl) in new[] { ("时钟", TileKind.Clock, "\uE823"), ("日历", TileKind.Calendar, "\uE787"), ("系统监视", TileKind.System, "\uE9D9"), ("照片", TileKind.Photos, "\uE8B9") })
        {
            var k = kind;
            live.Items.Add(MI(name, () =>
            {
                var g = cfg.Groups.LastOrDefault();
                if (g == null) cfg.Groups.Add(g = new TileGroup { Name = "动态磁贴" });
                g.Tiles.Add(Tile.CreateLive(k));
                Live?.Update();
                ConfigStore.Save(cfg);
            }, glyph: gl));
        }
        menu.Items.Add(live);

        menu.Items.Add(MI("添加网址 / 路径…", () =>
        {
            var target = WithDialog(() => InputDialog.Ask(this, "输入网址或文件路径", "https://"));
            if (string.IsNullOrWhiteSpace(target) || target == "https://") return;
            var title = WithDialog(() => InputDialog.Ask(this, "磁贴名称", GuessTitle(target)));
            Pin(string.IsNullOrWhiteSpace(title) ? GuessTitle(target) : title.Trim(), target.Trim());
        }, glyph: "\uE71B"));

        menu.Items.Add(new Separator());
        menu.Items.Add(MI("显示磁贴标题", () =>
        {
            cfg.ShowTileTitles = !cfg.ShowTileTitles;
            ApplyAppearance();
            ConfigStore.Save(cfg);
        }, cfg.ShowTileTitles));
        var layoutMenu = MI("图标与标题布局", glyph: "\uE8A9");
        foreach (var (name, value) in new[] { ("图标在上，标题在下", "Stacked"), ("图标铺满，悬停显示标题", "Fill") })
        {
            var v = value;
            layoutMenu.Items.Add(MI(name, () =>
            {
                cfg.TileContentLayout = v;
                ApplyAppearance();
                ConfigStore.Save(cfg);
            }, cfg.TileContentLayout == v));
        }
        menu.Items.Add(layoutMenu);

        menu.Items.Add(new Separator());
        menu.Items.Add(MI("刷新应用列表", () => _ = RefreshAppsAsync(), glyph: "\uE72C"));
        menu.Items.Add(MI("TileStart 设置…", () => { HideStart(); OpenSettings?.Invoke(); }, glyph: "\uE713"));
        // 托盘图标隐藏时，这里是唯一的退出入口
        if (!cfg.ShowTrayIcon)
            menu.Items.Add(MI("退出 TileStart", () => ExitApp?.Invoke(), glyph: ""));
        return menu;
    }

    static string GuessTitle(string target)
    {
        target = target.Trim();
        if (Uri.TryCreate(target, UriKind.Absolute, out var u) && (u.Scheme == "http" || u.Scheme == "https"))
            return u.Host.StartsWith("www.") ? u.Host[4..] : u.Host;
        return Path.GetFileNameWithoutExtension(target);
    }

    // ===================== 分组 =====================

    void GroupName_KeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter)
        {
            ((TextBox)sender).GetBindingExpression(TextBox.TextProperty)?.UpdateSource();
            SearchBox.Focus();
            e.Handled = true;
        }
    }

    void GroupName_LostFocus(object sender, RoutedEventArgs e) => ConfigStore.Save(cfg);

    void DeleteGroup_Click(object sender, RoutedEventArgs e)
    {
        if (((FrameworkElement)sender).DataContext is not TileGroup g) return;
        CloseUndo();
        UpdateLayout();
        // 撤销用快照：分组在列表中的位置、各磁贴原坐标
        int index = cfg.Groups.IndexOf(g);
        double width = cfg.Width;
        var own = g.Tiles.Select(x => (x, x.Row, x.Col)).ToList();

        if (g.Tiles.Count == 0)
        {
            cfg.Groups.Remove(g);
            SnapAfterRemoval();
            ConfigStore.Save(cfg);
            ShowUndo($"已删除分组「{g.Name}」", () => RestoreGroup(g, index, width, own, null, null));
            return;
        }

        // 让用户选：取消固定，或移到某个分组（默认选相邻分组）
        var others = cfg.Groups.Where(o => o != g).ToList();
        var suggested = MergeTarget(g);
        var choice = WithDialog(() => DeleteGroupDialog.Ask(this, g, others, suggested, ThemeResources.IsLight(cfg)));
        if (choice == null) return;
        var target = choice.MoveTo;
        if (target == null)
        {
            cfg.Groups.Remove(g);
            SnapAfterRemoval();
            ConfigStore.Save(cfg);
            RefreshPinned();
            ShowUndo($"已删除分组「{g.Name}」，{own.Count} 个磁贴已取消固定", () => RestoreGroup(g, index, width, own, null, null));
            return;
        }
        var targetOwn = target.Tiles.Select(x => (x, x.Row, x.Col)).ToList();

        // 保持原有相对布局，整体接在目标分组最下方
        int cols = Math.Max(4, target.EffectiveCells);
        int bottom = target.Tiles.Where(x => x.LayoutRow >= 0).Select(x => x.LayoutRow + x.RowSpan).DefaultIfEmpty(0).Max();
        var moved = g.Tiles.OrderBy(x => x.LayoutRow < 0 ? int.MaxValue : x.LayoutRow).ThenBy(x => x.LayoutCol).ToList();
        int top = moved.Where(x => x.LayoutRow >= 0).Select(x => x.LayoutRow).DefaultIfEmpty(0).Min();
        g.Tiles.Clear();
        cfg.Groups.Remove(g);
        foreach (var t in moved)
        {
            if (t.LayoutRow >= 0)
            {
                t.Row = bottom + t.LayoutRow - top;
                t.Col = Math.Clamp(t.LayoutCol, 0, Math.Max(0, cols - Math.Min(t.ColSpan, cols)));
            }
            else { t.Row = null; t.Col = null; }
            target.Tiles.Add(t);
        }
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        UpdateLayout();
        foreach (var x in target.Tiles)
            if (x.LayoutRow >= 0) { x.Row = x.LayoutRow; x.Col = x.LayoutCol; }
        SnapAfterRemoval();
        ConfigStore.Save(cfg);
        RevealTile(target, moved[0]);
        string tn = string.IsNullOrWhiteSpace(target.Name) ? "未命名分组" : $"「{target.Name}」";
        ShowUndo($"已删除分组「{g.Name}」，{moved.Count} 个磁贴已移到{tn}", () => RestoreGroup(g, index, width, own, target, targetOwn));
    }

    /// <summary>撤销删除：磁贴回到原分组原位置，目标分组和窗口宽度恢复原状</summary>
    void RestoreGroup(TileGroup g, int index, double width, List<(Tile t, int? row, int? col)> own,
                      TileGroup? target, List<(Tile t, int? row, int? col)>? targetOwn)
    {
        if (target != null)
        {
            foreach (var (t, _, _) in own) target.Tiles.Remove(t);
            foreach (var (t, row, col) in targetOwn!) { t.Row = row; t.Col = col; }
        }
        g.Tiles.Clear();
        foreach (var (t, row, col) in own) { t.Row = row; t.Col = col; g.Tiles.Add(t); }
        cfg.Groups.Insert(Math.Clamp(index, 0, cfg.Groups.Count), g);
        FindChild<GroupsPanel>(GroupsHost)?.InvalidateMeasure();
        if (cfg.Width < width) { cfg.Width = width; Relayout(); }
        ConfigStore.Save(cfg);
        RefreshPinned();
    }

    // ===================== 撤销提示条 =====================

    DispatcherTimer? undoTimer;
    Action? undoAction;

    void ShowUndo(string message, Action undo)
    {
        CloseUndo();
        undoAction = undo;
        UndoText.Text = message;
        UndoLabel.Foreground = ThemeResources.IsLight(cfg) ? ThemeHelper.AccentBrush : (Brush)Resources["MenuFg"];
        int left = 3;
        UndoLabel.Text = $"撤销 ({left})";
        UndoToast.Visibility = Visibility.Visible;
        UndoToast.BeginAnimation(OpacityProperty, new System.Windows.Media.Animation.DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(150)));
        undoTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(1) };
        undoTimer.Tick += (_, _) =>
        {
            if (--left <= 0) { CloseUndo(); return; }
            UndoLabel.Text = $"撤销 ({left})";
        };
        undoTimer.Start();
    }

    /// <summary>关闭提示条，删除生效（撤销机会作废）</summary>
    void CloseUndo()
    {
        undoTimer?.Stop();
        undoTimer = null;
        undoAction = null;
        UndoToast.BeginAnimation(OpacityProperty, null);
        UndoToast.Visibility = Visibility.Collapsed;
    }

    void Undo_Click(object sender, RoutedEventArgs e)
    {
        var a = undoAction;
        CloseUndo();
        a?.Invoke();
    }

    /// <summary>删除分组时默认选中的接收分组：同栏紧挨着的上方分组 → 同栏下方 → 列表前一个 → 后一个</summary>
    TileGroup? MergeTarget(TileGroup g)
    {
        var gp = FindChild<GroupsPanel>(GroupsHost);
        int idx = GroupsHost.Items.IndexOf(g);
        int col = gp?.ColumnOf(g, idx) ?? 0;
        var same = new List<TileGroup>();
        for (int i = 0; i < GroupsHost.Items.Count; i++)
            if (GroupsHost.Items[i] is TileGroup o && o != g && o.LayoutRow >= 0 && (gp?.ColumnOf(o, i) ?? 0) == col) same.Add(o);
        var above = same.Where(o => o.LayoutRow < g.LayoutRow).OrderByDescending(o => o.LayoutRow).FirstOrDefault();
        if (above != null) return above;
        var below = same.Where(o => o.LayoutRow > g.LayoutRow).OrderBy(o => o.LayoutRow).FirstOrDefault();
        if (below != null) return below;
        int li = cfg.Groups.IndexOf(g);
        if (li > 0) return cfg.Groups[li - 1];
        return li + 1 < cfg.Groups.Count ? cfg.Groups[li + 1] : null;
    }

    // ===================== 左侧栏 =====================

    // 左上角按钮：收起 / 展开应用列表（状态写入配置）
    void Rail_Menu(object sender, RoutedEventArgs e)
    {
        cfg.AppListCollapsed = !cfg.AppListCollapsed;
        listPeek = false;
        ConfigStore.Save(cfg);
        AnimateList();
        if (!ListHidden)
        {
            if (!appsLoaded) _ = EnsureAppsLoadedAsync();
            else if (listIconsCleared) EnsureVisibleAppIcons();
        }
        SearchBox.Focus();
    }

    const double ListWidth = 290;
    /// <summary>列表收起时开始打字搜索：临时展开显示结果（不改变保存的状态）</summary>
    bool listPeek;
    bool ListHidden => cfg.AppListCollapsed && !listPeek;
    /// <summary>窗口比配置宽度窄的部分（列表收起时）</summary>
    double ListOffset => ListHidden ? ListWidth : 0;

    // ---------- 收起 / 展开动画：列宽与窗口宽度逐帧同步插值 ----------

    const double ListAnimMs = 220;
    Stopwatch? listClock;
    double listColFrom, listColTo;
    Rect32 listWinFrom, listWinTo;

    /// <summary>按当前状态（cfg.AppListCollapsed / listPeek）带动画切换列表</summary>
    void AnimateList()
    {
        if (!IsVisible || currentAnchor == null || Hwnd == IntPtr.Zero) { ApplyListState(); return; }
        double colFrom = ListColumn.ActualWidth;
        Native.GetWindowRect(Hwnd, out var a);
        StopSlide();
        ApplyListState(); // 终态：列宽、最小宽度、提示文字
        listColFrom = colFrom;
        listColTo = ListColumn.Width.Value;
        listWinFrom = new Rect32(a.l, a.t, a.r, a.b);
        listWinTo = ComputeRect(currentAnchor);
        if (Math.Abs(listColFrom - listColTo) < 0.5) { Place(listWinTo); return; }
        // 动画期间固定磁贴区宽度：窗口尺寸与 WPF 渲染不同步的那一帧也不会让分组栏重新排布
        TileScroller.Width = TileScroller.ActualWidth;
        listTurn = 0;
        listPhase = 0;
        if (listWinTo.W > listWinFrom.W)
        {
            // 展开：分层窗口每次改尺寸都要重建整块画面（约 3~4 帧才画上），逐帧加宽会看到右边缘跑在内容前面。
            // 所以窗口先一次性放大到终点尺寸，但"看得见的窗口"是 Root：Root 宽度与列表、磁贴在同一帧里一起变化。
            // Root 外的区域全透明；亚克力模糊由 DWM 按整个窗口矩形绘制、无法裁剪，所以动画期间暂时关掉模糊，
            // 改由 Root 自己画同色背景，结束后再开回来。
            TileScroller.HorizontalAlignment = HorizontalAlignment.Left;
            listWinBig = new Rect32(Math.Min(listWinFrom.L, listWinTo.L), Math.Min(listWinFrom.T, listWinTo.T),
                                    Math.Max(listWinFrom.R, listWinTo.R), Math.Max(listWinFrom.B, listWinTo.B));
            rootBgSaved = Root.Background;
            if (cfg.BlurBackground)
            {
                // 没有模糊时背后的窗口会清晰透出来；把着色调得更不透明，看起来接近模糊后的效果
                byte a0 = (byte)(accentTint >> 24);
                byte a1 = (byte)Math.Min(255, a0 + (255 - a0) * 0.75);
                Root.Background = new SolidColorBrush(Color.FromArgb(a1, (byte)accentTint, (byte)(accentTint >> 8), (byte)(accentTint >> 16)));
            }
            listRootAnim = true;
            Root.HorizontalAlignment = HorizontalAlignment.Left;
            Root.VerticalAlignment = VerticalAlignment.Top;
            SetRootVisible(listWinFrom);
            listPhase = 1;     // 先等 Root 自画背景提交上屏，再关模糊、放大窗口
            listWait = 3;
        }
        else
        {
            // 收起：磁贴区贴左随列宽左移，窗口右边缘逐帧跟随（内容先走）
            TileScroller.HorizontalAlignment = HorizontalAlignment.Left;
        }
        ListPane.IsHitTestVisible = false;
        ListColumn.Width = new GridLength(listColFrom);
        ListPane.Opacity = listColFrom / ListWidth;
        double sc = VisualTreeHelper.GetDpi(this).DpiScaleX;
        BgImage.Width = Math.Max(listWinFrom.W, listWinTo.W) / sc;
        BgImage.HorizontalAlignment = HorizontalAlignment.Left;
        listClock = Stopwatch.StartNew();
        CompositionTarget.Rendering += ListFrame;
    }

    // 分层窗口改尺寸后 WPF 要过一帧才把新内容画上去，内容和窗口宽度同一帧一起改会错位（右侧露空白 / 裁掉内容）。
    //   收起：两者逐帧交替推进，内容先走（列表变窄、磁贴左移，右侧露出一步宽的空白）→ 下一帧窗口右边缘跟上
    //   展开：窗口一步加宽（见 AnimateList），之后只对列表做动画
    // 背景图在动画中固定为展开时的宽度、靠左，只被裁剪不缩放。

    int listTurn;
    double listPendingCol;

    void ListFrame(object? sender, EventArgs e)
    {
        if (listClock == null) return;
        if (listPhase != 0) { ExpandFrame(); return; }
        if (listTurn == 0)
        {
            // 领先的一方：按时间取本步的列宽
            double t = Math.Clamp(listClock.ElapsedMilliseconds / ListAnimMs, 0, 1);
            double k = t < 0.5 ? 4 * t * t * t : 1 - Math.Pow(-2 * t + 2, 3) / 2; // cubic ease-in-out
            listPendingCol = t >= 1 ? listColTo : listColFrom + (listColTo - listColFrom) * k;
            SetListColumn(listPendingCol);
            listTurn = 1;
        }
        else
        {
            // 跟随的一方：追上上一帧领先方的位置
            SetListWindow(listPendingCol);
            listTurn = 0;
            if (listPendingCol == listColTo) { var to = listWinTo; Place(to); ApplyListState(); }
        }
    }

    // ---------- 展开：窗口取大尺寸，Root 宽度与内容同帧变化 ----------

    int listPhase;          // 0 = 未使用；1 = 准备（等 Root 背景上屏）；2 = 动画中；3 = 收尾（模糊开回后等几帧再撤掉 Root 背景）
    int listWait;
    bool listRootAnim;      // 动画期间 Root 尺寸由动画控制，UpdateCorners 不改窗口区域
    Rect32 listWinBig;
    Brush? rootBgSaved;

    void ExpandFrame()
    {
        switch (listPhase)
        {
            case 1:
                if (--listWait > 0) return;
                if (cfg.BlurBackground) Native.SetAccent(Hwnd, false, 0);
                // Win11 会按窗口矩形画圆角描边和阴影，放大后它会先跑到终点；动画期间关掉，由 Root 自己的边框代替
                SetDwmFrame(false);
                listRootAnim = true;
                Native.SetWindowRgn(Hwnd, IntPtr.Zero, true);
                Native.SetWindowPos(Hwnd, IntPtr.Zero, listWinBig.L, listWinBig.T, listWinBig.W, listWinBig.H,
                                    SWP_NOZORDER | Native.SWP_NOACTIVATE); // 一次性放大；多出的部分是透明的
                SetRootVisible(listWinFrom);
                listPhase = 2;
                listClock = Stopwatch.StartNew();
                return;
            case 2:
            {
                double t = Math.Clamp(listClock!.ElapsedMilliseconds / ListAnimMs, 0, 1);
                double k = t < 0.5 ? 4 * t * t * t : 1 - Math.Pow(-2 * t + 2, 3) / 2; // cubic ease-in-out
                SetListColumn(listColFrom + (listColTo - listColFrom) * k);
                static int Lerp(int a, int b, double k) => a + (int)Math.Round((b - a) * k);
                SetRootVisible(new Rect32(Lerp(listWinFrom.L, listWinTo.L, k), Lerp(listWinFrom.T, listWinTo.T, k),
                                          Lerp(listWinFrom.R, listWinTo.R, k), Lerp(listWinFrom.B, listWinTo.B, k)));
                if (t < 1) return;
                // 到位：窗口与 Root 都是终点尺寸，恢复布局，开回模糊（此时 Root 背景仍在，避免闪一下透明）
                listRootAnim = false;
                ResetRootLayout();
                Place(listWinTo);   // 也会恢复窗口圆角区域
                SetDwmFrame(true);
                if (cfg.BlurBackground) SetBlur();
                listPhase = 3;
                listWait = 3;
                return;
            }
            case 3:
                if (--listWait > 0) return;
                ApplyListState(); // StopListAnim 会撤掉 Root 背景
                return;
        }
    }

    /// <summary>开 / 关 DWM 给窗口画的圆角描边与阴影（关闭：不圆角 + 无描边色）</summary>
    void SetDwmFrame(bool on)
    {
        if (Hwnd == IntPtr.Zero) return;
        int border = on ? unchecked((int)0xFFFFFFFF) /* DWMWA_COLOR_DEFAULT */ : unchecked((int)0xFFFFFFFE) /* DWMWA_COLOR_NONE */;
        Native.DwmSetWindowAttribute(Hwnd, 34 /* DWMWA_BORDER_COLOR */, ref border, sizeof(int));
        if (on) UpdateCorners();
        else
        {
            int pref = 1; // DWMWCP_DONOTROUND：同时去掉圆角窗口的阴影
            Native.DwmSetWindowAttribute(Hwnd, 33, ref pref, sizeof(int));
        }
    }

    /// <summary>Root（看得见的窗口）放在大窗口里的指定屏幕矩形处</summary>
    void SetRootVisible(Rect32 v)
    {
        double sc = VisualTreeHelper.GetDpi(this).DpiScaleX;
        Native.GetWindowRect(Hwnd, out var cur); // 放大前以原窗口为基准，放大后以大窗口为基准
        Root.Margin = new Thickness((v.L - cur.l) / sc, (v.T - cur.t) / sc, 0, 0);
        Root.Width = v.W / sc;
        Root.Height = v.H / sc;
    }

    void ResetRootLayout()
    {
        Root.Margin = new Thickness(0);
        Root.Width = double.NaN;
        Root.Height = double.NaN;
        Root.HorizontalAlignment = HorizontalAlignment.Stretch;
        Root.VerticalAlignment = VerticalAlignment.Stretch;
    }

    void SetListColumn(double col)
    {
        ListColumn.Width = new GridLength(col);
        ListPane.Opacity = Math.Clamp(col / ListWidth, 0, 1);
    }

    /// <summary>窗口矩形按列宽进度在起点和终点之间插值</summary>
    void SetListWindow(double col)
    {
        double f = Math.Abs(listColTo - listColFrom) < 0.5 ? 1 : (col - listColFrom) / (listColTo - listColFrom);
        static int Lerp(int a, int b, double k) => a + (int)Math.Round((b - a) * k);
        int l = Lerp(listWinFrom.L, listWinTo.L, f), t = Lerp(listWinFrom.T, listWinTo.T, f);
        int r = Lerp(listWinFrom.R, listWinTo.R, f), b = Lerp(listWinFrom.B, listWinTo.B, f);
        Native.SetWindowPos(Hwnd, IntPtr.Zero, l, t, r - l, b - t, SWP_NOZORDER | Native.SWP_NOACTIVATE);
    }

    void StopListAnim()
    {
        if (listClock == null) return;
        listClock = null;
        CompositionTarget.Rendering -= ListFrame;
        if (listPhase != 0)
        {
            // 展开动画被打断或结束：恢复 Root 布局、背景和模糊
            bool blurOff = listPhase == 2; // 只有动画中模糊是关着的
            listPhase = 0;
            listRootAnim = false;
            ResetRootLayout();
            if (rootBgSaved != null) Root.Background = rootBgSaved;
            rootBgSaved = null;
            if (blurOff) SetDwmFrame(true);
            if (blurOff && cfg.BlurBackground) SetBlur();
        }
        TileScroller.Width = double.NaN;
        TileScroller.HorizontalAlignment = HorizontalAlignment.Stretch;
        UpdateBgWidth();
    }

    /// <summary>
    /// 背景图：展开时铺满窗口；收起时保持展开状态的宽度靠左裁剪，
    /// 这样收起 / 展开前后背景图位置与缩放不变，窗口改尺寸那一帧也不会出现背景跳动。
    /// 适应 / 居中需要看到完整的图，始终按当前窗口排版。
    /// </summary>
    void UpdateBgWidth()
    {
        if (listClock != null || RootGrid.ActualWidth <= 0) return;
        if (ListHidden && cfg.BackgroundImageFit is not ("Fit" or "Center"))
        {
            // 用窗口实际尺寸（刚 SetWindowPos 后 WPF 布局还没更新）
            double w = RootGrid.ActualWidth;
            if (Hwnd != IntPtr.Zero && Native.GetWindowRect(Hwnd, out var wr)) w = (wr.r - wr.l) / VisualTreeHelper.GetDpi(this).DpiScaleX - 2; // 减去 Root 边框
            BgImage.Width = w + ListWidth;
            BgImage.HorizontalAlignment = HorizontalAlignment.Left;
        }
        else
        {
            BgImage.Width = double.NaN;
            BgImage.HorizontalAlignment = HorizontalAlignment.Stretch;
        }
    }

    /// <summary>
    /// 收起时列宽为 0 但不隐藏控件：搜索框仍保有键盘焦点，按 Win 键后直接打字（含输入法）照样能搜索。
    /// </summary>
    void ApplyListState()
    {
        StopListAnim();
        bool hidden = ListHidden;
        // 列表始终按正常宽度排版、靠右对齐：收起时只是被列宽裁掉（仍保持排版、图标和虚拟化的行），
        // 展开动画时直接露出已画好的内容，不会出现图标 / 字母标题滞后弹出
        ListPane.Width = ListWidth - ListPane.Margin.Left - ListPane.Margin.Right;
        ListPane.HorizontalAlignment = HorizontalAlignment.Right;
        ListColumn.Width = new GridLength(hidden ? 0 : ListWidth);
        ListPane.Opacity = hidden ? 0 : 1;
        ListPane.IsHitTestVisible = !hidden;
        MinWidth = hidden ? 560 - ListWidth : 560;
        ListToggle.ToolTip = cfg.AppListCollapsed ? "展开应用列表" : "收起应用列表";
    }

    void Rail_User(object sender, RoutedEventArgs e) => OpenFolder(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile));
    void Rail_Docs(object sender, RoutedEventArgs e) => OpenFolder(Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments));
    void Rail_Pics(object sender, RoutedEventArgs e) => OpenFolder(Environment.GetFolderPath(Environment.SpecialFolder.MyPictures));
    void Rail_Settings(object sender, RoutedEventArgs e) { HideStart(); Launcher.Launch("ms-settings:"); }

    void OpenFolder(string path) { HideStart(); Launcher.Launch(path); }

    void Rail_Power(object sender, RoutedEventArgs e)
    {
        var menu = new ContextMenu();
        // Win11 电源菜单：图标 + 文字，无分隔线
        menu.MinWidth = 150;
        menu.Items.Add(MI("锁定", () => { HideStart(); Native.LockWorkStation(); }, glyph: "\uE72E"));
        menu.Items.Add(MI("注销", () => { HideStart(); RunShutdown("/l"); }, glyph: "\uF3B1"));
        menu.Items.Add(MI("睡眠", () => { HideStart(); Native.SetSuspendState(false, false, false); }, glyph: "\uE708"));
        menu.Items.Add(MI("关机", () => { HideStart(); RunShutdown("/s /hybrid /t 0"); }, glyph: "\uE7E8"));
        menu.Items.Add(MI("重启", () => { HideStart(); RunShutdown("/r /t 0"); }, glyph: "\uE777"));
        // 像 Win11 一样弹在电源按钮正上方（抵消菜单阴影留白 10px，再留 4px 间隙）
        menu.HorizontalOffset = 0;
        menu.VerticalOffset = 6;
        OpenMenu(menu, (FrameworkElement)sender, PlacementMode.Top);
    }

    static void RunShutdown(string args) =>
        Process.Start(new ProcessStartInfo("shutdown.exe", args) { CreateNoWindow = true, UseShellExecute = false });

    // ===================== 工具 =====================

    internal static MenuItem MI(string header, Action? click = null, bool? isChecked = null, string? glyph = null)
    {
        var m = new MenuItem { Header = header };
        if (glyph != null) m.Icon = Glyph(glyph);
        if (click != null) m.Click += (_, _) => click();
        if (isChecked.HasValue) m.IsChecked = isChecked.Value;
        return m;
    }

    /// <summary>菜单图标：Segoe Fluent Icons 字形</summary>
    static TextBlock Glyph(string g) => new()
    {
        Text = g, FontSize = 16,
        FontFamily = (FontFamily)Application.Current.Resources["IconFont"],
    };

    static readonly string[] MenuThemeKeys =
    [
        "MenuFill", "MenuStroke", "MenuHover", "MenuPressed", "MenuFg", "MenuSubFg", "MenuDisabledFg",
        "MenuSeparator", "MenuCorner", "MenuPadding", "MenuItemHeight", "ItemCorner",
    ];

    /// <summary>菜单是独立浮层，查不到窗口自身 Resources 里的主题值：打开前复制过去（托盘菜单也用）</summary>
    internal void ThemeMenu(ContextMenu menu)
    {
        foreach (var key in MenuThemeKeys)
            if (Resources.Contains(key)) menu.Resources[key] = Resources[key];
    }

    void OpenMenu(ContextMenu menu, FrameworkElement target, PlacementMode mode = PlacementMode.MousePoint)
    {
        ThemeMenu(menu);
        menu.PlacementTarget = target;
        menu.Placement = mode;
        openMenu = menu; // 记录当前菜单，隐藏窗口时一并关闭
        menu.Closed += (_, _) => { if (openMenu == menu) openMenu = null; };
        menu.IsOpen = true;
    }

    static T? FindAncestor<T>(DependencyObject? d) where T : DependencyObject
    {
        while (d != null)
        {
            if (d is T t) return t;
            d = d is Visual or System.Windows.Media.Media3D.Visual3D ? VisualTreeHelper.GetParent(d) : LogicalTreeHelper.GetParent(d);
        }
        return null;
    }
}
