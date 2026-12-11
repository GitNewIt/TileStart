using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using System.Windows.Threading;

namespace TileStart;

public partial class SettingsWindow : Window
{
    static readonly string[] BgPalette =
        ["#F3F3F3", "#E6ECF5", "#1E1E1E", "#000000", "#2B2B2B", "#1B2A41", "#10304A", "#0F3D3E", "#1E3A1E", "#2D1B3D", "#3D1B2B", "#3B2416", "#404040"];

    readonly AppConfig cfg;
    readonly Updater updater;
    readonly Action installUpdate;
    readonly Action applied;
    readonly Action<bool> preview;
    readonly Func<bool> hotkeyOk;
    readonly DispatcherTimer saveTimer = new() { Interval = TimeSpan.FromMilliseconds(600) };
    bool loading = true;

    /// <param name="installUpdate">下载并安装 updater 找到的新版本</param>
    /// <param name="applied">设置变化后调用：应用到钩子 / 窗口</param>
    /// <param name="preview">true 时显示开始屏幕并保持打开，用于实时预览</param>
    public SettingsWindow(AppConfig cfg, Updater updater, Action installUpdate, Action applied, Func<bool> hotkeyOk, Action<bool> preview)
    {
        this.cfg = cfg;
        this.updater = updater;
        this.installUpdate = installUpdate;
        this.applied = applied;
        this.preview = preview;
        this.hotkeyOk = hotkeyOk;
        InitializeComponent();
#pragma warning disable WPF0001
        ThemeMode = ThemeMode.Dark; // WPF Fluent 主题（.NET 9+）
#pragma warning restore WPF0001
        SourceInitialized += (_, _) => FitToScreen();

        saveTimer.Tick += (_, _) => { saveTimer.Stop(); ConfigStore.Save(cfg); };
        BuildSwatches();
        LoadValues();
        loading = false;
        InitAbout();
        // 这两项也能在开始屏幕空白处右键修改，回到本窗口时同步显示
        Activated += (_, _) =>
        {
            loading = true;
            LoadTileContentValues();
            loading = false;
        };
        Closed += (_, _) =>
        {
            updater.PropertyChanged -= Updater_Changed;
            preview(false);
            saveTimer.Stop();
            ConfigStore.Save(cfg);
        };
    }

    /// <summary>
    /// 在鼠标所在显示器的工作区内居中，放不下时缩小，避免标题栏跑到屏幕外无法拖动。
    /// 用物理像素定位，各显示器缩放不同时也准确。
    /// </summary>
    void FitToScreen()
    {
        var mon = Monitors.AtCursor();
        int w = Math.Min((int)Math.Round(Width * mon.Scale), mon.Work.W);
        int h = Math.Min((int)Math.Round(Height * mon.Scale), mon.Work.H);
        int x = mon.Work.L + (mon.Work.W - w) / 2;
        int y = mon.Work.T + (mon.Work.H - h) / 2;
        var hwnd = new System.Windows.Interop.WindowInteropHelper(this).Handle;
        const uint flags = 0x0004 /* SWP_NOZORDER */ | Native.SWP_NOACTIVATE;
        Native.SetWindowPos(hwnd, IntPtr.Zero, x, y, w, h, flags);
        // 移到缩放不同的显示器时系统会再按 DPI 改一次尺寸，重设一遍
        Native.SetWindowPos(hwnd, IntPtr.Zero, x, y, w, h, flags);
    }

