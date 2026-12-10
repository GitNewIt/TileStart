using System.Runtime.InteropServices;

namespace TileStart;

/// <summary>物理像素矩形（屏幕坐标）</summary>
public readonly record struct Rect32(int L, int T, int R, int B)
{
    public int W => R - L;
    public int H => B - T;
    public bool Contains(int x, int y) => x >= L && x < R && y >= T && y < B;
}

public enum TaskbarEdge { Bottom, Top, Left, Right }

public sealed record MonitorData(IntPtr Handle, Rect32 Bounds, Rect32 Work, double Scale, bool Primary)
{
    /// <summary>根据工作区相对显示器的缩进判断任务栏所在边（自动隐藏时默认底部）</summary>
    public TaskbarEdge Edge =>
        Work.B < Bounds.B ? TaskbarEdge.Bottom :
        Work.T > Bounds.T ? TaskbarEdge.Top :
        Work.L > Bounds.L ? TaskbarEdge.Left :
        Work.R < Bounds.R ? TaskbarEdge.Right : TaskbarEdge.Bottom;
}

/// <summary>开始屏幕弹出的锚点：目标显示器 + （若有）该显示器任务栏上的开始按钮</summary>
public sealed record ShowAnchor(MonitorData Monitor, Rect32? Button);

public static class Monitors
{
    [StructLayout(LayoutKind.Sequential)] struct POINT { public int x, y; }
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int l, t, r, b; }

    [StructLayout(LayoutKind.Sequential)]
    struct MONITORINFO
    {
        public int cbSize;
        public RECT rcMonitor, rcWork;
        public uint dwFlags;
    }

    const uint MONITOR_DEFAULTTOPRIMARY = 1, MONITOR_DEFAULTTONEAREST = 2;

    [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(POINT pt, uint flags);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromRect(ref RECT r, uint flags);
    [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr hmon, ref MONITORINFO mi);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT pt);
    [DllImport("shcore.dll")] static extern int GetDpiForMonitor(IntPtr hmon, int type, out uint dpiX, out uint dpiY);

    public static MonitorData FromHandle(IntPtr h)
    {
        var mi = new MONITORINFO { cbSize = Marshal.SizeOf<MONITORINFO>() };
        GetMonitorInfo(h, ref mi);
        double scale = 1;
        if (GetDpiForMonitor(h, 0 /*MDT_EFFECTIVE_DPI*/, out uint dx, out _) == 0 && dx > 0) scale = dx / 96.0;
        return new MonitorData(h,
            new Rect32(mi.rcMonitor.l, mi.rcMonitor.t, mi.rcMonitor.r, mi.rcMonitor.b),
            new Rect32(mi.rcWork.l, mi.rcWork.t, mi.rcWork.r, mi.rcWork.b),
            scale, (mi.dwFlags & 1) != 0);
    }

    public static MonitorData Primary() => FromHandle(MonitorFromPoint(new POINT(), MONITOR_DEFAULTTOPRIMARY));

    public static MonitorData AtCursor()
    {
        GetCursorPos(out var p);
        return FromHandle(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST));
    }

    public static IntPtr HandleFromRect(Rect32 r)
    {
        var rc = new RECT { l = r.L, t = r.T, r = r.R, b = r.B };
        return MonitorFromRect(ref rc, MONITOR_DEFAULTTONEAREST);
    }
}
