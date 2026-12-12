using System.Collections.Concurrent;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;

namespace TileStart;

public static class ThemeHelper
{
    public static Color AccentColor { get; } = Color.FromRgb(0x00, 0x78, 0xD7);
    public static SolidColorBrush AccentBrush { get; }

    static ThemeHelper()
    {
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\DWM");
            if (k?.GetValue("AccentColor") is int v)
            {
                uint u = unchecked((uint)v); // AABBGGRR
                AccentColor = Color.FromRgb((byte)(u & 0xFF), (byte)((u >> 8) & 0xFF), (byte)((u >> 16) & 0xFF));
            }
        }
        catch { }
        AccentBrush = new SolidColorBrush(AccentColor);
        AccentBrush.Freeze();
        DefaultTileBrush = AccentBrush;
    }

    static readonly Dictionary<string, Brush> cache = new();

    /// <summary>磁贴默认背景（设置中心可改，默认系统主题色）</summary>
    public static Brush DefaultTileBrush { get; set; }

    // ---- 磁贴配色（由 StartWindow.ApplyAppearance 按设置更新） ----
    /// <summary>Solid / Translucent / Transparent，见 AppConfig.TileStyle</summary>
    public static string TileMode { get; set; } = "Translucent";
    /// <summary>未单独设置颜色的磁贴使用的颜色（设置中心"磁贴默认颜色"），null = 主题色 / 中性玻璃</summary>
    public static string? DefaultTileHex { get; set; }
    public static Brush NeutralTileBrush { get; set; } = Brushes.Transparent;
    public static Brush NeutralTileText { get; set; } = Brushes.White;

    static readonly Dictionary<string, Brush> tintCache = new();

    public static Brush TileBackground(string? hex)
    {
        if (TileMode == "Solid") return BrushFromHex(hex);
        var effective = EffectiveTileHex(hex);
        if (ParseColor(effective) is not { } c) return NeutralTileBrush;
        if (c.A == 255) c.A = 0x99; // 纯色 → 60% 半透明着色；用户自带透明度的颜色保持原样
        var key = c.ToString();
        if (!tintCache.TryGetValue(key, out var b))
        {
            b = new SolidColorBrush(c);
            b.Freeze();
            tintCache[key] = b;
        }
        return b;
    }

    public static Brush TileForeground(string? hex) =>
        TileMode != "Solid" && ParseColor(EffectiveTileHex(hex)) == null ? NeutralTileText : Brushes.White;

    /// <summary>透明模式下不使用"磁贴默认颜色"，只有单独设了颜色的磁贴才着色</summary>
    static string? EffectiveTileHex(string? hex) =>
        !string.IsNullOrWhiteSpace(hex) ? hex : TileMode == "Transparent" ? null : DefaultTileHex;

    public static Color? ParseColor(string? hex)
    {
        try { return string.IsNullOrWhiteSpace(hex) ? null : (Color)ColorConverter.ConvertFromString(hex.Trim()); }
        catch { return null; }
    }

    public static Brush BrushFromHex(string? hex)
    {
        if (string.IsNullOrWhiteSpace(hex)) return DefaultTileBrush;
        if (cache.TryGetValue(hex, out var b)) return b;
        try
        {
            var brush = new SolidColorBrush((Color)ColorConverter.ConvertFromString(hex));
            brush.Freeze();
            return cache[hex] = brush;
        }
        catch { return AccentBrush; }
    }

    /// <summary>任务栏是否居中（Win11 默认居中）</summary>
    public static bool IsTaskbarCentered()
    {
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
            return k?.GetValue("TaskbarAl") is not int v || v != 0;
        }
        catch { return true; }
    }
}

