using System.IO;
using System.Runtime.InteropServices;

namespace TileStart;

/// <summary>
/// 在专用线程上安装低级键盘 / 鼠标钩子（WH_KEYBOARD_LL / WH_MOUSE_LL）。
/// 低级钩子的回调由安装它的线程的消息循环执行：若挂在 WPF UI 线程上，界面一忙（弹出动画、保存配置、
/// 与系统开始菜单抢前台等）回调就会超过 LowLevelHooksTimeout，而 Windows 7 起系统会因此悄悄摘掉钩子、不做任何通知，
/// 表现为点击开始按钮突然不再被接管。所以钩子独占一个只跑消息循环的线程，并定期重新挂一次，
/// 即便系统极度卡顿时被摘掉也能自动恢复。
/// </summary>
internal sealed class LowLevelHook : IDisposable
{
    const uint WM_TIMER = 0x0113, WM_QUIT = 0x0012, PM_NOREMOVE = 0;
    /// <summary>定期重新挂钩的间隔（毫秒）</summary>
    const uint RefreshMs = 10_000;

    [StructLayout(LayoutKind.Sequential)]
    struct MSG
    {
        public IntPtr hwnd;
        public uint message;
        public IntPtr wParam, lParam;
        public uint time;
        public int x, y;
    }

    [DllImport("user32.dll")] static extern int GetMessage(out MSG msg, IntPtr hwnd, uint min, uint max);
    [DllImport("user32.dll")] static extern bool PeekMessage(out MSG msg, IntPtr hwnd, uint min, uint max, uint remove);
    [DllImport("user32.dll")] static extern bool TranslateMessage(ref MSG msg);
    [DllImport("user32.dll")] static extern IntPtr DispatchMessage(ref MSG msg);
    [DllImport("user32.dll")] static extern UIntPtr SetTimer(IntPtr hwnd, UIntPtr id, uint ms, IntPtr proc);
    [DllImport("user32.dll")] static extern bool KillTimer(IntPtr hwnd, UIntPtr id);
    [DllImport("user32.dll")] static extern bool PostThreadMessage(uint threadId, uint msg, IntPtr w, IntPtr l);

    readonly int idHook;
    readonly string name;
    readonly Func<IntPtr, IntPtr, bool> handler;
    readonly Native.LowLevelKeyboardProc proc; // 必须持有委托引用，否则被 GC 回收后系统回调会崩溃
    IntPtr hook;
    uint threadId;
    bool failLogged;

    /// <param name="handler">在钩子线程上调用，参数为 wParam / lParam；返回 true 表示吞掉这次输入</param>
    public LowLevelHook(int idHook, Func<IntPtr, IntPtr, bool> handler, string name)
    {
        this.idHook = idHook;
        this.handler = handler;
        this.name = name;
        proc = Callback;
        using var ready = new ManualResetEventSlim();
        var t = new Thread(() => Run(ready)) { IsBackground = true, Name = name, Priority = ThreadPriority.AboveNormal };
        t.Start();
        ready.Wait();
    }

    void Run(ManualResetEventSlim ready)
    {
        threadId = Native.GetCurrentThreadId();
        PeekMessage(out _, IntPtr.Zero, 0, 0, PM_NOREMOVE); // 先建好消息队列，Dispose 时才能 PostThreadMessage
        Hook();
        ready.Set();

        var timer = SetTimer(IntPtr.Zero, UIntPtr.Zero, RefreshMs, IntPtr.Zero);
        while (GetMessage(out var msg, IntPtr.Zero, 0, 0) > 0)
        {
            if (msg.message == WM_TIMER && msg.hwnd == IntPtr.Zero) Hook();
            else
            {
                TranslateMessage(ref msg);
                DispatchMessage(ref msg);
            }
        }
        KillTimer(IntPtr.Zero, timer);
        if (hook != IntPtr.Zero) Native.UnhookWindowsHookEx(hook);
        hook = IntPtr.Zero;
    }

