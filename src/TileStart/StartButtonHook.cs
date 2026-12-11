using System.Runtime.InteropServices;
using System.Windows.Automation;
using Microsoft.Win32;

namespace TileStart;

/// <summary>
/// 拦截任务栏"开始"按钮的点击，改为打开磁贴开始屏幕；按住 Shift 点击时放行，打开系统原始开始菜单。
/// 系统开始菜单已经打开时同样放行，让任务栏照常把它关掉（否则两个开始菜单会叠在一起）。
/// Win11 任务栏是 XAML 绘制的，开始按钮没有独立 HWND，因此在后台线程用 UI Automation 找到它的屏幕矩形并缓存，
/// 钩子回调里只做矩形命中判断，保证不拖慢鼠标。
/// </summary>
public sealed class StartButtonHook : IDisposable
{
    const int WH_MOUSE_LL = 14;
    const int WM_LBUTTONDOWN = 0x0201, WM_LBUTTONUP = 0x0202, WM_RBUTTONDOWN = 0x0204, WM_MBUTTONDOWN = 0x0207;
    const uint LLMHF_INJECTED = 0x1;
    const int VK_SHIFT = 0x10;

    [StructLayout(LayoutKind.Sequential)]
    struct POINT { public int x, y; }

    [StructLayout(LayoutKind.Sequential)]
    struct MSLLHOOKSTRUCT
    {
        public POINT pt;
        public uint mouseData, flags, time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct RECT { public int left, top, right, bottom; }

    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vKey);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string? title);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);

    LowLevelHook? hook;
    volatile Rect32[] buttons = [];
    bool swallowUp;
    volatile bool disposed;
    Thread? locator;
    readonly ManualResetEventSlim wake = new(false);

    public bool Enabled { get; set; } = true;
    /// <summary>参数：被点击的开始按钮矩形（物理像素），用来确定在哪块显示器弹出</summary>
    public event Action<Rect32>? StartClicked;
    /// <summary>全局鼠标按下（非开始按钮拦截时触发，参数为屏幕物理像素坐标）</summary>
    public event Action<int, int>? GlobalMouseDown;

    /// <summary>指定显示器上任务栏开始按钮的位置</summary>
    public Rect32? ButtonOnMonitor(IntPtr hmon)
    {
        foreach (var r in buttons)
            if (Monitors.HandleFromRect(r) == hmon) return r;
        return null;
    }

    public void Install()
    {
        // 钩子放在专用线程，回调不受 UI 线程忙碌影响（见 LowLevelHook）；StartClicked / GlobalMouseDown 也在该线程触发
        hook = new LowLevelHook(WH_MOUSE_LL, OnMouse, "StartButtonHook");
        SystemEvents.DisplaySettingsChanged += OnDisplaySettingsChanged;

        locator = new Thread(LocateLoop) { IsBackground = true, Name = "StartButtonLocator" };
        locator.SetApartmentState(ApartmentState.MTA);
        locator.Start();
    }

    void OnDisplaySettingsChanged(object? sender, EventArgs e) => wake.Set();

    /// <summary>返回 true 表示吞掉这次鼠标输入</summary>
    bool OnMouse(IntPtr wParam, IntPtr lParam)
    {
        int msg = (int)wParam;
        if (msg == WM_LBUTTONDOWN)
        {
            var m = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
            if ((m.flags & LLMHF_INJECTED) != 0) return false;
            if (Enabled && HitStart(m.pt.x, m.pt.y) is { } hit
                && (GetAsyncKeyState(VK_SHIFT) & 0x8000) == 0
                && !SystemStartMenu.IsOpen())
            {
                swallowUp = true;
                StartClicked?.Invoke(hit);
                return true;
            }
            GlobalMouseDown?.Invoke(m.pt.x, m.pt.y);
        }
        else if (msg == WM_LBUTTONUP && swallowUp)
        {
            swallowUp = false;
            return true;
        }
        else if (msg is WM_RBUTTONDOWN or WM_MBUTTONDOWN)
        {
            var m = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
            if ((m.flags & LLMHF_INJECTED) == 0)
                GlobalMouseDown?.Invoke(m.pt.x, m.pt.y);
        }
        return false;
    }

    Rect32? HitStart(int x, int y)
    {
        foreach (var r in buttons) if (r.Contains(x, y)) return r;
        return null;
    }

    // ---------------- 开始按钮定位 ----------------

    void LocateLoop()
    {
        var cache = new Dictionary<IntPtr, AutomationElement>();
        long fastUntil = Environment.TickCount64 + 120_000;
        while (!disposed)
        {
            try
            {
                var found = new List<Rect32>();
                var alive = new HashSet<IntPtr>();
                foreach (var tray in TaskbarWindows())
                {
                    alive.Add(tray);
                    if (!IsWindowVisible(tray)) continue;
                    // 优先复用已缓存的 UIA 元素，仅在缺失或失效时才重新遍历任务栏树，减少跨进程 COM 代理开销
                    if (!cache.TryGetValue(tray, out var el))
                    {
                        el = FindStartButton(tray)!;
                        if (el == null) continue;
                        cache[tray] = el;
                    }
                    Rect32? r = TryReadBounds(el);
                    if (r == null)
                    {
                        cache.Remove(tray);
                        el = FindStartButton(tray)!;
                        if (el != null)
                        {
                            cache[tray] = el;
                            r = TryReadBounds(el);
                        }
                    }
                    if (r != null) found.Add(r.Value);
                }
                foreach (var dead in cache.Keys.Where(k => !alive.Contains(k)).ToList()) cache.Remove(dead);
                if (!SameRects(buttons, found)) buttons = found.ToArray();
            }
            catch (Exception ex) { App.Log(ex); }

            // 常规 3 秒检查一次即可；刚登录、任务栏还没出现时加快重试（限启动后 2 分钟内）；分辨率变化或 Dispose 时通过 wake 立即唤醒
            wake.Wait(buttons.Length == 0 && Environment.TickCount64 < fastUntil ? 500 : 3000);
            wake.Reset();
        }
    }

    static Rect32? TryReadBounds(AutomationElement el)
    {
        try
        {
            var b = el.Current.BoundingRectangle;
            if (!b.IsEmpty && b.Width > 0 && b.Height > 0)
                return new Rect32((int)b.Left, (int)b.Top, (int)b.Right, (int)b.Bottom);
        }
        catch { }
        return null;
    }

    static bool SameRects(Rect32[] oldArr, List<Rect32> next)
    {
        if (oldArr.Length != next.Count) return false;
        for (int i = 0; i < oldArr.Length; i++)
            if (!oldArr[i].Equals(next[i])) return false;
        return true;
    }

    static IEnumerable<IntPtr> TaskbarWindows()
    {
        var main = FindWindowEx(IntPtr.Zero, IntPtr.Zero, "Shell_TrayWnd", null);
        if (main != IntPtr.Zero) yield return main;
        IntPtr prev = IntPtr.Zero;
        while ((prev = FindWindowEx(IntPtr.Zero, prev, "Shell_SecondaryTrayWnd", null)) != IntPtr.Zero)
            yield return prev;
    }

    static AutomationElement? FindStartButton(IntPtr tray)
    {
        try
        {
            var root = AutomationElement.FromHandle(tray);
            return root.FindFirst(TreeScope.Descendants,
                new PropertyCondition(AutomationElement.AutomationIdProperty, "StartButton"));
        }
        catch { return null; }
    }

    public void Dispose()
    {
        disposed = true;
        SystemEvents.DisplaySettingsChanged -= OnDisplaySettingsChanged;
        wake.Set();
        hook?.Dispose();
        hook = null;
        // 不释放 wake：定位线程可能正要调用 Reset，释放后会抛异常导致退出时崩溃
    }
}
