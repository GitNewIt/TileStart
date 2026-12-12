using System.Collections.ObjectModel;
using System.ComponentModel;
using System.IO;
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Windows;
using System.Windows.Media;

namespace TileStart;

public enum TileSize { Small, Medium, Wide, Large }
public enum TileKind { App, Clock, Calendar, System, Photos }

public abstract class ObservableObject : INotifyPropertyChanged
{
    public event PropertyChangedEventHandler? PropertyChanged;

    protected bool Set<T>(ref T field, T value, [CallerMemberName] string? name = null)
    {
        if (EqualityComparer<T>.Default.Equals(field, value)) return false;
        field = value;
        Raise(name);
        return true;
    }

    protected void Raise([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

public static class TileLayout
{
    public const double DefaultCell = 48, MinCell = 30, MaxCell = 60;
    static double cell = DefaultCell;
    /// <summary>小磁贴边长（基准尺寸）；其他磁贴、图标、分组宽度都由它推算</summary>
    public static double Cell { get => cell; set => cell = Normalize(value); }
    /// <summary>限制在可调范围内并取偶数（NaN 等无效值取默认）</summary>
    public static double Normalize(double v) => double.IsFinite(v) ? 2 * Math.Round(Math.Clamp(v, MinCell, MaxCell) / 2) : DefaultCell;
    /// <summary>相对默认尺寸的缩放比例</summary>
    public static double Scale => cell / DefaultCell;
    public const double Gap = 4;
    public static double Pitch => cell + Gap;
    /// <summary>分组宽度（小格数）：3 个中磁贴 = 6，4 个中磁贴 = 8</summary>
    public static int GroupCells { get; set; } = 6;
    /// <summary>全局是否显示磁贴标题（总开关，单个磁贴仍可单独隐藏）</summary>
    public static bool ShowTitles { get; set; } = true;
    /// <summary>一个分组栏的宽度（分组宽度 + 右侧 24 间隔）</summary>
    public static double GroupColumnWidth => GroupCells * Pitch - Gap + 24;
}

public class Tile : ObservableObject
{
    string id = Guid.NewGuid().ToString("N");
    string title = "";
    string? target, arguments, color;
    TileSize size = TileSize.Medium;
    bool showTitle = true;

    public string Id { get => id; set => Set(ref id, value); }
    public TileKind Kind { get; set; } = TileKind.App;
    public string Title { get => title; set => Set(ref title, value); }
    /// <summary>App: 文件路径 / shell:AppsFolder\AUMID / URL；Photos: 图片文件夹</summary>
    public string? Target { get => target; set => Set(ref target, value); }
    public string? Arguments { get => arguments; set => Set(ref arguments, value); }

    /// <summary>程序启动的工作目录，空值表示使用程序所在目录。</summary>
    public string? WorkingDirectory { get; set; }
    /// <summary>当前磁贴单独编辑的快捷方式副本，避免影响同源磁贴。</summary>
    public string? ShortcutPath { get; set; }

    /// <summary>应用磁贴实际启动和读取图标的路径，快捷方式优先使用独立副本。</summary>
    [JsonIgnore] public string? LaunchTarget => ShortcutPath ?? PinnedShortcuts.Resolve(Target);

    public TileSize Size
    {
        get => size;
        set
        {
            if (!Set(ref size, value)) return;
            foreach (var n in new[] { nameof(ColSpan), nameof(RowSpan), nameof(PixelWidth), nameof(PixelHeight),
                         nameof(IconSize), nameof(FillPadding), nameof(TitleVisibility), nameof(DetailVisibility), nameof(CompactVisibility) })
                Raise(n);
        }
    }

    /// <summary>#RRGGBB / #AARRGGBB，null = 系统主题色</summary>
    public string? Color
    {
        get => color;
        set { if (Set(ref color, value)) RefreshBackground(); }
    }

    public bool ShowTitle
    {
        get => showTitle;
        set { if (Set(ref showTitle, value)) Raise(nameof(TitleVisibility)); }
    }

    bool liveEnabled = true;
    /// <summary>动态磁贴开关（时钟 / 日历 / 系统监视 / 照片）；关闭后显示为静态图标 + 标题</summary>
    public bool LiveEnabled
    {
        get => liveEnabled;
        set { if (Set(ref liveEnabled, value)) Raise(nameof(IsLiveOff)); }
    }

    /// <summary>可动态显示的磁贴且已关闭动态</summary>
    [JsonIgnore] public bool IsLiveOff => Kind != TileKind.App && !liveEnabled;

    /// <summary>没有应用图标时显示的字形（动态磁贴关闭后按类型显示）</summary>
    [JsonIgnore] public string Glyph => Kind switch
    {
        TileKind.Clock => "\uE823",
        TileKind.Calendar => "\uE787",
        TileKind.System => "\uE9D9",
        TileKind.Photos => "\uEB9F",
        _ => "\uE7C3",
    };

    /// <summary>在分组网格中的位置（单元格行 / 列）；为空表示按顺序自动排列</summary>
    public int? Row { get; set; }
    public int? Col { get; set; }

    // ---------- 运行时属性（不保存） ----------
    /// <summary>最近一次排布时实际所在的单元格（由 TilePanel 写入，-1 表示尚未排布）</summary>
    [JsonIgnore] public int LayoutRow { get; set; } = -1;
    [JsonIgnore] public int LayoutCol { get; set; } = -1;
    bool isDragging;
    /// <summary>正在被拖动：磁贴本身显示为放置位置的占位（加深背景、隐藏内容）</summary>
    [JsonIgnore] public bool IsDragging { get => isDragging; set => Set(ref isDragging, value); }
    /// <summary>拖动开始时所在的分组和位置（同一行内移动时，其余磁贴向空出的位置顺移）</summary>
    [JsonIgnore] public object? DragOriginGroup { get; set; }
    [JsonIgnore] public int DragOriginRow { get; set; } = -1;
    [JsonIgnore] public int DragOriginCol { get; set; } = -1;
    /// <summary>拖动中与被拖磁贴跨行交换时临时让到的位置（松手后保存，取消则丢弃）</summary>
    [JsonIgnore] public int? SwapRow { get; set; }
    [JsonIgnore] public int? SwapCol { get; set; }
    [JsonIgnore] public int ColSpan => Size switch { TileSize.Small => 1, TileSize.Medium => 2, _ => 4 };
    [JsonIgnore] public int RowSpan => Size switch { TileSize.Small => 1, TileSize.Large => 4, _ => 2 };
    [JsonIgnore] public double PixelWidth => ColSpan * TileLayout.Pitch - TileLayout.Gap;
    [JsonIgnore] public double PixelHeight => RowSpan * TileLayout.Pitch - TileLayout.Gap;
    /// <summary>图标尺寸：默认中 / 宽 32（与 Win11 开始菜单「已固定」的图标一致），小 26，大 96，随基准尺寸缩放</summary>
    [JsonIgnore] public double IconSize => Math.Round(TileLayout.Scale * Size switch { TileSize.Small => 26, TileSize.Large => 96, _ => 32 });
    /// <summary>铺满布局下图标四周的留白</summary>
    [JsonIgnore] public Thickness FillPadding => new(Math.Round(TileLayout.Scale * Size switch { TileSize.Small => 4, TileSize.Large => 16, _ => 8 }));
    [JsonIgnore] public Brush Background => ThemeHelper.TileBackground(Color);
    [JsonIgnore] public Brush Foreground => ThemeHelper.TileForeground(Color);
    [JsonIgnore] public Visibility TitleVisibility => TileLayout.ShowTitles && ShowTitle && Size != TileSize.Small ? Visibility.Visible : Visibility.Collapsed;
    [JsonIgnore] public Visibility DetailVisibility => Size != TileSize.Small ? Visibility.Visible : Visibility.Collapsed;
    [JsonIgnore] public Visibility CompactVisibility => Size == TileSize.Small ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>最近一次请求图标时的像素尺寸（0 = 尚未请求）</summary>
    [JsonIgnore] public int IconPixels { get; set; }

    ImageSource? icon, liveImage;
    string? live1, live2, live3;
    double liveValue1, liveValue2;

    [JsonIgnore] public ImageSource? Icon { get => icon; set => Set(ref icon, value); }
    [JsonIgnore] public ImageSource? LiveImage { get => liveImage; set => Set(ref liveImage, value); }
    [JsonIgnore] public string? Live1 { get => live1; set => Set(ref live1, value); }
    [JsonIgnore] public string? Live2 { get => live2; set => Set(ref live2, value); }
    [JsonIgnore] public string? Live3 { get => live3; set => Set(ref live3, value); }
    [JsonIgnore] public double LiveValue1 { get => liveValue1; set => Set(ref liveValue1, value); }
    [JsonIgnore] public double LiveValue2 { get => liveValue2; set => Set(ref liveValue2, value); }

    public void RefreshBackground()
    {
        Raise(nameof(Background));
        Raise(nameof(Foreground));
    }

    /// <summary>基准尺寸改变后刷新</summary>
    public void RefreshSize()
    {
        Raise(nameof(PixelWidth));
        Raise(nameof(PixelHeight));
        Raise(nameof(IconSize));
        Raise(nameof(FillPadding));
    }

    /// <summary>全局标题开关改变后刷新</summary>
    public void RefreshTitle() => Raise(nameof(TitleVisibility));

    public static Tile CreateApp(string title, string target, TileSize size = TileSize.Medium)
    {
        PinnedShortcuts.Capture(target, replace: true);
        return new() { Kind = TileKind.App, Title = title, Target = target, Size = size };
    }

    public static Tile CreateLive(TileKind kind)
    {
        var t = new Tile { Kind = kind };
        switch (kind)
        {
            case TileKind.Clock: t.Title = "时钟"; t.Size = TileSize.Wide; break;
            case TileKind.Calendar: t.Title = "日历"; t.Size = TileSize.Medium; break;
            case TileKind.System: t.Title = "系统监视"; t.Size = TileSize.Medium; break;
            case TileKind.Photos:
                t.Title = "照片"; t.Size = TileSize.Wide;
                t.Target = Environment.GetFolderPath(Environment.SpecialFolder.MyPictures);
                break;
        }
        return t;
    }
}

public class TileGroup : ObservableObject
{
    string name = "";
    public string Name { get => name; set => Set(ref name, value); }
    public ObservableCollection<Tile> Tiles { get; set; } = new();
    /// <summary>所在的分组栏（列）；为空时按顺序轮流分配到各栏</summary>
    public int? Column { get; set; }
    /// <summary>在栏内的纵向位置（以小磁贴一格为单位）；为空时紧接在上一个分组下方</summary>
    public int? Row { get; set; }
    /// <summary>本次排布实际所在的行（不保存）</summary>
    [JsonIgnore] public int LayoutRow { get; set; } = -1;
    /// <summary>本次排布实际所在的纵向像素位置（不保存）</summary>
    [JsonIgnore] public double LayoutY { get; set; }
    /// <summary>拖动分组期间使用的精确纵向像素位置（不保存，松手后清空）</summary>
    [JsonIgnore] public double? DragY { get; set; }

    int? cells;
    /// <summary>该分组自己的宽度（小格数：6 = 3 个中磁贴，8 = 4 个中磁贴）；为空时用设置里的分组宽度</summary>
    public int? Cells { get => cells; set { if (Set(ref cells, value)) Raise(nameof(EffectiveCells)); } }
    /// <summary>实际宽度（小格数）</summary>
    [JsonIgnore] public int EffectiveCells => cells ?? TileLayout.GroupCells;
    /// <summary>设置里的默认分组宽度改变后刷新</summary>
    public void RefreshCells() => Raise(nameof(EffectiveCells));
    /// <summary>分组栏宽度（分组宽度 + 右侧 24 间隔）</summary>
    [JsonIgnore] public double ColumnWidth => EffectiveCells * TileLayout.Pitch - TileLayout.Gap + 24;

    bool isDragging;
    /// <summary>正在被拖动：分组本身显示为放置占位</summary>
    [JsonIgnore] public bool IsDragging { get => isDragging; set => Set(ref isDragging, value); }
}

public class AppConfig
{
    public ObservableCollection<TileGroup> Groups { get; set; } = new();
    /// <summary>单击 Win 键打开磁贴开始屏幕，替代系统开始菜单</summary>
    public bool TakeOverWinKey { get; set; } = true;
    /// <summary>点击任务栏开始按钮打开磁贴开始屏幕（按住 Shift 点击仍打开系统菜单）</summary>
    public bool TakeOverStartButton { get; set; } = true;
    /// <summary>在任务栏通知区域显示托盘图标</summary>
    public bool ShowTrayIcon { get; set; } = true;
    /// <summary>从资源管理器右键菜单固定后，打开开始屏幕并高亮该磁贴；默认关闭（静默固定）</summary>
    public bool ShowAfterPin { get; set; }
    /// <summary>后台自动检查新版本（仅安装版），默认关闭</summary>
    public bool AutoCheckUpdate { get; set; }
    /// <summary>已弹过通知的新版本号，同一版本只提醒一次</summary>
    public string? NotifiedUpdate { get; set; }
    /// <summary>Win 键 / 热键 / 托盘打开时使用的显示器：Mouse（鼠标所在） / Primary（主显示器）</summary>
    public string WinKeyMonitor { get; set; } = "Mouse";
    /// <summary>全局快捷键，如 "Ctrl+Alt+Z"；空字符串 = 不使用</summary>
    public string Hotkey { get; set; } = "Ctrl+Alt+Z";

    // ---- 位置与大小（单位：DIP，会按目标显示器 DPI 缩放） ----
    /// <summary>窗口宽度（含应用列表；列表收起时实际窗口窄一个列表宽度）</summary>
    public double Width { get; set; } = 1060;
    /// <summary>左侧栏按钮是否显示（电源按钮始终显示）</summary>
    public bool RailUser { get; set; } = true;
    public bool RailDocs { get; set; } = true;
    public bool RailPics { get; set; } = true;
    public bool RailSettings { get; set; } = true;
    /// <summary>应用列表已收起（左上角按钮切换）</summary>
    public bool AppListCollapsed { get; set; }
    public double Height { get; set; } = 700;
    /// <summary>Auto（跟随任务栏对齐） / Button（对齐开始按钮） / Left / Center / Right</summary>
    public string Alignment { get; set; } = "Auto";
    /// <summary>与任务栏 / 屏幕边缘的间距</summary>
    public double Margin { get; set; } = 0;

    // ---- 外观 ----
    /// <summary>Win11（圆角） / Win10（直角）</summary>
    public string Style { get; set; } = "Win11";
    /// <summary>System（跟随系统浅色/深色） / Light / Dark</summary>
    public string Theme { get; set; } = "System";
    /// <summary>背景色，null = 跟随主题自动</summary>
    public string? BackgroundColor { get; set; }
    /// <summary>配置版本，用于升级旧配置</summary>
    public int Version { get; set; }
    public double BackgroundOpacity { get; set; } = 0.85;
    public bool BlurBackground { get; set; } = true;
    public string? BackgroundImage { get; set; }
    public double BackgroundImageOpacity { get; set; } = 0.6;
    /// <summary>背景图契合度：Fill 填充 / Fit 适应 / Stretch 拉伸 / Tile 平铺 / Center 居中</summary>
    public string BackgroundImageFit { get; set; } = "Fill";
    /// <summary>Transparent（Win11 透明，悬停显示背景） / Translucent（玻璃卡片） / Solid（Win10 纯色）</summary>
    public string TileStyle { get; set; } = "Transparent";
    /// <summary>小磁贴边长（基准尺寸，30~60 的偶数）；其他磁贴、图标和分组宽度按比例变化</summary>
    public double TileCell { get; set; } = TileLayout.DefaultCell;
    /// <summary>全局显示磁贴标题；关闭后所有磁贴都不显示标题</summary>
    public bool ShowTileTitles { get; set; } = true;
    /// <summary>磁贴图标与标题的布局：Stacked（图标在上、标题在下） / Fill（图标铺满磁贴，悬停时标题叠在图标上）</summary>
    public string TileContentLayout { get; set; } = "Stacked";
    /// <summary>分组宽度：可容纳几个中磁贴（3 或 4）</summary>
    public int GroupMediumTiles { get; set; } = 3;
    /// <summary>磁贴默认颜色，null = 系统主题色（纯色）/ 中性玻璃（半透明）</summary>
    public string? TileColor { get; set; }
}

public static class ConfigStore
{
    public static string Dir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "TileStart");
    public static string FilePath => Path.Combine(Dir, "config.json");

    static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
        Converters = { new JsonStringEnumConverter() },
        Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
    };

    public static AppConfig Load()
    {
        try
        {
            if (File.Exists(FilePath))
            {
                var cfg = JsonSerializer.Deserialize<AppConfig>(File.ReadAllText(FilePath), Options);
                if (cfg != null)
                {
                    if (cfg.Version < 2)
                    {
                        // 旧版本把深色 #1E1E1E 写死为默认背景，升级为"跟随主题"
                        if (string.Equals(cfg.BackgroundColor, "#1E1E1E", StringComparison.OrdinalIgnoreCase)) cfg.BackgroundColor = null;
                        cfg.Version = 2;
                    }
                    PinnedShortcuts.CaptureAll(cfg);
                    return cfg;
                }
            }
        }
        catch (Exception ex)
        {
            App.Log(ex);
            try { File.Copy(FilePath, FilePath + ".broken", true); } catch { }
        }
        return CreateDefault();
    }

    public static void Save(AppConfig cfg)
    {
        try
        {
            PinnedShortcuts.CaptureAll(cfg);
            Directory.CreateDirectory(Dir);
            var tmp = FilePath + ".tmp";
            File.WriteAllText(tmp, JsonSerializer.Serialize(cfg, Options));
            File.Move(tmp, FilePath, true);
        }
        catch (Exception ex) { App.Log(ex); }
    }

    static AppConfig CreateDefault()
    {
        string win = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
        string sys = Environment.GetFolderPath(Environment.SpecialFolder.System);
        var cfg = new AppConfig { Version = 2 };

        var g1 = new TileGroup { Name = "工作效率" };
        g1.Tiles.Add(Tile.CreateLive(TileKind.Clock));
        g1.Tiles.Add(Tile.CreateLive(TileKind.Calendar));
        g1.Tiles.Add(Tile.CreateLive(TileKind.System));
        g1.Tiles.Add(Tile.CreateApp("文件资源管理器", Path.Combine(win, "explorer.exe")));
        g1.Tiles.Add(Tile.CreateApp("设置", @"shell:AppsFolder\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"));
        g1.Tiles.Add(Tile.CreateApp("记事本", @"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", TileSize.Small));
        g1.Tiles.Add(Tile.CreateApp("计算器", @"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", TileSize.Small));
        g1.Tiles.Add(Tile.CreateApp("命令提示符", Path.Combine(sys, "cmd.exe"), TileSize.Small));
        g1.Tiles.Add(Tile.CreateApp("任务管理器", Path.Combine(sys, "Taskmgr.exe"), TileSize.Small));

        var g2 = new TileGroup { Name = "娱乐" };
        g2.Tiles.Add(Tile.CreateLive(TileKind.Photos));
        g2.Tiles.Add(Tile.CreateApp("Microsoft Edge", @"shell:AppsFolder\MSEdge"));
        g2.Tiles.Add(Tile.CreateApp("Microsoft Store", @"shell:AppsFolder\Microsoft.WindowsStore_8wekyb3d8bbwe!App"));

        cfg.Groups.Add(g1);
        cfg.Groups.Add(g2);
        return cfg;
    }
}