public static class Launcher
{
    public static bool Launch(string? target, string? args = null, bool admin = false, string? workingDirectory = null)
    {
        if (string.IsNullOrWhiteSpace(target)) return false;
        try
        {
            var psi = new ProcessStartInfo { UseShellExecute = true };
            if (target.StartsWith("shell:", StringComparison.OrdinalIgnoreCase))
            {
                psi.FileName = "explorer.exe";
                psi.Arguments = target;
            }
            else
            {
                psi.FileName = target;
                psi.Arguments = args ?? "";
                psi.WorkingDirectory = !string.IsNullOrWhiteSpace(workingDirectory)
                    ? Environment.ExpandEnvironmentVariables(workingDirectory)
                    : File.Exists(target) ? Path.GetDirectoryName(target) ?? "" : "";
            }
            if (admin) psi.Verb = "runas";
            Process.Start(psi);
            return true;
        }
        catch (System.ComponentModel.Win32Exception ex) when (ex.NativeErrorCode == 1223)
        {
            return false; // 用户取消了 UAC
        }
        catch (Exception ex)
        {
            App.Log(ex);
            MessageBox.Show($"无法打开：{target}\n\n{ex.Message}", "TileStart", MessageBoxButton.OK, MessageBoxImage.Warning);
            return false;
        }
    }

    public static void OpenLocation(string? path)
    {
        if (string.IsNullOrEmpty(path)) return;
        if (File.Exists(path) || Directory.Exists(path))
            Process.Start(new ProcessStartInfo("explorer.exe", $"/select,\"{path}\"") { UseShellExecute = true });
    }

    public static bool IsFileSystemPath(string? p) => !string.IsNullOrEmpty(p) && (File.Exists(p) || Directory.Exists(p));
}

/// <summary>在专用 STA 线程上优先提取原始图标资源，文件夹和 UWP 等项目通过 Shell 加载</summary>
public static class IconLoader
{
    readonly record struct Req(string Path, int Size, bool Persistent, int Gen, Action<ImageSource?> Callback);

    static readonly BlockingCollection<Req> queue = new();
    /// <summary>磁贴图标常驻缓存（数量少，保持秒开）</summary>
    static readonly ConcurrentDictionary<string, ImageSource?> persistentCache = new(StringComparer.OrdinalIgnoreCase);
    /// <summary>应用列表图标临时缓存（窗口隐藏闲置后可释放）</summary>
    static readonly ConcurrentDictionary<string, ImageSource?> transientCache = new(StringComparer.OrdinalIgnoreCase);
    static volatile int transientGen;

    static IconLoader()
    {
        var t = new Thread(Worker) { IsBackground = true, Name = "IconLoader" };
        t.SetApartmentState(ApartmentState.STA);
        t.Start();
    }

    public static void Request(string? path, int size, Action<ImageSource?> callback, bool persistent = true)
    {
        if (string.IsNullOrWhiteSpace(path)) { callback(null); return; }
        string key = path + "|" + size;
        var cache = persistent ? persistentCache : transientCache;
        if (cache.TryGetValue(key, out var img)) { callback(img); return; }
        queue.Add(new Req(path, size, persistent, persistent ? 0 : transientGen, callback));
    }

    /// <summary>释放应用列表的临时图标缓存，并使队列中未处理的旧列表图标请求失效</summary>
    public static void ClearTransientCache()
    {
        Interlocked.Increment(ref transientGen);
        transientCache.Clear();
    }

    /// <summary>释放磁贴图标缓存（切换布局后图标尺寸不同，旧尺寸不再需要）</summary>
    public static void ClearPersistentCache() => persistentCache.Clear();

    static void Worker()
    {
        foreach (var req in queue.GetConsumingEnumerable())
        {
            if (!req.Persistent && req.Gen != transientGen) continue;
            string key = req.Path + "|" + req.Size;
            var cache = req.Persistent ? persistentCache : transientCache;
            if (!cache.TryGetValue(key, out var img))
            {
                try { img = Load(req.Path, req.Size); } catch { img = null; }
                // 若加载期间已被清空，则不再写回临时缓存
                // 刚登录时 Shell 可能尚未就绪，磁贴图标取不到时不缓存，下次显示再重试
                if (req.Persistent ? img != null : req.Gen == transientGen)
                    cache[key] = img;
            }
            if (!req.Persistent && req.Gen != transientGen) continue;
            Application.Current?.Dispatcher.BeginInvoke(() =>
            {
                if (req.Persistent || req.Gen == transientGen)
                    req.Callback(img);
            });
        }
    }