    /// <summary>先挂上新钩子再摘掉旧的，中间没有空档；旧钩子若已被系统摘掉，Unhook 失败也无妨</summary>
    void Hook()
    {
        var h = Native.SetWindowsHookEx(idHook, proc, Native.GetModuleHandle(null), 0);
        if (h == IntPtr.Zero)
        {
            if (!failLogged) App.Log(new Exception($"{name} 钩子安装失败：{Marshal.GetLastWin32Error()}"));
            failLogged = true;
            return;
        }
        if (hook != IntPtr.Zero) Native.UnhookWindowsHookEx(hook);
        hook = h;
    }

    IntPtr Callback(int nCode, IntPtr wParam, IntPtr lParam)
    {
        if (nCode >= 0)
        {
            try
            {
                if (handler(wParam, lParam)) return 1;
            }
            catch (Exception ex) { App.Log(ex); }
        }
        return Native.CallNextHookEx(hook, nCode, wParam, lParam);
    }

    public void Dispose()
    {
        if (threadId != 0) PostThreadMessage(threadId, WM_QUIT, IntPtr.Zero, IntPtr.Zero);
        threadId = 0;
    }
}

/// <summary>
/// 判断系统自带的开始菜单当前是否打开。
/// Win11 开始菜单是 StartMenuExperienceHost.exe 的一个 CoreWindow（标题随系统语言变化），平时一直存在，只是被 DWM 隐身（cloak），
/// 打开时才取消隐身。注意打开时前台窗口其实是 SearchHost.exe 的搜索框，所以不能靠前台窗口来判断。
/// </summary>
internal static class SystemStartMenu
{
    const int DWMWA_CLOAKED = 14;
    const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string? title);
    [DllImport("user32.dll")] static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out int value, int size);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern bool QueryFullProcessImageName(IntPtr process, int flags, char[] name, ref int size);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);

    static readonly object gate = new();
    static IntPtr cachedHwnd;
    static uint cachedPid;

    /// <summary>可在任意线程调用；只在点击开始按钮 / 单击 Win 键时调用，开销可以忽略</summary>
    public static bool IsOpen()
    {
        var h = StartWindow();
        return h != IntPtr.Zero && IsWindowVisible(h)
            && DwmGetWindowAttribute(h, DWMWA_CLOAKED, out int cloaked, sizeof(int)) == 0 && cloaked == 0;
    }

    /// <summary>开始菜单的 CoreWindow；资源管理器 / 开始菜单进程重启后句柄会变，失效时重新查找</summary>
    static IntPtr StartWindow()
    {
        lock (gate)
        {
            if (cachedHwnd != IntPtr.Zero && IsWindow(cachedHwnd)
                && Native.GetWindowThreadProcessId(cachedHwnd, out uint pid) != 0 && pid == cachedPid)
                return cachedHwnd;

            cachedHwnd = IntPtr.Zero;
            cachedPid = 0;
            IntPtr h = IntPtr.Zero;
            while ((h = FindWindowEx(IntPtr.Zero, h, "Windows.UI.Core.CoreWindow", null)) != IntPtr.Zero)
            {
                Native.GetWindowThreadProcessId(h, out uint p);
                if (string.Equals(ProcessFileName(p), "StartMenuExperienceHost.exe", StringComparison.OrdinalIgnoreCase))
                {
                    cachedHwnd = h;
                    cachedPid = p;
                    break;
                }
            }
            return cachedHwnd;
        }
    }

    static string? ProcessFileName(uint pid)
    {
        if (pid == 0) return null;
        var proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if (proc == IntPtr.Zero) return null;
        try
        {
            var buf = new char[1024];
            int size = buf.Length;
            return QueryFullProcessImageName(proc, 0, buf, ref size)
                ? Path.GetFileName(new string(buf, 0, size))
                : null;
        }
        finally { CloseHandle(proc); }
    }
}
