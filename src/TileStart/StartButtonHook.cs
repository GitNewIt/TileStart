using System.Runtime.InteropServices;
using System.Windows.Automation;

namespace TileStart;

/// <summary>
/// 拦截任务栏"开始"按钮的点击，改为打开磁贴开始屏幕；按住 Shift 点击时放行，打开系统原始开始菜单。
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

    [DllImport("user32.dll", SetLastError = true)]
    static extern IntPtr SetWindowsHookEx(int idHook, Native.LowLevelKeyboardProc lpfn, IntPtr hMod, uint dwThreadId);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vKey);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string? title);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);

    IntPtr hook;
    Native.LowLevelKeyboardProc? proc;
    volatile Rect32[] buttons = [];
    bool swallowUp;
    volatile bool disposed;
    Thread? locator;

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
        proc = Callback;
        hook = SetWindowsHookEx(WH_MOUSE_LL, proc, Native.GetModuleHandle(null), 0);
        if (hook == IntPtr.Zero) App.Log(new Exception("鼠标钩子安装失败：" + Marshal.GetLastWin32Error()));

        locator = new Thread(LocateLoop) { IsBackground = true, Name = "StartButtonLocator" };
        locator.SetApartmentState(ApartmentState.MTA);
        locator.Start();
    }

    IntPtr Callback(int nCode, IntPtr wParam, IntPtr lParam)
    {
        if (nCode >= 0)
        {
            int msg = (int)wParam;
            if (msg == WM_LBUTTONDOWN)
            {
                var m = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
                if ((m.flags & LLMHF_INJECTED) == 0)
                {
                    if (Enabled && HitStart(m.pt.x, m.pt.y) is { } hit
                        && (GetAsyncKeyState(VK_SHIFT) & 0x8000) == 0)
                    {
                        swallowUp = true;
                        StartClicked?.Invoke(hit);
                        return 1;
                    }
                    GlobalMouseDown?.Invoke(m.pt.x, m.pt.y);
                }
            }
            else if (msg == WM_LBUTTONUP && swallowUp)
            {
                swallowUp = false;
                return 1;
            }
            else if (msg is WM_RBUTTONDOWN or WM_MBUTTONDOWN)
            {
                var m = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
                if ((m.flags & LLMHF_INJECTED) == 0)
                    GlobalMouseDown?.Invoke(m.pt.x, m.pt.y);
            }
        }
        return Native.CallNextHookEx(hook, nCode, wParam, lParam);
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
        int round = 0;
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
                    // 每 30 轮（约 30 秒）重新查找一次元素，平时只读取缓存元素的位置
                    if (!cache.TryGetValue(tray, out var el) || round % 30 == 0)
                    {
                        el = FindStartButton(tray)!;
                        if (el == null) { cache.Remove(tray); continue; }
                        cache[tray] = el;
                    }
                    Rect32? r = null;
                    try
                    {
                        var b = el.Current.BoundingRectangle;
                        if (!b.IsEmpty && b.Width > 0) r = new Rect32((int)b.Left, (int)b.Top, (int)b.Right, (int)b.Bottom);
                    }
                    catch { cache.Remove(tray); }
                    if (r != null) found.Add(r.Value);
                }
                foreach (var dead in cache.Keys.Where(k => !alive.Contains(k)).ToList()) cache.Remove(dead);
                buttons = found.ToArray();
            }
            catch (Exception ex) { App.Log(ex); }

            round++;
            Thread.Sleep(1000);
        }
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
        if (hook != IntPtr.Zero) Native.UnhookWindowsHookEx(hook);
        hook = IntPtr.Zero;
    }
}
