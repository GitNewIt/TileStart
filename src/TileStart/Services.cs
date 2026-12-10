using System.Collections.Concurrent;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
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
    public static bool Launch(string? target, string? args = null, bool admin = false)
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
                psi.WorkingDirectory = File.Exists(target) ? Path.GetDirectoryName(target) ?? "" : "";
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

/// <summary>在专用 STA 线程上通过 IShellItemImageFactory 取高清图标（支持 exe / lnk / 文件夹 / UWP 应用）</summary>
public static class IconLoader
{
    static readonly BlockingCollection<(string path, int size, Action<ImageSource?> cb)> queue = new();
    static readonly ConcurrentDictionary<string, ImageSource?> cache = new(StringComparer.OrdinalIgnoreCase);

    static IconLoader()
    {
        var t = new Thread(Worker) { IsBackground = true, Name = "IconLoader" };
        t.SetApartmentState(ApartmentState.STA);
        t.Start();
    }

    public static void Request(string? path, int size, Action<ImageSource?> callback)
    {
        if (string.IsNullOrWhiteSpace(path)) { callback(null); return; }
        if (cache.TryGetValue(path + "|" + size, out var img)) { callback(img); return; }
        queue.Add((path, size, callback));
    }

    static void Worker()
    {
        foreach (var (path, size, cb) in queue.GetConsumingEnumerable())
        {
            string key = path + "|" + size;
            if (!cache.TryGetValue(key, out var img))
            {
                try { img = Load(path, size); } catch { img = null; }
                cache[key] = img;
            }
            Application.Current?.Dispatcher.BeginInvoke(() => cb(img));
        }
    }

    static ImageSource? Load(string path, int size)
    {
        var iid = typeof(Native.IShellItemImageFactory).GUID;
        if (Native.SHCreateItemFromParsingName(path, IntPtr.Zero, ref iid, out var factory) != 0 || factory == null)
            return null;
        try
        {
            int hr = factory.GetImage(new Native.SIZE { cx = size, cy = size },
                Native.SIIGBF_BIGGERSIZEOK | Native.SIIGBF_ICONONLY, out IntPtr hbmp);
            if (hr != 0 || hbmp == IntPtr.Zero) return null;
            try { return FromHBitmap(hbmp); }
            finally { Native.DeleteObject(hbmp); }
        }
        finally { Marshal.ReleaseComObject(factory); }
    }

    static BitmapSource? FromHBitmap(IntPtr hbmp)
    {
        var ds = new Native.DIBSECTION();
        int n = Native.GetObject(hbmp, Marshal.SizeOf<Native.DIBSECTION>(), ref ds);
        if (n > 0 && ds.dsBm.bmBits != IntPtr.Zero && ds.dsBm.bmBitsPixel == 32)
        {
            int w = ds.dsBm.bmWidth, h = ds.dsBm.bmHeight, stride = ds.dsBm.bmWidthBytes;
            var buf = new byte[stride * h];
            Marshal.Copy(ds.dsBm.bmBits, buf, 0, buf.Length);
            if (ds.dsBmih.biHeight > 0) // bottom-up，需要翻转
            {
                var flipped = new byte[buf.Length];
                for (int y = 0; y < h; y++)
                    Buffer.BlockCopy(buf, y * stride, flipped, (h - 1 - y) * stride, stride);
                buf = flipped;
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
        timer.Tick += (_, _) => { if (isVisible()) Update(); };
        SampleCpu();
    }

    public void Start() { Update(); timer.Start(); }

    public void Update()
    {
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
/// Win+E、Win+D 等组合键不受影响。
/// </summary>
public sealed class WinKeyHook : IDisposable
{
    IntPtr hook;
    Native.LowLevelKeyboardProc? proc;
    bool winDown, otherPressed;

    public bool Enabled { get; set; } = true;
    public event Action? WinTapped;

    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vKey);

    public void Install()
    {
        proc = Callback;
        hook = Native.SetWindowsHookEx(Native.WH_KEYBOARD_LL, proc, Native.GetModuleHandle(null), 0);
        if (hook == IntPtr.Zero) App.Log(new Exception("SetWindowsHookEx 失败：" + Marshal.GetLastWin32Error()));
    }

    IntPtr Callback(int nCode, IntPtr wParam, IntPtr lParam)
    {
        if (nCode >= 0)
        {
            var k = Marshal.PtrToStructure<Native.KBDLLHOOKSTRUCT>(lParam);
            if ((k.flags & Native.LLKHF_INJECTED) == 0)
            {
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
                        // 按住 Shift 单击 Win：放行，打开系统原始开始菜单
                        bool shift = (GetAsyncKeyState(0x10) & 0x8000) != 0;
                        if (tap && Enabled && !shift)
                        {
                            // 吞掉真实的 Win 抬起，改为注入：掩码键按下/抬起 + Win 抬起。
                            // 系统看到 "Win 期间按过别的键"，于是不会弹出自带开始菜单。
                            var inputs = new[]
                            {
                                Native.Key(Native.VK_MASK, false),
                                Native.Key(Native.VK_MASK, true),
                                Native.Key((ushort)k.vkCode, true, true),
                            };
                            Native.SendInput((uint)inputs.Length, inputs, Marshal.SizeOf<Native.INPUT>());
                            WinTapped?.Invoke();
                            return 1;
                        }
                    }
                }
                else if (down && winDown)
                {
                    otherPressed = true;
                }
            }
        }
        return Native.CallNextHookEx(hook, nCode, wParam, lParam);
    }

    public void Dispose()
    {
        if (hook != IntPtr.Zero) Native.UnhookWindowsHookEx(hook);
        hook = IntPtr.Zero;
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
            if (value) k.SetValue(Name, $"\"{Environment.ProcessPath}\" --background");
            else k.DeleteValue(Name, false);
        }
    }
}
