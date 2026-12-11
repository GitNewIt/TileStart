using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows;
using System.Windows.Media;

namespace TileStart;

public enum AppNodeKind { Header, Folder, App }

/// <summary>"所有应用"列表中的一行：字母标题 / 文件夹 / 应用</summary>
public class AppNode : ObservableObject
{
    ImageSource? icon;
    bool isExpanded;

    public AppNodeKind Kind { get; init; }
    public required string Name { get; init; }
    /// <summary>应用：.lnk 路径或 shell:AppsFolder\AUMID</summary>
    public string? Target { get; init; }
    public List<AppNode> Children { get; } = new();
    public string Letter { get; set; } = "#";
    /// <summary>拼音首字母串，用于搜索，如 "WXKFZGJ"</summary>
    public string Initials { get; set; } = "";
    public bool InFolder { get; set; }

    public ImageSource? Icon { get => icon; set => Set(ref icon, value); }

    bool isPinned;
    /// <summary>已固定到开始屏幕（磁贴区已有指向同一目标的磁贴）</summary>
    public bool IsPinned { get => isPinned; set { if (Set(ref isPinned, value)) Raise(nameof(PinnedVisibility)); } }
    public System.Windows.Visibility PinnedVisibility => isPinned ? System.Windows.Visibility.Visible : System.Windows.Visibility.Collapsed;

    public bool IsExpanded
    {
        get => isExpanded;
        set { if (Set(ref isExpanded, value)) Raise(nameof(ChevronAngle)); }
    }

    bool indented;
    /// <summary>作为展开文件夹的子项显示时缩进</summary>
    public bool Indented
    {
        get => indented;
        set { if (Set(ref indented, value)) Raise(nameof(ItemMargin)); }
    }

    public double ChevronAngle => IsExpanded ? 180 : 0;
    public Thickness ItemMargin => Indented ? new Thickness(18, 0, 0, 0) : new Thickness(0);
}

public class AppNodeTemplateSelector : System.Windows.Controls.DataTemplateSelector
{
    public DataTemplate? Header { get; set; }
    public DataTemplate? Folder { get; set; }
    public DataTemplate? App { get; set; }

    public override DataTemplate? SelectTemplate(object item, DependencyObject container) =>
        (item as AppNode)?.Kind switch
        {
            AppNodeKind.Header => Header,
            AppNodeKind.Folder => Folder,
            _ => App,
        };
}

public static class AppCatalog
{
    static readonly string[] Junk = ["卸载", "uninstall", "uninst", "readme", "帮助", "help", "website", "官方网站"];
    static readonly string[] SkipFolders = ["Startup", "启动"];
    static readonly HashSet<string> Exts = new(StringComparer.OrdinalIgnoreCase) { ".lnk", ".url", ".appref-ms", ".exe" };

    public static readonly StringComparer NameComparer = StringComparer.Create(new CultureInfo("zh-CN"), true);

    /// <summary>扫描结果：顶层节点（文件夹 + 应用，已排序），以及全部应用（用于搜索）</summary>
    public sealed record Result(List<AppNode> Roots, List<AppNode> AllApps);

    public static Task<Result> ScanAsync()
    {
        var tcs = new TaskCompletionSource<Result>();
        var t = new Thread(() =>
        {
            try { tcs.SetResult(Scan()); }
            catch (Exception ex) { tcs.SetException(ex); }
        }) { IsBackground = true, Name = "AppCatalog" };
        t.SetApartmentState(ApartmentState.STA);
        t.Start();
        return tcs.Task;
    }

    static Result Scan()
    {
        // 1) 开始菜单 Programs 目录（公共 + 当前用户），同名文件夹合并；更深的子目录摊平到一级文件夹里（与 Win10 一致）
        var folders = new Dictionary<string, AppNode>(StringComparer.OrdinalIgnoreCase); // key: 相对路径
        var roots = new List<AppNode>();
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);                 // 已收录的应用名

        foreach (var root in new[]
                 {
                     Environment.GetFolderPath(Environment.SpecialFolder.CommonPrograms),
                     Environment.GetFolderPath(Environment.SpecialFolder.Programs),
                 })
        {
            if (!Directory.Exists(root)) continue;

            foreach (var file in SafeFiles(root, false))
            {
                var app = MakeApp(file);
                if (app != null && seen.Add("/" + app.Name)) roots.Add(app);
            }

            foreach (var dir in SafeDirs(root))
            {
                var dirName = Path.GetFileName(dir);
                if (SkipFolders.Contains(dirName, StringComparer.OrdinalIgnoreCase)) continue;

                if (!folders.TryGetValue(dirName, out var folder))
                {
                    folder = new AppNode { Kind = AppNodeKind.Folder, Name = DisplayName(dir) ?? dirName, Target = dir };
                    folders[dirName] = folder;
                }
                foreach (var file in SafeFiles(dir, true))
                {
                    var app = MakeApp(file);
                    if (app == null || !seen.Add(folder.Name + "/" + app.Name)) continue;
                    app.InFolder = true;
                    folder.Children.Add(app);
                }
            }
        }