    static ImageSource? Load(string path, int size)
    {
        // Shell 的大尺寸位图可能给低分辨率图标附加矩形边框。
        // 先读取快捷方式指定的图标或目标程序资源，直接取得 HICON，保留其透明背景。
        var resource = LoadResourceIcon(path, size);
        if (resource != null) return resource;

        var iid = typeof(Native.IShellItemImageFactory).GUID;
        if (Native.SHCreateItemFromParsingName(path, IntPtr.Zero, ref iid, out Native.IShellItemImageFactory factory) != 0 || factory == null)
            return null;
        try { return GetImage(factory, size); }
        finally { Marshal.ReleaseComObject(factory); }
    }

    /// <summary>提取文件或快捷方式的原始资源，无法获取时交由 Shell 的图标处理器加载</summary>
    static ImageSource? LoadResourceIcon(string path, int size)
    {
        if (!File.Exists(path)) return null;
        try
        {
            if (Path.GetExtension(path).Equals(".lnk", StringComparison.OrdinalIgnoreCase))
            {
                var shortcutIcon = LoadShortcutIcon(path, size);
                if (shortcutIcon != null) return shortcutIcon;
            }
            else if (IsIconResource(path))
            {
                var fileIcon = ExtractResourceIcon(path, 0, size);
                if (fileIcon != null) return fileIcon;
            }

            // “此电脑”等快捷方式的目标是 Shell 命名空间，GetPath 没有文件路径。
            // 由 Shell 定位实际图标资源，也支持使用专用图标处理器的其他文件类型。
            var info = new Native.SHFILEINFO();
            const uint SHGFI_ICONLOCATION = 0x1000;
            if (Native.SHGetFileInfo(path, 0, ref info, (uint)Marshal.SizeOf<Native.SHFILEINFO>(), SHGFI_ICONLOCATION) != IntPtr.Zero
                && !string.IsNullOrWhiteSpace(info.szDisplayName))
                return ExtractResourceIcon(info.szDisplayName, info.iIcon, size);
        }
        catch (COMException) { }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        catch (ArgumentException) { }
        return null;
    }

    /// <summary>优先使用快捷方式自定义图标，未设置时读取目标程序的默认图标</summary>
    static ImageSource? LoadShortcutIcon(string path, int size)
    {
        var shellLinkType = Type.GetTypeFromCLSID(new Guid("00021401-0000-0000-C000-000000000046"), throwOnError: true)!;
        object shellLink = Activator.CreateInstance(shellLinkType)!;
        try
        {
            ((IPersistFile)shellLink).Load(path, 0);
            var link = (Native.IShellLinkW)shellLink;
            var buffer = new StringBuilder(32768);
            if (link.GetIconLocation(buffer, buffer.Capacity, out int index) == 0 && buffer.Length > 0)
            {
                string iconPath = ResolveIconPath(buffer.ToString(), path);
                var customIcon = ExtractResourceIcon(iconPath, index, size);
                if (customIcon != null) return customIcon;
            }

            buffer.Clear();
            const uint SLGP_RAWPATH = 0x4;
            if (link.GetPath(buffer, buffer.Capacity, IntPtr.Zero, SLGP_RAWPATH) != 0 || buffer.Length == 0)
                return null;
            string target = ResolveIconPath(buffer.ToString(), path);
            return IsIconResource(target) ? ExtractResourceIcon(target, 0, size) : null;
        }
        finally { Marshal.ReleaseComObject(shellLink); }
    }

    /// <summary>展开环境变量，并按快捷方式所在目录解析相对图标路径</summary>
    static string ResolveIconPath(string resourcePath, string shortcutPath)
    {
        string expanded = Environment.ExpandEnvironmentVariables(resourcePath.Trim().Trim('"'));
        return Path.IsPathFullyQualified(expanded)
            ? expanded
            : Path.GetFullPath(expanded, Path.GetDirectoryName(shortcutPath)!);
    }

    static bool IsIconResource(string path) => Path.GetExtension(path).ToLowerInvariant() is
        ".exe" or ".dll" or ".ico" or ".icl" or ".cpl" or ".scr";

