using System.Windows;
using System.Windows.Media;
using Microsoft.Win32;

namespace TileStart;

/// <summary>开始屏幕的浅色 / 深色主题与 Win10 / Win11 圆角风格</summary>
public static class ThemeResources
{
    /// <summary>系统"Windows 模式"是否为浅色（开始菜单、任务栏跟随的就是它）</summary>
    public static bool SystemIsLight()
    {
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
            return k?.GetValue("SystemUsesLightTheme") is int v && v != 0;
        }
        catch { return false; }
    }

    public static bool IsLight(AppConfig cfg) => cfg.Theme switch
    {
        "Light" => true,
        "Dark" => false,
        _ => SystemIsLight(),
    };

    /// <summary>"自动"背景色：与 Win11 开始菜单接近的中性色</summary>
    public static Color DefaultBackground(bool light) =>
        light ? Color.FromRgb(0xF3, 0xF3, 0xF3) : Color.FromRgb(0x20, 0x20, 0x20);

    static SolidColorBrush B(uint argb)
    {
        var b = new SolidColorBrush(Color.FromArgb((byte)(argb >> 24), (byte)(argb >> 16), (byte)(argb >> 8), (byte)argb));
        b.Freeze();
        return b;
    }

    public static void Apply(ResourceDictionary res, AppConfig cfg)
    {
        TileLayout.GroupCells = cfg.GroupMediumTiles == 4 ? 8 : 6;
        res["GroupCells"] = TileLayout.GroupCells;
        TileLayout.ShowTitles = cfg.ShowTileTitles;
        // 空分组至少留出 2 行 × 4 列的放置区域
        res["GroupMinHeight"] = 2 * TileLayout.Pitch - TileLayout.Gap;
        res["GroupMinWidth"] = 4 * TileLayout.Pitch - TileLayout.Gap;
        // 固定字号的动态磁贴内容随基准尺寸整体缩放
        var scale = new ScaleTransform(TileLayout.Scale, TileLayout.Scale);
        scale.Freeze();
        res["TileContentScale"] = scale;
        bool light = IsLight(cfg);
        bool win11 = cfg.Style != "Win10";
        var accent = ThemeHelper.AccentBrush;

        if (light)
        {
            res["Fg"] = B(0xFF1B1B1B);
            res["HoverFill"] = B(0x0F000000);
            res["PressedFill"] = B(0x1A000000);
            res["SelectedFill"] = B(0x14000000);
            res["FieldFill"] = B(0xB3FFFFFF);
            res["FieldFocusFill"] = B(0xFFFFFFFF);
            res["FieldStroke"] = B(0x26000000);
            res["FocusStroke"] = accent;
            res["SelectionFill"] = B(0x660078D4);
            res["ThumbFill"] = B(0x50000000);
            res["ThumbHoverFill"] = B(0x80000000);
            res["RailFill"] = B(0x08000000);
            res["WindowStroke"] = B(0x1F000000);
            res["OverlayFill"] = B(0xF5F3F3F3);
            res["IconPlate"] = B(0x0F000000);
        }
        else
        {
            res["Fg"] = B(0xFFFFFFFF);
            res["HoverFill"] = B(0x15FFFFFF);
            res["PressedFill"] = B(0x26FFFFFF);
            res["SelectedFill"] = B(0x22FFFFFF);
            res["FieldFill"] = B(0x1FFFFFFF);
            res["FieldFocusFill"] = B(0xFF1F1F1F);
            res["FieldStroke"] = B(0x33FFFFFF);
            res["FocusStroke"] = win11 ? accent : B(0xFFFFFFFF);
            res["SelectionFill"] = B(0x88FFFFFF);
            res["ThumbFill"] = B(0x55FFFFFF);
            res["ThumbHoverFill"] = B(0x99FFFFFF);
            res["RailFill"] = B(0x1A000000);
            res["WindowStroke"] = B(win11 ? 0x26FFFFFFu : 0x30FFFFFFu);
            res["OverlayFill"] = B(0xF5202020);
            res["IconPlate"] = B(0x1AFFFFFF);
        }

        // 磁贴三种样式：
        //   Solid       纯色（Win10），悬停白色描边
        //   Translucent 玻璃卡片，细描边，悬停描边加深并略微提亮
        //   Transparent 无背景（Win11"已固定"），悬停时出现浅色圆角背景，图标与标题居中
        string mode = cfg.TileStyle is "Solid" or "Translucent" ? cfg.TileStyle : "Transparent";
        switch (mode)
        {
            case "Solid":
                res["TileStroke"] = Brushes.Transparent;
                res["TileHoverStroke"] = B(0x80FFFFFFu);
                res["TileHoverFill"] = Brushes.Transparent;
                break;
            case "Translucent":
                res["TileStroke"] = B(light ? 0x17000000u : 0x1AFFFFFFu);
                res["TileHoverStroke"] = B(light ? 0x40000000u : 0x55FFFFFFu);
                res["TileHoverFill"] = B(light ? 0x40FFFFFFu : 0x0FFFFFFFu);
                break;
            default:
                res["TileStroke"] = Brushes.Transparent;
                res["TileHoverStroke"] = B(light ? 0x0F000000u : 0x0FFFFFFFu);
                res["TileHoverFill"] = B(light ? 0xB3FFFFFFu : 0x15FFFFFFu);
                break;
        }
        // 透明样式用 Win11 的居中布局（图标 + 标题上下居中），其余沿用 Win10 布局
        bool centered = mode == "Transparent";
        // 铺满布局与磁贴样式无关，启用时取代上面两种
        bool fill = cfg.TileContentLayout == "Fill";
        if (fill)
        {
            // 铺满布局悬停时由图标自身放大反馈（见 AppTileTpl），不显示高亮背景和描边
            res["TileHoverFill"] = Brushes.Transparent;
            res["TileHoverStroke"] = res["TileStroke"];
        }
        // 拖拽放置占位：比背景更深的一块
        res["TileDropFill"] = B(light ? 0x1F000000u : 0x59000000u);
        res["TileDropStroke"] = B(light ? 0x26000000u : 0x33FFFFFFu);
        res["TileCenteredLayout"] = !fill && centered ? Visibility.Visible : Visibility.Collapsed;
        res["TileClassicLayout"] = !fill && !centered ? Visibility.Visible : Visibility.Collapsed;
        res["TileFillLayout"] = fill ? Visibility.Visible : Visibility.Collapsed;

        ThemeHelper.TileMode = mode;
        ThemeHelper.DefaultTileHex = cfg.TileColor;
        ThemeHelper.NeutralTileBrush = mode == "Transparent"
            ? Brushes.Transparent // 仍可命中测试（窗口底色 alpha≥1，不会鼠标穿透）
            : B(light ? 0xB3FFFFFFu : 0x14FFFFFFu);
        ThemeHelper.NeutralTileText = (Brush)res["Fg"];

        // 右键菜单：Win11 圆角浮层 + 内缩高亮；Win10 直角、通栏高亮
        res["MenuFill"] = B(light ? (win11 ? 0xFFF9F9F9u : 0xFFF2F2F2u) : (win11 ? 0xFF2C2C2Cu : 0xFF2B2B2Bu));
        res["MenuStroke"] = B(light ? (win11 ? 0x1F000000u : 0xFFCCCCCCu) : (win11 ? 0x24FFFFFFu : 0xFF464646u));
        res["MenuHover"] = B(light ? (win11 ? 0x0F000000u : 0xFFDADADAu) : (win11 ? 0x14FFFFFFu : 0xFF414141u));
        res["MenuPressed"] = B(light ? 0x1A000000u : 0x22FFFFFFu);
        res["MenuFg"] = B(light ? 0xFF1B1B1Bu : 0xFFFFFFFFu);
        res["MenuSubFg"] = B(light ? 0x99000000u : 0x99FFFFFFu);
        res["MenuDisabledFg"] = B(light ? 0x5C000000u : 0x5CFFFFFFu);
        res["MenuSeparator"] = B(light ? 0x1A000000u : 0x26FFFFFFu);
        res["MenuCorner"] = new CornerRadius(win11 ? 8 : 0);
        res["MenuPadding"] = new Thickness(win11 ? 4 : 0, win11 ? 4 : 6, win11 ? 4 : 0, win11 ? 4 : 6);
        res["MenuItemHeight"] = win11 ? 32.0 : 30.0;

        // Win11：窗口 8px、列表项 4px、磁贴 4px 圆角，搜索框更圆；Win10：全部直角
        res["WindowCorner"] = new CornerRadius(win11 ? WindowRadius : 0);
        res["ItemCorner"] = new CornerRadius(win11 ? 4 : 0);
        res["TileCorner"] = new CornerRadius(win11 ? 4 : 0);
        // 铺满布局的标题底：底部圆角与应用图标自身的大圆角协调
        res["TileTitleCorner"] = win11 ? new CornerRadius(0, 0, 16, 16) : new CornerRadius(0);
        res["FieldCorner"] = new CornerRadius(win11 ? 6 : 2);
    }

    public const double WindowRadius = 8;
}
