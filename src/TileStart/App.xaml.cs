using System.IO;
using System.IO.Pipes;
using System.Text;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using Drawing = System.Drawing;
using WinForms = System.Windows.Forms;

namespace TileStart;

public partial class App : Application
{
    const string MutexName = "TileStart.SingleInstance.Mutex";
    const string ShowEventName = "TileStart.Show.Event";
    const string IpcPipeName = "TileStart.Ipc.Pipe";
    const int HotkeyId = 0x5157;

    Mutex? mutex;
    EventWaitHandle? showEvent;
    CancellationTokenSource? ipcCts;
    WinForms.NotifyIcon? tray;
    StartWindow? win;
    WinKeyHook? hook;
    StartButtonHook? startHook;
    AppConfig cfg = null!;
    SettingsWindow? settings;
    readonly Updater updater = new();
    System.Windows.Threading.DispatcherTimer? updateTimer;
    IntPtr hwnd;

    protected override void OnStartup(StartupEventArgs e)
    {
        // 使用 WPF 纯软件渲染，避免常驻进程加载大型 Direct3D / 显卡驱动模块（可省约 90~110 MB 内存）
        RenderOptions.ProcessRenderMode = RenderMode.SoftwareOnly;

        base.OnStartup(e);

        if (e.Args.Contains(LogonTask.RemoveArg))
        {
            // 卸载程序调用：清理登录计划任务后立即退出
            LogonTask.Remove();
            Shutdown();
            return;
        }
        if (e.Args.Contains(LogonTask.StartArg) && !AutoStart.IsActive)
        {
            // 用户在任务管理器等处关闭了启动项：计划任务随之失效
            LogonTask.Remove();
            Shutdown();
            return;
        }

        string? pinPath = TryGetPinPath(e.Args);

        mutex = new Mutex(true, MutexName, out bool created);
        if (!created)
        {
            // 已在运行：若带 --pin 参数则通过命名管道转发给原实例，否则通知原实例显示开始屏幕
            if (!string.IsNullOrWhiteSpace(pinPath))
                SendPinToRunningInstance(pinPath);
            else if (!e.Args.Contains("--background")) // 登录时计划任务已先启动，随后执行的 Run 启动项静默退出
                try { EventWaitHandle.OpenExisting(ShowEventName).Set(); } catch { }
            Shutdown();
            return;
        }
        showEvent = new EventWaitHandle(false, EventResetMode.AutoReset, ShowEventName);
        ThreadPool.RegisterWaitForSingleObject(showEvent,
            (_, _) => Dispatcher.BeginInvoke(() => win?.ShowStart()), null, -1, false);
        StartIpcServer();

        DispatcherUnhandledException += (_, ex) => { Log(ex.Exception); ex.Handled = true; };

        cfg = ConfigStore.Load();
        win = new StartWindow(cfg)
        {
            DefaultAnchor = KeyboardAnchor,
            OpenSettings = ShowSettings,
            ExitApp = Shutdown,
        };
        hwnd = new WindowInteropHelper(win).EnsureHandle();
        HwndSource.FromHwnd(hwnd)!.AddHook(WndProc);

        RegisterHotkey();

        hook = new WinKeyHook { Enabled = cfg.TakeOverWinKey };
        hook.WinTapped += () => Dispatcher.BeginInvoke(() => win.Toggle());
        hook.Install();

        startHook = new StartButtonHook { Enabled = cfg.TakeOverStartButton };
        // 点击哪块显示器上的开始按钮，就在那块显示器弹出
        startHook.StartClicked += btn => Dispatcher.BeginInvoke(() =>
            win.Toggle(new ShowAnchor(Monitors.FromHandle(Monitors.HandleFromRect(btn)), btn)));
        // 点击开始菜单以外的桌面或其他窗口时自动关闭（弥补 Topmost/前台锁导致 Deactivated 不触发的情况）
        startHook.GlobalMouseDown += OnGlobalMouseDown;
        startHook.Install();

        var live = new LiveTileService(cfg, () => win.IsVisible);
        win.Live = live;

        // 系统切换浅色 / 深色、主题色时刷新外观
        Microsoft.Win32.SystemEvents.UserPreferenceChanged += (_, ev) =>
        {
            if (ev.Category is Microsoft.Win32.UserPreferenceCategory.General or Microsoft.Win32.UserPreferenceCategory.Color)
                Dispatcher.BeginInvoke(() => win?.ApplyAppearance());
        };

        CreateTray();
        StartUpdateTimer();

        if (!string.IsNullOrWhiteSpace(pinPath)) win.PinFromExternal(pinPath);
        else if (e.Args.Contains("--settings")) ShowSettings();
        else if (!e.Args.Contains("--background")) win.ShowStart();
        else win.ScheduleIdleTrim();

        _ = Task.Run(LogonTask.Sync);
    }