    /// <summary>按指定尺寸提取原生 HICON，并在复制到 WPF 后释放所有原生句柄</summary>
    static BitmapSource? ExtractResourceIcon(string path, int index, int size)
    {
        path = Environment.ExpandEnvironmentVariables(path);
        if (!File.Exists(path)) return null;
        // LOWORD 指定大图标尺寸，HIWORD 为小图标尺寸。这里只使用大图标。
        int result = Native.SHDefExtractIcon(path, index, 0, out IntPtr largeIcon, out IntPtr smallIcon, (uint)size);
        try
        {
            if (result != 0 || largeIcon == IntPtr.Zero) return null;
            var image = Imaging.CreateBitmapSourceFromHIcon(largeIcon, Int32Rect.Empty, BitmapSizeOptions.FromEmptyOptions());
            image.Freeze();
            return image;
        }
        finally
        {
            if (largeIcon != IntPtr.Zero) Native.DestroyIcon(largeIcon);
            if (smallIcon != IntPtr.Zero && smallIcon != largeIcon) Native.DestroyIcon(smallIcon);
        }
    }

    static ImageSource? GetImage(Native.IShellItemImageFactory factory, int size)
    {
        // 使用 SIIGBF_RESIZETOFIT 精确按请求尺寸返回，避免 SIIGBF_BIGGERSIZEOK 拉回 256x256 巨型位图
        int hr = factory.GetImage(new Native.SIZE { cx = size, cy = size },
            Native.SIIGBF_RESIZETOFIT | Native.SIIGBF_ICONONLY, out IntPtr hbmp);
        if (hr != 0 || hbmp == IntPtr.Zero) return null;
        try { return FromHBitmap(hbmp); }
        finally { Native.DeleteObject(hbmp); }
    }

    static BitmapSource? FromHBitmap(IntPtr hbmp)
    {
        var ds = new Native.DIBSECTION();
        int n = Native.GetObject(hbmp, Marshal.SizeOf<Native.DIBSECTION>(), ref ds);
        if (n > 0 && ds.dsBm.bmBits != IntPtr.Zero && ds.dsBm.bmBitsPixel == 32)
        {
            int w = ds.dsBm.bmWidth, h = ds.dsBm.bmHeight, stride = ds.dsBm.bmWidthBytes;
            var buf = new byte[stride * h];
            if (ds.dsBmih.biHeight > 0) // bottom-up：直接按行倒序拷入目标数组，省去二次分配
            {
                for (int y = 0; y < h; y++)
                    Marshal.Copy(IntPtr.Add(ds.dsBm.bmBits, y * stride), buf, (h - 1 - y) * stride, stride);
            }
            else
            {
                Marshal.Copy(ds.dsBm.bmBits, buf, 0, buf.Length);
            }
            // Shell 返回的位图有时是预乘 alpha、有时是直通 alpha。直通 alpha 误按预乘处理时，
            // 半透明边缘像素会被提亮，图标周围出现一圈白边。预乘数据中颜色分量不可能大于 alpha，据此判断。
            bool straight = false;
            for (int i = 0; i + 3 < buf.Length && !straight; i += 4)
            {
                byte a = buf[i + 3];
                if (buf[i] > a || buf[i + 1] > a || buf[i + 2] > a) straight = true;
            }
            var bs = BitmapSource.Create(w, h, 96, 96, straight ? PixelFormats.Bgra32 : PixelFormats.Pbgra32, null, buf, stride);
            bs.Freeze();
            return bs;
        }
        var src = Imaging.CreateBitmapSourceFromHBitmap(hbmp, IntPtr.Zero, Int32Rect.Empty, BitmapSizeOptions.FromEmptyOptions());
        src.Freeze();
        return src;
    }
}