    void LoadValues()
    {
        ChkAutoStart.IsChecked = SafeAutoStart();
        ChkContextMenu.IsChecked = SafeContextMenu();
        ChkShowAfterPin.IsChecked = cfg.ShowAfterPin;
        ChkTrayIcon.IsChecked = cfg.ShowTrayIcon;
        ChkAutoUpdate.IsChecked = cfg.AutoCheckUpdate;
        ChkWinKey.IsChecked = cfg.TakeOverWinKey;
        ChkStartButton.IsChecked = cfg.TakeOverStartButton;
        SelectByTag(CmbAlign, cfg.Alignment);
        SelectByTag(CmbMonitor, cfg.WinKeyMonitor);
        SelectByTag(CmbStyle, cfg.Style);
        SelectByTag(CmbTheme, cfg.Theme);
        SelectByTag(CmbTileStyle, cfg.TileStyle);
        LoadTileContentValues();
        SldTileCell.Value = TileLayout.Normalize(cfg.TileCell);
        SldMargin.Value = cfg.Margin;
        TxtBgColor.Text = cfg.BackgroundColor ?? "";
        SldOpacity.Value = Math.Round(cfg.BackgroundOpacity * 100);
        ChkBlur.IsChecked = cfg.BlurBackground;
        ChkRailUser.IsChecked = cfg.RailUser;
        ChkRailDocs.IsChecked = cfg.RailDocs;
        ChkRailPics.IsChecked = cfg.RailPics;
        ChkRailSettings.IsChecked = cfg.RailSettings;
        SldImageOpacity.Value = Math.Round(cfg.BackgroundImageOpacity * 100);
        SelectByTag(CmbImageFit, cfg.BackgroundImageFit);
        TxtHotkey.Text = string.IsNullOrEmpty(cfg.Hotkey) ? "（无）" : cfg.Hotkey;
        UpdateHotkeyStatus();
        UpdateImageText();
        UpdateBgPreview();
        UpdateTileSwatchSelection();
    }

    void LoadTileContentValues()
    {
        SelectByTag(CmbTileLayout, cfg.TileContentLayout);
        ChkTileTitles.IsChecked = cfg.ShowTileTitles;
    }

    static bool SafeAutoStart()
    {
        try { return AutoStart.IsEnabled; } catch { return false; }
    }

    static bool SafeContextMenu()
    {
        try { return ShellContextMenu.IsEnabled; } catch { return false; }
    }

    static void SelectByTag(ComboBox cb, string tag)
    {
        cb.SelectedItem = cb.Items.Cast<ComboBoxItem>().FirstOrDefault(i => (string)i.Tag == tag) ?? cb.Items[0];
    }