    /// <summary>从命令行参数中解析 --pin &lt;路径&gt;，并修正 Windows 对根目录 \"C:\\\" 的转义</summary>
    static string? TryGetPinPath(string[] args)
    {
        for (int i = 0; i < args.Length - 1; i++)
        {
            if (string.Equals(args[i], "--pin", StringComparison.OrdinalIgnoreCase))
            {
                string raw = args[i + 1].Trim();
                // Windows 命令行中 "%1" 遇到根目录如 C:\ 会变成 "C:\""，被解析成 C:"
                if (raw.EndsWith('"'))
                    raw = raw.Length == 3 && raw[1] == ':' ? raw[..2] + "\\" : raw.TrimEnd('"');
                return string.IsNullOrWhiteSpace(raw) ? null : raw;
            }
        }
        return null;
    }

    /// <summary>将右键菜单传入的路径通过命名管道发送给已在运行的 TileStart 实例</summary>
    static void SendPinToRunningInstance(string path)
    {
        try
        {
            using var client = new NamedPipeClientStream(".", IpcPipeName, PipeDirection.Out, PipeOptions.CurrentUserOnly);
            client.Connect(2000);
            using var writer = new StreamWriter(client, new UTF8Encoding(false)) { AutoFlush = true };
            writer.WriteLine("PIN|" + path);
        }
        catch (Exception ex) { Log(ex); }
    }