/// <summary>动态磁贴刷新：时钟 / 日历 / 系统监视 / 照片轮播</summary>
public sealed class LiveTileService
{
    readonly AppConfig cfg;
    readonly Func<bool> isVisible;
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(1) };
    readonly CultureInfo zh = new("zh-CN");
    readonly Random rnd = new();
    readonly Dictionary<string, List<string>> photoLists = new(StringComparer.OrdinalIgnoreCase);
    readonly HashSet<string> photoLoading = new(StringComparer.OrdinalIgnoreCase);
    long tick, lastIdle, lastKernel, lastUser;
    double cpu;

    public LiveTileService(AppConfig cfg, Func<bool> isVisible)
    {
        this.cfg = cfg;
        this.isVisible = isVisible;
        timer.Tick += (_, _) =>
        {
            if (!isVisible() || !HasActiveLiveTiles()) { timer.Stop(); return; }
            Update();
        };
        SampleCpu();
    }

    bool HasActiveLiveTiles()
    {
        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles)
                if (t.Kind != TileKind.App && t.LiveEnabled) return true;
        return false;
    }

    /// <summary>仅当存在启用的动态磁贴且窗口可见时才启动定时器，减少无谓唤醒</summary>
    public void Start()
    {
        if (!HasActiveLiveTiles()) { timer.Stop(); return; }
        Update();
        if (isVisible()) timer.Start();
    }

    /// <summary>窗口隐藏时停止定时器，避免每秒唤醒 UI 线程</summary>
    public void Stop() => timer.Stop();

    public void Update()
    {
        if (!HasActiveLiveTiles()) return;
        tick++;
        var now = DateTime.Now;
        if (tick % 2 == 1) cpu = SampleCpu();
        var mem = new Native.MEMORYSTATUSEX { dwLength = (uint)Marshal.SizeOf<Native.MEMORYSTATUSEX>() };
        Native.GlobalMemoryStatusEx(ref mem);

        foreach (var g in cfg.Groups)
            foreach (var t in g.Tiles)
            {
                if (!t.LiveEnabled) continue; // 已关闭动态磁贴
                switch (t.Kind)
                {
                    case TileKind.Clock:
                        t.Live1 = now.ToString("HH:mm");
                        t.Live2 = now.ToString("M月d日 dddd", zh);
                        break;
                    case TileKind.Calendar:
                        t.Live1 = now.ToString("dddd", zh);
                        t.Live2 = now.Day.ToString();
                        t.Live3 = now.ToString("yyyy年M月", zh);
                        break;
                    case TileKind.System:
                        t.LiveValue1 = cpu;
                        t.LiveValue2 = mem.dwMemoryLoad;
                        t.Live1 = $"{cpu:0}%";
                        t.Live2 = $"{mem.dwMemoryLoad}%";
                        t.Live3 = $"{(mem.ullTotalPhys - mem.ullAvailPhys) / 1073741824.0:0.0} / {mem.ullTotalPhys / 1073741824.0:0.0} GB";
                        break;
                    case TileKind.Photos:
                        // 每 8 秒换一张，不同磁贴错开
                        if (t.LiveImage == null || (tick + (uint)t.Id.GetHashCode() % 8) % 8 == 0) NextPhoto(t);
                        break;
                }
            }
    }

    double SampleCpu()
    {
        Native.GetSystemTimes(out long idle, out long kernel, out long user);
        long di = idle - lastIdle, dk = kernel - lastKernel, du = user - lastUser;
        lastIdle = idle; lastKernel = kernel; lastUser = user;
        long total = dk + du;
        return total > 0 ? Math.Clamp((1.0 - (double)di / total) * 100, 0, 100) : 0;
    }

    void NextPhoto(Tile t)
    {
        string folder = string.IsNullOrWhiteSpace(t.Target)
            ? Environment.GetFolderPath(Environment.SpecialFolder.MyPictures) : t.Target;
        if (!photoLists.TryGetValue(folder, out var files))
        {
            if (photoLoading.Add(folder))
                Task.Run(() =>
                {
                    var exts = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { ".jpg", ".jpeg", ".png", ".bmp", ".gif", ".webp" };
                    var found = new List<string>();
                    try
                    {
                        found = Directory.EnumerateFiles(folder, "*",
                                new EnumerationOptions { RecurseSubdirectories = true, IgnoreInaccessible = true, MaxRecursionDepth = 4 })
                            .Where(f => exts.Contains(Path.GetExtension(f)))
                            .Take(500).ToList();
                    }
                    catch { }
                    Application.Current.Dispatcher.BeginInvoke(() =>
                    {
                        photoLists[folder] = found;
                        photoLoading.Remove(folder);
                        if (found.Count > 0) NextPhoto(t);
                    });
                });
            return;
        }
        if (files.Count == 0) return;
        string file = files[rnd.Next(files.Count)];
        Task.Run(() =>
        {
            try
            {
                var bi = new BitmapImage();
                bi.BeginInit();
                bi.CacheOption = BitmapCacheOption.OnLoad;
                bi.CreateOptions = BitmapCreateOptions.IgnoreColorProfile;
                bi.DecodePixelWidth = 440;
                bi.UriSource = new Uri(file);
                bi.EndInit();
                bi.Freeze();
                Application.Current.Dispatcher.BeginInvoke(() => t.LiveImage = bi);
            }
            catch { }
        });
    }

    public void ResetPhotos(Tile t)
    {
        t.LiveImage = null;
        if (!string.IsNullOrEmpty(t.Target)) photoLists.Remove(t.Target);
        NextPhoto(t);
    }
}