        foreach (var f in folders.Values.Where(f => f.Children.Count > 0))
        {
            f.Children.Sort((a, b) => NameComparer.Compare(a.Name, b.Name));
            roots.Add(f);
        }

        // 2) shell:AppsFolder 中开始菜单目录里没有的（商店 / UWP 应用等）
        // 使用原生 IShellItem + IEnumShellItems 枚举，避免 Shell.Application + dynamic 拉入 DLR / ieframe 并杜绝 COM 对象泄漏
        var known = new HashSet<string>(roots.Where(r => r.Kind == AppNodeKind.App).Select(r => r.Name)
            .Concat(folders.Values.SelectMany(f => f.Children).Select(c => c.Name)), StringComparer.OrdinalIgnoreCase);
        try
        {
            var shellItemIid = typeof(Native.IShellItem).GUID;
            if (Native.SHCreateItemFromParsingName("shell:AppsFolder", IntPtr.Zero, ref shellItemIid, out Native.IShellItem folderItem) == 0 && folderItem != null)
            {
                try
                {
                    var bhid = Native.BHID_EnumItems;
                    var enumIid = typeof(Native.IEnumShellItems).GUID;
                    if (folderItem.BindToHandler(IntPtr.Zero, ref bhid, ref enumIid, out var enumObj) == 0 && enumObj is Native.IEnumShellItems enumerator)
                    {
                        try
                        {
                            while (enumerator.Next(1, out var child, out uint fetched) == 0 && fetched == 1 && child != null)
                            {
                                try
                                {
                                    if (child.GetDisplayName(Native.SIGDN_NORMALDISPLAY, out var name) != 0
                                        || child.GetDisplayName(Native.SIGDN_PARENTRELATIVEPARSING, out var path) != 0)
                                        continue;
                                    if (string.IsNullOrWhiteSpace(name) || string.IsNullOrWhiteSpace(path) || IsJunk(name)) continue;
                                    // 桌面程序的 Path 是文件路径（已由上面的目录覆盖），只补充 AUMID 形式的应用
                                    if (path.Contains(":\\") || path.StartsWith("{")) continue;
                                    if (!known.Add(name)) continue;
                                    roots.Add(new AppNode { Kind = AppNodeKind.App, Name = name, Target = @"shell:AppsFolder\" + path });
                                }
                                finally
                                {
                                    Marshal.ReleaseComObject(child);
                                }
                            }
                        }
                        finally
                        {
                            Marshal.ReleaseComObject(enumerator);
                        }
                    }
                }
                finally
                {
                    Marshal.ReleaseComObject(folderItem);
                }
            }
        }
        catch (Exception ex) { App.Log(ex); }

        // 3) 字母、拼音首字母、排序
        var all = new List<AppNode>();
        foreach (var n in roots)
        {
            n.Letter = Pinyin.GroupLetter(n.Name);
            n.Initials = Pinyin.Initials(n.Name);
            foreach (var c in n.Children) { c.Letter = n.Letter; c.Initials = Pinyin.Initials(c.Name); all.Add(c); }
            if (n.Kind == AppNodeKind.App) all.Add(n);
        }
        roots.Sort((a, b) =>
        {
            int c = LetterOrder(a.Letter).CompareTo(LetterOrder(b.Letter));
            return c != 0 ? c : NameComparer.Compare(a.Name, b.Name);
        });
        all.Sort((a, b) => NameComparer.Compare(a.Name, b.Name));
        return new Result(roots, all);
    }

    /// <summary>是否为开始菜单 Programs 目录（公共或当前用户）下的文件</summary>
    public static bool IsInStartMenu(string? path) =>
        !string.IsNullOrEmpty(path) && File.Exists(path)
        && new[] { Environment.SpecialFolder.CommonPrograms, Environment.SpecialFolder.Programs }
            .Select(Environment.GetFolderPath)
            .Any(root => root.Length > 0 && path.StartsWith(root + "\\", StringComparison.OrdinalIgnoreCase));

    public static int LetterOrder(string letter) => letter == "#" ? 0 : letter[0] - 'A' + 1;

    static AppNode? MakeApp(string file)
    {
        if (!Exts.Contains(Path.GetExtension(file))) return null;
        var name = DisplayName(file) ?? Path.GetFileNameWithoutExtension(file);
        if (name.EndsWith(".lnk", StringComparison.OrdinalIgnoreCase)) name = name[..^4];
        if (IsJunk(name)) return null;
        return new AppNode { Kind = AppNodeKind.App, Name = name, Target = file };
    }

    static bool IsJunk(string name) => Junk.Any(j => name.Contains(j, StringComparison.OrdinalIgnoreCase));

    static IEnumerable<string> SafeFiles(string dir, bool recursive)
    {
        try
        {
            return Directory.EnumerateFiles(dir, "*", new EnumerationOptions
            {
                RecurseSubdirectories = recursive, IgnoreInaccessible = true, MaxRecursionDepth = 4,
                AttributesToSkip = FileAttributes.Hidden | FileAttributes.System,
            }).ToList();
        }
        catch { return []; }
    }

    static IEnumerable<string> SafeDirs(string dir)
    {
        try { return Directory.EnumerateDirectories(dir).ToList(); }
        catch { return []; }
    }

    // ---- 本地化显示名（desktop.ini 里的 LocalizedResourceName，例如 Accessories → Windows 附件） ----
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct SHFILEINFO
    {
        public IntPtr hIcon;
        public int iIcon;
        public uint dwAttributes;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string szDisplayName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 80)] public string szTypeName;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SHGetFileInfo(string path, uint attr, ref SHFILEINFO info, uint size, uint flags);