    /// <summary>后台监听命名管道，接收来自外部（如资源管理器右键菜单）的固定请求</summary>
    void StartIpcServer()
    {
        ipcCts = new CancellationTokenSource();
        var ct = ipcCts.Token;
        _ = Task.Run(async () =>
        {
            while (!ct.IsCancellationRequested)
            {
                try
                {
                    await using var server = new NamedPipeServerStream(
                        IpcPipeName, PipeDirection.In, 1, PipeTransmissionMode.Byte,
                        PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                    await server.WaitForConnectionAsync(ct);
                    using var reader = new StreamReader(server, Encoding.UTF8);
                    string? line = await reader.ReadLineAsync(ct);
                    if (line != null && line.StartsWith("PIN|", StringComparison.Ordinal))
                    {
                        string path = line[4..];
                        if (!string.IsNullOrWhiteSpace(path))
                            _ = Dispatcher.BeginInvoke(() => win?.PinFromExternal(path));
                    }
                }
                catch (OperationCanceledException) { break; }
                catch (Exception ex)
                {
                    Log(ex);
                    try { await Task.Delay(300, ct); } catch (OperationCanceledException) { break; }
                }
            }
        }, ct);
    }

    /// <summary>全局鼠标按下时判断是否点在开始菜单窗口（及本进程菜单/弹窗）外部，若是则自动关闭。
    /// 在鼠标钩子线程上调用：只做只读判断，关闭操作切回 UI 线程</summary>
    void OnGlobalMouseDown(int x, int y)
    {
        if (win == null || !win.CanAutoDismiss || hwnd == IntPtr.Zero) return;
        // 1. 点在开始菜单主窗口矩形内：忽略
        if (Native.GetWindowRect(hwnd, out var r) && x >= r.l && x < r.r && y >= r.t && y < r.b) return;
        // 2. 点在本进程的其他窗口内（如右键 ContextMenu、子菜单、设置窗口、弹窗）：忽略
        var hit = Native.WindowFromPoint(new Native.POINT { x = x, y = y });
        if (hit != IntPtr.Zero)
        {
            Native.GetWindowThreadProcessId(hit, out uint pid);
            if (pid == Environment.ProcessId) return;
        }
        // 3. 点在桌面或其他程序窗口上：切回 UI 线程关闭开始菜单
        Dispatcher.BeginInvoke(() => win?.DismissByOutsideClick());
    }

    /// <summary>Win 键 / 热键 / 托盘：按设置选择鼠标所在显示器或主显示器，并带上该显示器的开始按钮位置</summary>
    ShowAnchor KeyboardAnchor()
    {
        var mon = cfg.WinKeyMonitor == "Primary" ? Monitors.Primary() : Monitors.AtCursor();
        return new ShowAnchor(mon, startHook?.ButtonOnMonitor(mon.Handle));
    }

    void ShowSettings()
    {
        if (settings != null)
        {
            if (settings.WindowState == WindowState.Minimized) settings.WindowState = WindowState.Normal;
            settings.Activate();
            return;
        }
        settings = new SettingsWindow(cfg, updater, InstallUpdate, ApplySettings, () => hotkeyOk, on =>
        {
            if (win == null) return;
            win.KeepOpen = on;
            if (on)
            {
                // 在设置窗口所在的显示器上预览
                var h = new WindowInteropHelper(settings!).Handle;
                var mon = Monitors.FromHandle(Monitors.HandleFromRect(WindowRect(h)));
                win.ShowStart(new ShowAnchor(mon, startHook?.ButtonOnMonitor(mon.Handle)));
            }
            else win.HideStart();
        });
        settings.Closed += (_, _) => settings = null;
        settings.Show();
        settings.Activate();
    }

    void ShowAbout()
    {
        ShowSettings();
        settings?.ScrollToAbout();
    }

    /// <summary>启动一分钟后检查一次更新，之后每天一次；便携版不自动检查</summary>
    void StartUpdateTimer()
    {
        if (!AppInfo.IsInstalled) return;
        updateTimer = new() { Interval = TimeSpan.FromMinutes(1) };
        updateTimer.Tick += async (_, _) =>
        {
            if (updateTimer.Interval < TimeSpan.FromDays(1))
            {
                updateTimer.Interval = TimeSpan.FromDays(1);
                if (!updater.IsBusy) Updater.CleanUp();
            }
            if (!cfg.AutoCheckUpdate || updater.IsBusy) return;
            await updater.CheckAsync(silent: true);
            if (updater.State == UpdateState.Available) NotifyUpdate();
        };
        updateTimer.Start();
    }

    /// <summary>托盘通知有新版本，同一版本只提醒一次</summary>
    void NotifyUpdate()
    {
        string version = updater.Latest!.Version.ToString();
        if (tray is not { Visible: true } || cfg.NotifiedUpdate == version) return;
        cfg.NotifiedUpdate = version;
        ConfigStore.Save(cfg);
        tray.ShowBalloonTip(10000, $"TileStart {version} 可以更新了", "点击查看，确认后再安装", WinForms.ToolTipIcon.Info);
    }

    void InstallUpdate() => _ = updater.InstallAsync(
        beforeInstall: () =>
        {
            // 安装程序会直接结束本进程，先保存配置并移除托盘图标，避免残留
            ConfigStore.Save(cfg);
            if (tray != null) tray.Visible = false;
        },
        notInstalled: () => { if (tray != null) tray.Visible = cfg.ShowTrayIcon; });

    string? registeredHotkey;
    bool hotkeyOk;

    /// <summary>注册（或重新注册）全局快捷键；返回是否成功</summary>
    void RegisterHotkey()
    {
        if (registeredHotkey == cfg.Hotkey) return;
        Native.UnregisterHotKey(hwnd, HotkeyId);
        registeredHotkey = cfg.Hotkey;
        hotkeyOk = HotkeyText.TryParse(cfg.Hotkey, out var mods, out var vk)
                   && Native.RegisterHotKey(hwnd, HotkeyId, mods | Native.MOD_NOREPEAT, vk);
        if (!hotkeyOk && !string.IsNullOrWhiteSpace(cfg.Hotkey))
            Log(new Exception($"快捷键 {cfg.Hotkey} 注册失败（可能已被其他程序占用）"));
    }

    void ApplySettings()
    {
        RegisterHotkey();
        if (tray != null) tray.Visible = cfg.ShowTrayIcon;
        if (hook != null) hook.Enabled = cfg.TakeOverWinKey;
        if (startHook != null) startHook.Enabled = cfg.TakeOverStartButton;
        win?.ApplyAppearance();
        win?.Relayout();
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool GetWindowRect(IntPtr h, out RECT r);
    struct RECT { public int l, t, r, b; }

    static Rect32 WindowRect(IntPtr h)
    {
        GetWindowRect(h, out var r);
        return new Rect32(r.l, r.t, r.r, r.b);
    }

    IntPtr WndProc(IntPtr h, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        if (msg == Native.WM_HOTKEY && wParam.ToInt32() == HotkeyId)
        {
            win?.Toggle();
            handled = true;
        }
        return IntPtr.Zero;
    }

    void CreateTray()
    {
        tray = new WinForms.NotifyIcon
        {
            Icon = LoadTrayIcon(),
            Text = "TileStart - 单击 Win 键 / 开始按钮，或 Ctrl+Alt+Space",
            Visible = cfg.ShowTrayIcon,
        };
        tray.MouseClick += (_, ev) =>
        {
            if (ev.Button == WinForms.MouseButtons.Left) win?.ShowStart();
        };
        tray.BalloonTipClicked += (_, _) => ShowAbout();
        // 右键：与开始屏幕同款的 WPF 菜单（Win11 圆角 + 图标，跟随主题）
        tray.MouseUp += (_, ev) =>
        {
            if (ev.Button == WinForms.MouseButtons.Right) ShowTrayMenu();
        };
    }

    System.Windows.Controls.ContextMenu? trayMenu;

    void ShowTrayMenu()
    {
        if (trayMenu is { IsOpen: true }) { trayMenu.IsOpen = false; return; }
        var menu = new System.Windows.Controls.ContextMenu { Placement = System.Windows.Controls.Primitives.PlacementMode.MousePoint };
        menu.Items.Add(StartWindow.MI("打开开始屏幕", () => win?.ShowStart(), glyph: "\uECA5"));
        menu.Items.Add(new System.Windows.Controls.Separator());
        menu.Items.Add(StartWindow.MI("设置…", ShowSettings, glyph: "\uE713"));
        menu.Items.Add(StartWindow.MI("刷新应用列表", () => _ = win?.RefreshAppsAsync(), glyph: "\uE72C"));
        menu.Items.Add(StartWindow.MI("打开配置文件夹", () =>
        {
            Directory.CreateDirectory(ConfigStore.Dir);
            Launcher.Launch(ConfigStore.Dir);
        }, glyph: "\uE838"));
        menu.Items.Add(StartWindow.MI(updater.Latest is { } u ? $"更新到 {u.Version}…" : "关于与更新…", ShowAbout,
            glyph: updater.Latest != null ? "\uE896" : "\uE946"));
        menu.Items.Add(new System.Windows.Controls.Separator());
        menu.Items.Add(StartWindow.MI("退出", Shutdown, glyph: "\uE7E8"));
        win?.ThemeMenu(menu);
        // 菜单浮层必须成为前台窗口，否则点别处时不会自动关闭
        menu.Opened += (_, _) =>
        {
            if (System.Windows.PresentationSource.FromVisual(menu) is HwndSource src)
                Native.ForceForeground(src.Handle);
        };
        menu.Closed += (_, _) => { if (trayMenu == menu) trayMenu = null; };
        trayMenu = menu;
        menu.IsOpen = true;
    }

    static bool SafeAutoStart()
    {
        try { return AutoStart.IsEnabled; } catch { return false; }
    }

    /// <summary>与窗口 / exe 同一个 app.ico，按系统小图标尺寸取最合适的一帧</summary>
    static Drawing.Icon LoadTrayIcon()
    {
        using var stream = GetResourceStream(new Uri("pack://application:,,,/app.ico")).Stream;
        return new Drawing.Icon(stream, WinForms.SystemInformation.SmallIconSize);
    }

    protected override void OnExit(ExitEventArgs e)
    {
        hook?.Dispose();
        startHook?.Dispose();
        if (hwnd != IntPtr.Zero) Native.UnregisterHotKey(hwnd, HotkeyId);
        if (tray != null) { tray.Visible = false; tray.Dispose(); }
        if (win != null) ConfigStore.Save(cfg);
        ipcCts?.Cancel();
        ipcCts?.Dispose();
        showEvent?.Dispose();
        mutex?.Dispose();
        base.OnExit(e);
    }

    public static void Log(Exception ex)
    {
        try
        {
            Directory.CreateDirectory(ConfigStore.Dir);
            File.AppendAllText(Path.Combine(ConfigStore.Dir, "error.log"), $"[{DateTime.Now:yyyy-MM-dd HH:mm:ss}] {ex}\n\n");
        }
        catch { }
    }
}