    static string TagOf(ComboBox cb) => (cb.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    void Changed(object sender, RoutedEventArgs e)
    {
        if (loading) return;

        if (sender == ChkAutoStart)
        {
            try { AutoStart.IsEnabled = ChkAutoStart.IsChecked == true; }
            catch (Exception ex) { App.Log(ex); }
        }
        else if (sender == ChkContextMenu)
        {
            try { ShellContextMenu.IsEnabled = ChkContextMenu.IsChecked == true; }
            catch (Exception ex)
            {
                App.Log(ex);
                // 写入或删除注册表失败时，同步回真实状态并提示用户
                loading = true;
                ChkContextMenu.IsChecked = SafeContextMenu();
                loading = false;
                MessageBox.Show($"更新右键菜单失败：{ex.Message}", "TileStart", MessageBoxButton.OK, MessageBoxImage.Warning);
            }
            return;
        }

        cfg.ShowAfterPin = ChkShowAfterPin.IsChecked == true;
        cfg.ShowTrayIcon = ChkTrayIcon.IsChecked == true;
        cfg.AutoCheckUpdate = ChkAutoUpdate.IsChecked == true;
        cfg.TakeOverWinKey = ChkWinKey.IsChecked == true;
        cfg.TakeOverStartButton = ChkStartButton.IsChecked == true;
        cfg.Alignment = TagOf(CmbAlign);
        cfg.WinKeyMonitor = TagOf(CmbMonitor);
        cfg.Style = TagOf(CmbStyle);
        cfg.Theme = TagOf(CmbTheme);
        cfg.TileStyle = TagOf(CmbTileStyle);
        // 只在改动这两项时写入，避免用过期的控件值覆盖右键菜单里的修改
        if (sender == CmbTileLayout) cfg.TileContentLayout = TagOf(CmbTileLayout);
        if (sender == ChkTileTitles) cfg.ShowTileTitles = ChkTileTitles.IsChecked == true;
        cfg.TileCell = SldTileCell.Value;
        cfg.Margin = SldMargin.Value;
        if (string.IsNullOrWhiteSpace(TxtBgColor.Text)) cfg.BackgroundColor = null; // 自动
        else if (ThemeHelper.ParseColor(TxtBgColor.Text) != null) cfg.BackgroundColor = TxtBgColor.Text.Trim();
        cfg.BackgroundOpacity = SldOpacity.Value / 100;
        cfg.BlurBackground = ChkBlur.IsChecked == true;
        cfg.RailUser = ChkRailUser.IsChecked == true;
        cfg.RailDocs = ChkRailDocs.IsChecked == true;
        cfg.RailPics = ChkRailPics.IsChecked == true;
        cfg.RailSettings = ChkRailSettings.IsChecked == true;
        cfg.BackgroundImageOpacity = SldImageOpacity.Value / 100;
        cfg.BackgroundImageFit = TagOf(CmbImageFit);

        UpdateBgPreview();
        Commit();
    }

    void Commit()
    {
        applied();
        saveTimer.Stop();
        saveTimer.Start();
    }

    // ---------------- 快捷键 ----------------

    void Hotkey_KeyDown(object sender, System.Windows.Input.KeyEventArgs e)
    {
        e.Handled = true;
        var key = e.Key == System.Windows.Input.Key.System ? e.SystemKey : e.Key;
        var mods = System.Windows.Input.Keyboard.Modifiers;
        if (key is System.Windows.Input.Key.LeftCtrl or System.Windows.Input.Key.RightCtrl
            or System.Windows.Input.Key.LeftAlt or System.Windows.Input.Key.RightAlt
            or System.Windows.Input.Key.LeftShift or System.Windows.Input.Key.RightShift
            or System.Windows.Input.Key.LWin or System.Windows.Input.Key.RWin) return;

        if (mods == System.Windows.Input.ModifierKeys.None)
        {
            if (key is System.Windows.Input.Key.Back or System.Windows.Input.Key.Delete or System.Windows.Input.Key.Escape)
                cfg.Hotkey = "";
            else if (key is >= System.Windows.Input.Key.F1 and <= System.Windows.Input.Key.F24)
                cfg.Hotkey = key.ToString();
            else return; // 普通按键必须配合修饰键
        }
        else cfg.Hotkey = HotkeyText.Format(mods, key);

        TxtHotkey.Text = string.IsNullOrEmpty(cfg.Hotkey) ? "（无）" : cfg.Hotkey;
        Commit();
        UpdateHotkeyStatus();
    }

    void UpdateHotkeyStatus()
    {
        if (string.IsNullOrEmpty(cfg.Hotkey))
            TxtHotkeyStatus.Text = "未设置快捷键。点击输入框后按下组合键即可设置";
        else if (hotkeyOk())
            TxtHotkeyStatus.Text = "点击输入框后按下新的组合键；Backspace 清除";
        else
            TxtHotkeyStatus.Text = "⚠ 该快捷键已被其他程序占用，请换一个组合";
    }

    // ---------------- 色块 ----------------

    void BuildSwatches()
    {
        // 第一个色块"自动"：跟随浅色 / 深色模式
        var auto = MakeSwatch(new LinearGradientBrush(Color.FromRgb(0xF3, 0xF3, 0xF3), Color.FromRgb(0x20, 0x20, 0x20), 45),
            "", () => TxtBgColor.Text = "");
        auto.Content = null;
        BgSwatches.Children.Add(auto);
        foreach (var hex in BgPalette)
            BgSwatches.Children.Add(MakeSwatch(ThemeHelper.BrushFromHex(hex), hex, () => TxtBgColor.Text = hex));

        foreach (var (name, hex) in StartWindow.Palette)
        {
            if (hex == "#33FFFFFF") continue;
            var h = hex;
            var brush = h == null ? ThemeHelper.AccentBrush : ThemeHelper.BrushFromHex(h);
            var b = MakeSwatch(brush, name, () =>
            {
                cfg.TileColor = h;
                UpdateTileSwatchSelection();
                Commit();
            });
            b.Tag = h ?? "";
            TileSwatches.Children.Add(b);
        }
    }

    static Button MakeSwatch(Brush brush, string tip, Action click)
    {
        var b = new Button
        {
            Width = 32, Height = 32, MinWidth = 0, MinHeight = 0, Padding = new Thickness(0),
            Margin = new Thickness(0, 0, 6, 6), ToolTip = tip,
            Background = brush, BorderThickness = new Thickness(2), BorderBrush = Brushes.Transparent,
            Template = SwatchTemplate,
        };
        b.Click += (_, _) => click();
        return b;
    }

    static readonly ControlTemplate SwatchTemplate = CreateSwatchTemplate();

    static ControlTemplate CreateSwatchTemplate()
    {
        var t = new ControlTemplate(typeof(Button));
        var bd = new FrameworkElementFactory(typeof(Border));
        bd.SetValue(Border.CornerRadiusProperty, new CornerRadius(4));
        bd.SetBinding(Border.BackgroundProperty, new System.Windows.Data.Binding("Background") { RelativeSource = System.Windows.Data.RelativeSource.TemplatedParent });
        bd.SetBinding(Border.BorderBrushProperty, new System.Windows.Data.Binding("BorderBrush") { RelativeSource = System.Windows.Data.RelativeSource.TemplatedParent });
        bd.SetBinding(Border.BorderThicknessProperty, new System.Windows.Data.Binding("BorderThickness") { RelativeSource = System.Windows.Data.RelativeSource.TemplatedParent });
        t.VisualTree = bd;
        return t;
    }

    void UpdateTileSwatchSelection()
    {
        foreach (Button b in TileSwatches.Children)
            b.BorderBrush = (string)b.Tag == (cfg.TileColor ?? "") ? Brushes.White : Brushes.Transparent;
    }

    void UpdateBgPreview()
    {
        var c = ThemeHelper.ParseColor(TxtBgColor.Text);
        BgPreview.Background = c is { } col ? new SolidColorBrush(col)
            : new SolidColorBrush(ThemeResources.DefaultBackground(ThemeResources.IsLight(cfg)));
        foreach (Button b in BgSwatches.Children)
            b.BorderBrush = string.Equals((string)b.ToolTip, TxtBgColor.Text.Trim(), StringComparison.OrdinalIgnoreCase)
                ? Brushes.White : Brushes.Transparent;
    }

    // ---------------- 背景图片 ----------------

    void PickImage_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new Microsoft.Win32.OpenFileDialog
        {
            Title = "选择背景图片",
            Filter = "图片|*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.webp|所有文件|*.*",
        };
        if (!string.IsNullOrEmpty(cfg.BackgroundImage)) dlg.InitialDirectory = Path.GetDirectoryName(cfg.BackgroundImage);
        if (dlg.ShowDialog(this) != true) return;
        cfg.BackgroundImage = dlg.FileName;
        UpdateImageText();
        Commit();
    }