    static string? DisplayName(string path)
    {
        var info = new SHFILEINFO();
        if (SHGetFileInfo(path, 0, ref info, (uint)Marshal.SizeOf<SHFILEINFO>(), 0x200 /*SHGFI_DISPLAYNAME*/) == IntPtr.Zero)
            return null;
        return string.IsNullOrWhiteSpace(info.szDisplayName) ? null : info.szDisplayName;
    }
}

/// <summary>基于 GB2312 区位码的拼音首字母（覆盖一级常用汉字）</summary>
public static class Pinyin
{
    static readonly Encoding? Gbk;
    static readonly int[] Bounds = [1601, 1637, 1833, 2078, 2274, 2302, 2433, 2594, 2787, 3106, 3212, 3472, 3635, 3722, 3730, 3858, 4027, 4086, 4390, 4558, 4684, 4925, 5249, 5590];
    const string Letters = "ABCDEFGHJKLMNOPQRSTWXYZ";

    static Pinyin()
    {
        try
        {
            Encoding.RegisterProvider(CodePagesEncodingProvider.Instance);
            Gbk = Encoding.GetEncoding(936);
        }
        catch { }
    }

    public static char? Initial(char ch)
    {
        if (ch is >= 'a' and <= 'z') return char.ToUpperInvariant(ch);
        if (ch is >= 'A' and <= 'Z') return ch;
        if (ch is >= 'Ａ' and <= 'Ｚ') return (char)(ch - 'Ａ' + 'A');
        if (ch is >= 'ａ' and <= 'ｚ') return (char)(ch - 'ａ' + 'A');
        if (Gbk == null || ch < 0x4E00 || ch > 0x9FA5) return null;
        var b = Gbk.GetBytes(ch.ToString());
        if (b.Length != 2) return null;
        int code = (b[0] - 160) * 100 + (b[1] - 160);
        for (int i = 0; i < Letters.Length; i++)
            if (code >= Bounds[i] && code < Bounds[i + 1]) return Letters[i];
        return null;
    }

    /// <summary>分组字母：第一个字符的拼音 / 英文首字母，其它为 #</summary>
    public static string GroupLetter(string name)
    {
        foreach (var ch in name.TrimStart())
            return Initial(ch)?.ToString() ?? "#";
        return "#";
    }

    public static string Initials(string name)
    {
        var sb = new StringBuilder();
        bool wordStart = true;
        foreach (var ch in name)
        {
            if (ch >= 0x4E00 && ch <= 0x9FA5) { var i = Initial(ch); if (i != null) sb.Append(i); wordStart = true; }
            else if (char.IsLetterOrDigit(ch)) { if (wordStart) sb.Append(char.ToUpperInvariant(ch)); wordStart = false; }
            else wordStart = true;
        }
        return sb.ToString();
    }
}