/// <summary>
/// 低级键盘钩子：单击 Win 键（期间没有按其它键）时打开磁贴开始屏幕，并阻止系统开始菜单弹出。
/// Win+E、Win+D 等组合键不受影响。钩子运行在专用线程上（见 LowLevelHook），WinTapped 也在该线程触发。
/// </summary>
public sealed class WinKeyHook : IDisposable
{
    static readonly IntPtr SelfInjectTag = new(0x5453_4B48); // "TSKH"：仅过滤本程序自身 SendInput，兼容远程桌面注入的 Win 键
    LowLevelHook? hook;
    bool winDown, otherPressed;

    public bool Enabled { get; set; } = true;
    public event Action? WinTapped;

    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vKey);

    public void Install() => hook = new LowLevelHook(Native.WH_KEYBOARD_LL, OnKey, "WinKeyHook");

    /// <summary>返回 true 表示吞掉这次按键</summary>
    bool OnKey(IntPtr wParam, IntPtr lParam)
    {
        var k = Marshal.PtrToStructure<Native.KBDLLHOOKSTRUCT>(lParam);
        if (k.dwExtraInfo == SelfInjectTag) return false;

        int msg = (int)wParam;
        bool down = msg is Native.WM_KEYDOWN or Native.WM_SYSKEYDOWN;
        bool up = msg is Native.WM_KEYUP or Native.WM_SYSKEYUP;
        bool isWin = k.vkCode is Native.VK_LWIN or Native.VK_RWIN;

        if (isWin)
        {
            if (down && !winDown) { winDown = true; otherPressed = false; }
            else if (up)
            {
                bool tap = winDown && !otherPressed;
                winDown = false;
                // 按住 Shift 单击 Win：放行，打开系统原始开始菜单；
                // 系统开始菜单已经开着时也放行，让系统照常把它关掉，避免两个开始菜单叠在一起
                bool shift = (GetAsyncKeyState(0x10) & 0x8000) != 0;
                if (tap && Enabled && !shift && !SystemStartMenu.IsOpen())
                {
                    // 吞掉真实的 Win 抬起，改为注入：掩码键按下/抬起 + Win 抬起。
                    // 系统看到 "Win 期间按过别的键"，于是不会弹出自带开始菜单。
                    var inputs = new[]
                    {
                        Native.Key(Native.VK_MASK, false, extraInfo: SelfInjectTag),
                        Native.Key(Native.VK_MASK, true, extraInfo: SelfInjectTag),
                        Native.Key((ushort)k.vkCode, true, true, extraInfo: SelfInjectTag),
                    };
                    Native.SendInput((uint)inputs.Length, inputs, Marshal.SizeOf<Native.INPUT>());
                    WinTapped?.Invoke();
                    return true;
                }
            }
        }
        else if (down && winDown)
        {
            otherPressed = true;
        }
        return false;
    }

    public void Dispose()
    {
        hook?.Dispose();
        hook = null;
    }
}