    void ClearImage_Click(object sender, RoutedEventArgs e)
    {
        cfg.BackgroundImage = null;
        UpdateImageText();
        Commit();
    }

    void UpdateImageText() =>
        TxtImage.Text = string.IsNullOrEmpty(cfg.BackgroundImage) ? "未设置" : cfg.BackgroundImage;

    // ---------------- 关于与更新 ----------------

    void InitAbout()
    {
        // Image 直接引用 ico 会取到小尺寸的一帧，这里取最大的
        ImgLogo.Source = System.Windows.Media.Imaging.BitmapDecoder.Create(new Uri("pack://application:,,,/app.ico"),
            System.Windows.Media.Imaging.BitmapCreateOptions.None, System.Windows.Media.Imaging.BitmapCacheOption.OnLoad)
            .Frames.MaxBy(f => f.PixelWidth);
        TxtVersion.Text = $"版本 {AppInfo.Version}（{(AppInfo.IsInstalled ? "安装版" : "便携版")}）";
        LnkRepo.NavigateUri = new Uri(AppInfo.RepoUrl);
        LnkRepo.Inlines.Add(AppInfo.RepoUrl);
        AutoUpdateCard.Visibility = AppInfo.IsInstalled ? Visibility.Visible : Visibility.Collapsed;
        updater.PropertyChanged += Updater_Changed;
        UpdateUpdateCard();
    }

    /// <summary>滚动到最底部的「关于」</summary>
    public void ScrollToAbout() => Dispatcher.BeginInvoke(DispatcherPriority.Loaded, Scroller.ScrollToEnd);

