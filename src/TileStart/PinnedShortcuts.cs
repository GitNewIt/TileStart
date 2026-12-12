using System.IO;
using System.Security.Cryptography;
using System.Text;

namespace TileStart;

/// <summary>为已固定应用保存独立的快捷方式，保留 Shell 启动参数、工作目录及图标等完整信息。</summary>
public static class PinnedShortcuts
{
    static string Folder => Path.Combine(ConfigStore.Dir, "PinnedShortcuts");

    /// <summary>把显示名称转换为合法文件名，空名称时使用默认值。</summary>
    public static string SafeName(string? name)
    {
        var invalid = Path.GetInvalidFileNameChars();
        var safe = new string((name ?? "").Select(c => Array.IndexOf(invalid, c) >= 0 ? '_' : c).ToArray()).Trim().TrimEnd('.');
        if (safe.Length > 80) safe = safe[..80].TrimEnd();
        return safe.Length == 0 ? "Shortcut" : safe;
    }

    /// <summary>以“原应用名_短哈希”命名：保留可读的应用名称，短哈希取自原始绝对路径，避免同名快捷方式冲突并保持去重身份。</summary>
    static string? CopyPath(string? source) => CopyPaths(source)?.Current;

    /// <summary>返回当前命名及旧版纯哈希命名，旧文件在首次访问时迁移。</summary>
    static (string Current, string Legacy)? CopyPaths(string? source)
    {
        if (string.IsNullOrWhiteSpace(source) || !Path.IsPathFullyQualified(source)
            || !Path.GetExtension(source).Equals(".lnk", StringComparison.OrdinalIgnoreCase))
            return null;

        var identity = Path.GetFullPath(source).ToUpperInvariant();
        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(identity)));
        var name = SafeName(Path.GetFileNameWithoutExtension(source));
        return (Path.Combine(Folder, $"{name}_{hash[..8]}.lnk"), Path.Combine(Folder, hash + ".lnk"));
    }

    /// <summary>将旧版纯哈希文件重命名为新名称，失败时不影响后续流程。</summary>
    static void Migrate(string? source)
    {
        try
        {
            if (CopyPaths(source) is not { } paths) return;
            if (File.Exists(paths.Legacy) && !File.Exists(paths.Current)) File.Move(paths.Legacy, paths.Current);
        }
        catch (Exception ex) { App.Log(ex); }
    }

    /// <summary>固定时捕获完整副本。加载旧配置时只补存缺失副本，防止原快捷方式被改动后覆盖已固定设置。</summary>
    public static void Capture(string? source, bool replace = false)
    {
        string? temporary = null;
        try
        {
            Migrate(source);
            var destination = CopyPath(source);
            if (destination == null || !File.Exists(source) || (!replace && File.Exists(destination))) return;
            Directory.CreateDirectory(Path.GetDirectoryName(destination)!);
            // 先复制到唯一临时文件，再原子替换，避免复制中断留下半份可见的快捷方式。
            temporary = destination + "." + Guid.NewGuid().ToString("N") + ".tmp";
            File.Copy(source!, temporary);
            File.Move(temporary, destination, replace);
        }
        catch (Exception ex) { App.Log(ex); }
        finally
        {
            if (temporary != null)
            {
                try { File.Delete(temporary); }
                catch (Exception ex) { App.Log(ex); }
            }
        }
    }

    /// <summary>磁贴优先使用独立副本。非快捷方式目标与尚未捕获的项目继续使用其原始路径。</summary>
    public static string? Resolve(string? source)
    {
        try
        {
            Migrate(source);
            var destination = CopyPath(source);
            return destination != null && File.Exists(destination) ? destination : source;
        }
        catch (Exception ex)
        {
            App.Log(ex);
            return source;
        }
    }

    /// <summary>为现有磁贴补存副本，保留已删除源文件对应的副本以及撤销操作所需的副本。</summary>
    public static void CaptureAll(AppConfig config)
    {
        foreach (var tile in config.Groups.SelectMany(group => group.Tiles).Where(tile => tile.Kind == TileKind.App))
            Capture(tile.Target);
    }
}
