using System.IO;
using System.Security.Cryptography;
using System.Text;

namespace TileStart;

/// <summary>为已固定应用保存独立的快捷方式，保留 Shell 启动参数、工作目录及图标等完整信息。</summary>
public static class PinnedShortcuts
{
    /// <summary>按原始绝对路径生成稳定名称，避免同名快捷方式冲突，并保持磁贴的去重身份。</summary>
    static string? CopyPath(string? source)
    {
        if (string.IsNullOrWhiteSpace(source) || !Path.IsPathFullyQualified(source)
            || !Path.GetExtension(source).Equals(".lnk", StringComparison.OrdinalIgnoreCase))
            return null;

        var identity = Path.GetFullPath(source).ToUpperInvariant();
        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(identity)));
        return Path.Combine(ConfigStore.Dir, "PinnedShortcuts", hash + ".lnk");
    }

    /// <summary>固定时捕获完整副本。加载旧配置时只补存缺失副本，防止原快捷方式被改动后覆盖已固定设置。</summary>
    public static void Capture(string? source, bool replace = false)
    {
        string? temporary = null;
        try
        {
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