/// <summary>快捷键文本 "Ctrl+Alt+Z" 与 RegisterHotKey 参数互转</summary>
public static class HotkeyText
{
    public static bool TryParse(string? text, out uint mods, out uint vk)
    {
        mods = 0; vk = 0;
        if (string.IsNullOrWhiteSpace(text)) return false;
        var parts = text.Split('+', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
        foreach (var p in parts[..^1])
        {
            switch (p.ToLowerInvariant())
            {
                case "ctrl": case "control": mods |= Native.MOD_CONTROL; break;
                case "alt": mods |= Native.MOD_ALT; break;
                case "shift": mods |= 0x4; break;
                case "win": mods |= 0x8; break;
                default: return false;
            }
        }
        if (!Enum.TryParse<System.Windows.Input.Key>(parts[^1], true, out var key)) return false;
        vk = (uint)System.Windows.Input.KeyInterop.VirtualKeyFromKey(key);
        return vk != 0;
    }

    public static string Format(System.Windows.Input.ModifierKeys m, System.Windows.Input.Key key)
    {
        var parts = new List<string>();
        if (m.HasFlag(System.Windows.Input.ModifierKeys.Control)) parts.Add("Ctrl");
        if (m.HasFlag(System.Windows.Input.ModifierKeys.Alt)) parts.Add("Alt");
        if (m.HasFlag(System.Windows.Input.ModifierKeys.Shift)) parts.Add("Shift");
        if (m.HasFlag(System.Windows.Input.ModifierKeys.Windows)) parts.Add("Win");
        parts.Add(key.ToString());
        return string.Join("+", parts);
    }
}

public static class AutoStart
{
    const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    const string Name = "TileStart";

    public static bool IsEnabled
    {
        get
        {
            using var k = Registry.CurrentUser.OpenSubKey(RunKey);
            return k?.GetValue(Name) != null;
        }
        set
        {
            using var k = Registry.CurrentUser.CreateSubKey(RunKey);
            if (value) k.SetValue(Name, Command);
            else k.DeleteValue(Name, false);
            _ = Task.Run(LogonTask.Sync);
        }
    }

    static string Command => $"\"{Environment.ProcessPath}\" --background";

    /// <summary>启动项存在，且没有在任务管理器 / 系统设置的"启动应用"里被禁用</summary>
    public static bool IsActive
    {
        get
        {
            if (!IsEnabled) return false;
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
            // 首字节为奇数表示已禁用
            return k?.GetValue(Name) is not byte[] { Length: > 0 } state || (state[0] & 1) == 0;
        }
    }

    /// <summary>启动项指向当前这份程序（避免开发版 / 便携版改动安装版的计划任务）</summary>
    public static bool IsOwnedByThisExe
    {
        get
        {
            using var k = Registry.CurrentUser.OpenSubKey(RunKey);
            return string.Equals(k?.GetValue(Name) as string, Command, StringComparison.OrdinalIgnoreCase);
        }
    }
}

/// <summary>
/// 登录时立即启动的计划任务。资源管理器要等桌面初始化完成后才逐个执行 Run 启动项，开机时可能晚一两分钟，
/// 期间 Win 键和开始按钮仍是系统原版；计划任务由任务计划服务在登录时直接触发，不必排队。
/// Run 启动项保留：它是"开机自动启动"开关的唯一依据，也在计划任务创建失败时兜底。
/// </summary>
public static class LogonTask
{
    public const string StartArg = "--logon";
    public const string RemoveArg = "--remove-logon-task";

    static readonly object gate = new();

    static string Sid => System.Security.Principal.WindowsIdentity.GetCurrent().User!.Value;
    /// <summary>任务名全机共用，带上 SID 以区分用户</summary>
    static string TaskName => "TileStart-" + Sid;

    /// <summary>让计划任务与"开机自动启动"的状态一致；会启动 schtasks，请在后台线程调用</summary>
    public static void Sync()
    {
        try
        {
            lock (gate)
            {
                var (code, xml) = Run("/Query", "/TN", TaskName, "/XML");
                bool exists = code == 0;
                if (!AutoStart.IsActive)
                {
                    if (exists) Run("/Delete", "/TN", TaskName, "/F");
                    return;
                }
                if (!AutoStart.IsOwnedByThisExe) return;
                string exe = System.Security.SecurityElement.Escape(Environment.ProcessPath!);
                if (exists && xml.Contains(exe, StringComparison.OrdinalIgnoreCase)) return;
                Create(exe);
            }
        }
        catch (Exception ex) { App.Log(ex); }
    }

    public static void Remove()
    {
        try { lock (gate) Run("/Delete", "/TN", TaskName, "/F"); }
        catch (Exception ex) { App.Log(ex); }
    }

