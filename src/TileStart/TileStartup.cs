using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;

namespace TileStart;

/// <summary>启动设置窗口中的三个字段，参数保持原样，允许清空。</summary>
public sealed record StartupSettings(string Target, string Arguments, string WorkingDirectory);

/// <summary>读取磁贴的实际启动设置，并将快捷方式修改保存为当前磁贴专用副本。</summary>
public static class TileStartup
{
    static object OpenShortcut(string path)
    {
        var type = Type.GetTypeFromCLSID(new Guid("00021401-0000-0000-C000-000000000046"), true)!;
        var instance = Activator.CreateInstance(type)!;
        try
        {
            ((IPersistFile)instance).Load(path, 0);
            return instance;
        }
        catch
        {
            Marshal.ReleaseComObject(instance);
            throw;
        }
    }

    static bool IsShortcut(string? path) =>
        string.Equals(Path.GetExtension(path), ".lnk", StringComparison.OrdinalIgnoreCase);

    public static StartupSettings Read(Tile tile)
    {
        var path = tile.LaunchTarget ?? "";
        if (!IsShortcut(path) || !File.Exists(path))
            return new(tile.Target ?? "", tile.Arguments ?? "", tile.WorkingDirectory ?? "");

        var instance = OpenShortcut(path);
        try
        {
            var link = (Native.IShellLinkW)instance;
            var buffer = new StringBuilder(32768);
            Marshal.ThrowExceptionForHR(link.GetPath(buffer, buffer.Capacity, IntPtr.Zero, 4));
            // Shell 命名空间快捷方式没有普通文件路径，显示快捷方式本身并保留其 PIDL。
            string target = buffer.Length > 0 ? buffer.ToString() : tile.Target ?? path;
            buffer.Clear();
            Marshal.ThrowExceptionForHR(link.GetArguments(buffer, buffer.Capacity));
            string arguments = buffer.ToString();
            buffer.Clear();
            Marshal.ThrowExceptionForHR(link.GetWorkingDirectory(buffer, buffer.Capacity));
            return new(target, string.IsNullOrEmpty(tile.Arguments) ? arguments : tile.Arguments, buffer.ToString());
        }
        finally { Marshal.ReleaseComObject(instance); }
    }

    /// <summary>先完成磁盘写入再更新磁贴，失败时保留原启动配置。原始快捷方式始终只读。</summary>
    public static void Apply(Tile tile, StartupSettings settings)
    {
        string target = settings.Target.Trim().Trim('"');
        if (string.IsNullOrWhiteSpace(target)) throw new ArgumentException("请输入程序路径。");
        string directory = settings.WorkingDirectory.Trim().Trim('"');
        if (directory.Length > 0 && !Directory.Exists(Environment.ExpandEnvironmentVariables(directory)))
            throw new ArgumentException("工作目录不存在，请选择有效的文件夹，或留空。");

        string path = tile.LaunchTarget ?? "";
        // 选取新的快捷方式时以新文件为模板，继续保留图标、运行方式和 Shell 特殊目标。
        bool isProtocol = Uri.TryCreate(target, UriKind.Absolute, out var uri) && !uri.IsFile;
        string? template = isProtocol ? null : IsShortcut(target) && File.Exists(target) ? target
            : IsShortcut(path) && File.Exists(path) ? path : null;
        if (template == null)
        {
            tile.Target = target;
            tile.Arguments = settings.Arguments;
            tile.WorkingDirectory = directory;
            tile.ShortcutPath = null;
            return;
        }

        var instance = OpenShortcut(template);
        string? temporary = null;
        try
        {
            var link = (Native.IShellLinkW)instance;
            if (!string.Equals(target, tile.Target, StringComparison.OrdinalIgnoreCase)
                && !string.Equals(target, template, StringComparison.OrdinalIgnoreCase))
                Marshal.ThrowExceptionForHR(link.SetPath(target));
            Marshal.ThrowExceptionForHR(link.SetArguments(settings.Arguments));
            // 留空时按程序所在目录启动，避免沿用旧快捷方式的工作目录。
            string effectiveDirectory = directory;
            if (effectiveDirectory.Length == 0)
            {
                var buffer = new StringBuilder(32768);
                Marshal.ThrowExceptionForHR(link.GetPath(buffer, buffer.Capacity, IntPtr.Zero, 4));
                string program = Environment.ExpandEnvironmentVariables(buffer.ToString());
                if (Path.IsPathFullyQualified(program)) effectiveDirectory = Path.GetDirectoryName(program) ?? "";
            }
            Marshal.ThrowExceptionForHR(link.SetWorkingDirectory(effectiveDirectory));
            string folder = Path.Combine(ConfigStore.Dir, "PinnedShortcuts");
            Directory.CreateDirectory(folder);
            string name = PinnedShortcuts.SafeName(string.IsNullOrWhiteSpace(tile.Title)
                ? Path.GetFileNameWithoutExtension(template) : tile.Title);
            string destination = Path.Combine(folder, $"{name}_tile-{Guid.NewGuid().ToString("N")[..8]}.lnk");
            temporary = destination + ".tmp";
            ((IPersistFile)instance).Save(temporary, false);
            File.Move(temporary, destination);
            // 专用副本按磁贴分别保存，两个磁贴引用同一个源快捷方式也能独立编辑。
            if (IsShortcut(target) && !string.Equals(target, tile.Target, StringComparison.OrdinalIgnoreCase))
                tile.Target = target;
            tile.ShortcutPath = destination;
            tile.Arguments = null; // 参数已经写入副本，避免 Shell 再追加一次。
            tile.WorkingDirectory = directory;
        }
        finally
        {
            Marshal.ReleaseComObject(instance);
            if (temporary != null && File.Exists(temporary)) File.Delete(temporary);
        }
    }
}