    void Updater_Changed(object? sender, System.ComponentModel.PropertyChangedEventArgs e) => UpdateUpdateCard();

    void UpdateUpdateCard()
    {
        var latest = updater.Latest;
        TxtUpdateTitle.Text = updater.State switch
        {
            UpdateState.Checking => "正在检查更新…",
            UpdateState.UpToDate => "已是最新版本",
            UpdateState.Available => $"发现新版本 {latest!.Version}",
            UpdateState.Downloading => $"正在下载 {latest!.Version}… {updater.Progress:0}%",
            UpdateState.Installing => $"正在安装 {latest!.Version}…",
            UpdateState.Failed => "检查更新失败",
            _ => "检查更新",
        };
        TxtUpdateDesc.Text = updater.Error ?? updater.State switch
        {
            UpdateState.Available when updater.CanInstall => $"安装包 {latest!.Size / 1048576.0:0.#} MB，更新后自动重新启动，磁贴和设置会保留",
            UpdateState.Available when AppInfo.IsInstalled => "此版本没有可直接安装的安装包，请前往 GitHub 下载",
            UpdateState.Available => "便携版请下载新的压缩包，解压后覆盖原文件",
            UpdateState.Downloading => "可以关闭本窗口，下载会在后台继续",
            UpdateState.Installing => "TileStart 将关闭，安装完成后自动重新启动",
            _ => "从 GitHub Releases 获取最新版本",
        };
        PrgUpdate.Value = updater.Progress;
        PrgUpdate.Visibility = updater.State == UpdateState.Downloading ? Visibility.Visible : Visibility.Collapsed;
        BtnNotes.Visibility = updater.State == UpdateState.Available ? Visibility.Visible : Visibility.Collapsed;
        BtnUpdate.Content = updater.State switch
        {
            UpdateState.Available => updater.CanInstall ? "安装更新" : "前往下载",
            UpdateState.Downloading => "取消",
            _ => "检查更新",
        };
        BtnUpdate.IsEnabled = updater.State is not (UpdateState.Checking or UpdateState.Installing);
        if (updater.State == UpdateState.Available) BtnUpdate.SetResourceReference(StyleProperty, "AccentButtonStyle");
        else BtnUpdate.ClearValue(StyleProperty);
    }

    void Update_Click(object sender, RoutedEventArgs e)
    {
        switch (updater.State)
        {
            case UpdateState.Available when updater.CanInstall: installUpdate(); break;
            case UpdateState.Available: Launcher.Launch(updater.Latest!.PageUrl); break;
            case UpdateState.Downloading: updater.CancelDownload(); break;
            default: _ = updater.CheckAsync(); break;
        }
    }

    void Notes_Click(object sender, RoutedEventArgs e)
    {
        if (updater.Latest is { } u) Launcher.Launch(u.PageUrl);
    }

    void Link_Navigate(object sender, System.Windows.Navigation.RequestNavigateEventArgs e)
    {
        Launcher.Launch(e.Uri.AbsoluteUri);
        e.Handled = true;
    }

    // ---------------- 底部按钮 ----------------

    void Preview_Changed(object sender, RoutedEventArgs e)
    {
        bool on = BtnPreview.IsChecked == true;
        Topmost = on; // 开始屏幕是置顶窗口，预览时让设置窗口留在它上面
        preview(on);
        Activate();
    }

    void ResetAppearance_Click(object sender, RoutedEventArgs e)
    {
        var d = new AppConfig();
        cfg.BackgroundColor = d.BackgroundColor;
        cfg.BackgroundOpacity = d.BackgroundOpacity;
        cfg.BlurBackground = d.BlurBackground;
        cfg.BackgroundImage = null;
        cfg.BackgroundImageOpacity = d.BackgroundImageOpacity;
        cfg.BackgroundImageFit = d.BackgroundImageFit;
        cfg.TileColor = null;
        loading = true;
        LoadValues();
        loading = false;
        Commit();
    }

    void OpenConfig_Click(object sender, RoutedEventArgs e)
    {
        Directory.CreateDirectory(ConfigStore.Dir);
        Launcher.Launch(ConfigStore.Dir);
    }

    void Close_Click(object sender, RoutedEventArgs e) => Close();
}