    static void Create(string escapedExe)
    {
        // 优先级默认为 7（低于正常，且会被由本程序启动的应用继承），这里改为 5（正常）；
        // 默认的"仅接通电源时运行"和"运行 3 天后终止"也要关掉
        string xml = $"""
            <?xml version="1.0" encoding="UTF-16"?>
            <Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
              <RegistrationInfo><Description>登录时立即启动 TileStart</Description></RegistrationInfo>
              <Triggers><LogonTrigger><UserId>{Sid}</UserId></LogonTrigger></Triggers>
              <Principals>
                <Principal id="Author">
                  <UserId>{Sid}</UserId>
                  <LogonType>InteractiveToken</LogonType>
                  <RunLevel>LeastPrivilege</RunLevel>
                </Principal>
              </Principals>
              <Settings>
                <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
                <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
                <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
                <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
                <Priority>5</Priority>
              </Settings>
              <Actions Context="Author">
                <Exec><Command>{escapedExe}</Command><Arguments>--background {StartArg}</Arguments></Exec>
              </Actions>
            </Task>
            """;
        string file = Path.GetTempFileName();
        try
        {
            File.WriteAllText(file, xml, System.Text.Encoding.Unicode);
            var (code, output) = Run("/Create", "/TN", TaskName, "/XML", file, "/F");
            if (code != 0) App.Log(new Exception($"创建登录计划任务失败（{code}）：{output}"));
        }
        finally { File.Delete(file); }
    }

    static (int Code, string Output) Run(params string[] args)
    {
        // schtasks 按系统代码页输出，路径含中文时须用同样的编码读取
        System.Text.Encoding.RegisterProvider(System.Text.CodePagesEncodingProvider.Instance);
        var encoding = System.Text.Encoding.GetEncoding(CultureInfo.InstalledUICulture.TextInfo.OEMCodePage);
        var psi = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "schtasks.exe"))
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = encoding,
            StandardErrorEncoding = encoding,
        };
        foreach (var a in args) psi.ArgumentList.Add(a);
        using var p = Process.Start(psi)!;
        var error = p.StandardError.ReadToEndAsync();
        string output = p.StandardOutput.ReadToEnd();
        p.WaitForExit();
        return (p.ExitCode, output + error.Result);
    }
}

/// <summary>
/// 管理当前用户（HKCU）下的资源管理器右键菜单「固定到 TileStart 开始屏幕」，无需管理员权限。
/// 关联类型：可执行程序（.exe）、快捷方式（.lnk）和文件夹（Directory）。
/// </summary>
public static class ShellContextMenu
{
    const string MenuText = "固定到 TileStart 开始屏幕";
    const string VerbName = "TileStartPin";

    // HKCU\Software\Classes 下的三个目标壳层注册路径
    static readonly string[] SubKeys =
    [
        $@"Software\Classes\exefile\shell\{VerbName}",
        $@"Software\Classes\lnkfile\shell\{VerbName}",
        $@"Software\Classes\Directory\shell\{VerbName}",
    ];

    public static bool IsEnabled
    {
        get
        {
            foreach (var path in SubKeys)
            {
                using var k = Registry.CurrentUser.OpenSubKey(path + @"\command");
                if (k?.GetValue(null) is not string cmd || string.IsNullOrWhiteSpace(cmd))
                    return false;
            }
            return true;
        }
        set
        {
            if (value)
            {
                string? exe = Environment.ProcessPath;
                if (string.IsNullOrWhiteSpace(exe))
                    throw new InvalidOperationException("无法获取当前程序路径");

                string icon = $"\"{exe}\",0";
                string command = $"\"{exe}\" --pin \"%1\"";

                foreach (var path in SubKeys)
                {
                    using var k = Registry.CurrentUser.CreateSubKey(path);
                    k.SetValue(null, MenuText);
                    k.SetValue("Icon", icon);
                    using var cmdKey = k.CreateSubKey("command");
                    cmdKey.SetValue(null, command);
                }
            }
            else
            {
                foreach (var path in SubKeys)
                    Registry.CurrentUser.DeleteSubKeyTree(path, throwOnMissingSubKey: false);
            }
        }
    }
}
