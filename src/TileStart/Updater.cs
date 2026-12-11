using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text.Json;
using Microsoft.Win32;

namespace TileStart;

/// <summary>程序自身信息：版本、开源地址、安装方式</summary>
public static class AppInfo
{
    public const string RepoUrl = "https://github.com/GitNewIt/TileStart";
    public const string ReleasesUrl = RepoUrl + "/releases";

    public static Version Version { get; } = Normalize(typeof(AppInfo).Assembly.GetName().Version ?? new Version(0, 0, 0));

    static string ExeDir => Path.GetDirectoryName(Environment.ProcessPath) ?? AppContext.BaseDirectory;

    /// <summary>由安装包安装（程序目录里有 Inno Setup 的卸载程序）；便携版为 false</summary>
    public static bool IsInstalled { get; } = DetectInstalled();

    /// <summary>安装目录</summary>
    public static string InstallDir => Path.TrimEndingDirectorySeparator(ExeDir);

    /// <summary>是否为"所有用户"安装（卸载信息写在 HKLM），更新时需要管理员权限</summary>
    public static bool IsAllUsersInstall()
    {
        try
        {
            using var hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64);
            // 与 installer/TileStart.iss 中的 AppId 一致
            using var k = hklm.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C1E7F0A-3B52-4E8D-9A41-2F7D5C8B1E93}_is1");
            return k?.GetValue("InstallLocation") is string dir
                   && string.Equals(Path.TrimEndingDirectorySeparator(dir), InstallDir, StringComparison.OrdinalIgnoreCase);
        }
        catch { return false; }
    }

    static bool DetectInstalled()
    {
        try { return Directory.EnumerateFiles(ExeDir, "unins*.exe").Any(); }
        catch { return false; }
    }

    /// <summary>统一为三段版本号，避免 1.2 与 1.2.0.0 比较时不相等</summary>
    public static Version Normalize(Version v) => new(v.Major, v.Minor, Math.Max(v.Build, 0));
}

public enum UpdateState { Idle, Checking, UpToDate, Available, Downloading, Installing, Failed }

/// <param name="SetupUrl">安装包下载地址；发布中没有可用安装包时为 null，只能去网页下载</param>
public record UpdateInfo(Version Version, string PageUrl, string? SetupUrl, string? Sha256, long Size);

/// <summary>
/// 从 GitHub Releases 检查新版本，下载安装包并静默覆盖安装。
/// 状态属性只在 UI 线程上修改；关闭设置窗口不影响正在进行的下载。
/// </summary>
public class Updater : ObservableObject
{
    const string LatestApi = "https://api.github.com/repos/GitNewIt/TileStart/releases/latest";
    const string DownloadPrefix = AppInfo.RepoUrl + "/releases/download/";
    const string SetupSuffix = "-win-x64-setup.exe";
    static readonly TimeSpan NetworkTimeout = TimeSpan.FromSeconds(30);

    static string DownloadDir => Path.Combine(Path.GetTempPath(), "TileStart-Update");

    UpdateState state;
    UpdateInfo? latest;
    double progress;
    string? error;
    CancellationTokenSource? downloadCts;

    public UpdateState State { get => state; private set => Set(ref state, value); }
    /// <summary>比当前版本新的发布；没有则为 null</summary>
    public UpdateInfo? Latest { get => latest; private set => Set(ref latest, value); }
    /// <summary>下载进度 0~100</summary>
    public double Progress { get => progress; private set => Set(ref progress, value); }
    /// <summary>最近一次失败的原因</summary>
    public string? Error { get => error; private set => Set(ref error, value); }

    public bool IsBusy => State is UpdateState.Checking or UpdateState.Downloading or UpdateState.Installing;
    /// <summary>能否在程序内直接安装（安装版且发布中带有可校验的安装包）</summary>
    public bool CanInstall => AppInfo.IsInstalled && Latest is { SetupUrl: not null, Sha256: not null };

    /// <param name="silent">后台自动检查：失败时不提示，保持原状态</param>
    public async Task CheckAsync(bool silent = false)
    {
        if (IsBusy) return;
        var before = State;
        Error = null;
        State = UpdateState.Checking;
        try
        {
            var info = await Task.Run(FetchLatestAsync);
            Latest = info.Version > AppInfo.Version ? info : null;
            State = Latest != null ? UpdateState.Available : UpdateState.UpToDate;
        }
        catch (Exception ex)
        {
            if (silent) { State = before; return; }
            App.Log(ex);
            Error = Describe(ex);
            State = UpdateState.Failed;
        }
    }

    /// <summary>下载、校验并启动安装包。安装程序会结束本进程，完成后重新启动新版本</summary>
    /// <param name="beforeInstall">启动安装包前调用（保存配置等）</param>
    /// <param name="notInstalled">安装被取消或失败、本进程仍在运行时调用</param>
    public async Task InstallAsync(Action beforeInstall, Action notInstalled)
    {
        if (IsBusy || !CanInstall) return;
        var info = Latest!;
        Error = null;
        Progress = 0;
        State = UpdateState.Downloading;
        using var cts = downloadCts = new CancellationTokenSource();
        string setup;
        try
        {
            var report = new Progress<double>(p => Progress = p);
            setup = await Task.Run(() => DownloadAsync(info, report, cts.Token));
        }
        catch (Exception ex)
        {
            if (!cts.IsCancellationRequested)
            {
                App.Log(ex);
                Error = Describe(ex);
            }
            State = UpdateState.Available;
            return;
        }
        finally { downloadCts = null; }

        State = UpdateState.Installing;
        beforeInstall();
        try
        {
            using var p = Process.Start(new ProcessStartInfo(setup, SetupArguments()) { UseShellExecute = true })
                          ?? throw new InvalidOperationException("无法启动安装程序");
            // 正常情况下等不到这里返回：安装程序会先结束本进程。能返回说明用户取消了 UAC 或安装出错
            await p.WaitForExitAsync();
            Error = "安装未完成，可以重试或前往 GitHub 手动下载";
        }
        catch (Exception ex)
        {
            App.Log(ex);
            Error = "无法启动安装程序：" + ex.Message;
        }
        State = UpdateState.Available;
        notInstalled();
    }

    public void CancelDownload() => downloadCts?.Cancel();

    /// <summary>删除上次更新留下的安装包</summary>
    public static void CleanUp()
    {
        try { if (Directory.Exists(DownloadDir)) Directory.Delete(DownloadDir, true); }
        catch { } // 安装程序可能还没退出，下次启动再清理
    }

    /// <summary>
    /// /UPDATE=1 由 installer/TileStart.iss 识别：安装结束后重新启动 TileStart。
    /// 不勾选 autostart 任务：它只负责写入启动项，跳过即可保留用户在设置中的选择。
    /// </summary>
    static string SetupArguments() =>
        "/SILENT /SP- /NORESTART /UPDATE=1 /MERGETASKS=\"!autostart\" " +
        (AppInfo.IsAllUsersInstall() ? "/ALLUSERS" : "/CURRENTUSER") +
        $" /DIR=\"{AppInfo.InstallDir}\"";

    static HttpClient CreateClient()
    {
        // 超时由各步骤自己控制，下载大文件不受总时长限制
        var http = new HttpClient { Timeout = Timeout.InfiniteTimeSpan };
        http.DefaultRequestHeaders.UserAgent.Add(new ProductInfoHeaderValue("TileStart", AppInfo.Version.ToString(3)));
        return http;
    }

    static async Task<UpdateInfo> FetchLatestAsync()
    {
        using var http = CreateClient();
        using var cts = new CancellationTokenSource(NetworkTimeout);
        using var req = new HttpRequestMessage(HttpMethod.Get, LatestApi);
        req.Headers.Accept.ParseAdd("application/vnd.github+json");
        using var resp = await http.SendAsync(req, cts.Token);
        resp.EnsureSuccessStatusCode();
        return Parse(await resp.Content.ReadAsStringAsync(cts.Token));
    }

    static UpdateInfo Parse(string json)
    {
        using var doc = JsonDocument.Parse(json);
        var root = doc.RootElement;
        string tag = root.GetProperty("tag_name").GetString() ?? "";
        if (!Version.TryParse(tag.TrimStart('v', 'V'), out var version))
            throw new InvalidDataException($"无法识别的版本号：{tag}");
        version = AppInfo.Normalize(version);

        string? url = null, sha = null;
        long size = 0;
        foreach (var a in root.GetProperty("assets").EnumerateArray())
        {
            if (a.GetProperty("name").GetString()?.EndsWith(SetupSuffix, StringComparison.OrdinalIgnoreCase) != true) continue;
            string? link = a.GetProperty("browser_download_url").GetString();
            if (link?.StartsWith(DownloadPrefix, StringComparison.OrdinalIgnoreCase) != true) continue;
            url = link;
            size = a.GetProperty("size").GetInt64();
            if (a.TryGetProperty("digest", out var d) && d.GetString() is { } digest && digest.StartsWith("sha256:", StringComparison.Ordinal))
                sha = digest["sha256:".Length..];
            break;
        }
        return new UpdateInfo(version, $"{AppInfo.ReleasesUrl}/tag/{Uri.EscapeDataString(tag)}", url, sha, size);
    }

    static async Task<string> DownloadAsync(UpdateInfo info, IProgress<double> report, CancellationToken cancel)
    {
        Directory.CreateDirectory(DownloadDir);
        string path = Path.Combine(DownloadDir, $"TileStart-{info.Version}-setup.exe");
        // 上次已下载完（如取消了 UAC）则直接使用
        if (File.Exists(path) && await HashMatchesAsync(path, info.Sha256!, cancel)) return path;

        string part = path + ".part";
        using (var http = CreateClient())
        using (var stall = CancellationTokenSource.CreateLinkedTokenSource(cancel))
        {
            stall.CancelAfter(NetworkTimeout); // 每收到一段数据就重新计时，只在连接卡住时超时
            using var resp = await http.GetAsync(info.SetupUrl, HttpCompletionOption.ResponseHeadersRead, stall.Token);
            resp.EnsureSuccessStatusCode();
            await using var input = await resp.Content.ReadAsStreamAsync(stall.Token);
            await using var output = new FileStream(part, FileMode.Create, FileAccess.Write, FileShare.None);
            var buf = new byte[128 * 1024];
            long done = 0;
            int shown = 0;
            for (int n; (n = await input.ReadAsync(buf, stall.Token)) > 0;)
            {
                stall.CancelAfter(NetworkTimeout);
                await output.WriteAsync(buf.AsMemory(0, n), cancel);
                done += n;
                if (done > info.Size) throw new InvalidDataException("安装包大小与发布信息不一致");
                int percent = (int)(done * 100 / info.Size);
                if (percent != shown) report.Report(shown = percent);
            }
        }
        if (!await HashMatchesAsync(part, info.Sha256!, cancel))
        {
            File.Delete(part);
            throw new InvalidDataException("安装包校验失败，文件可能已损坏，请重试");
        }
        File.Move(part, path, true);
        return path;
    }

    static async Task<bool> HashMatchesAsync(string path, string sha256, CancellationToken cancel)
    {
        await using var fs = File.OpenRead(path);
        var hash = await SHA256.HashDataAsync(fs, cancel);
        return string.Equals(Convert.ToHexString(hash), sha256, StringComparison.OrdinalIgnoreCase);
    }

    static string Describe(Exception ex) => ex switch
    {
        HttpRequestException { StatusCode: HttpStatusCode.Forbidden or HttpStatusCode.TooManyRequests } => "GitHub 访问过于频繁，请稍后再试",
        HttpRequestException { StatusCode: { } code } => $"GitHub 返回错误（{(int)code}），请稍后再试",
        HttpRequestException or OperationCanceledException => "无法连接 GitHub，请检查网络或代理后重试",
        InvalidDataException => ex.Message,
        IOException => "下载失败：" + ex.Message,
        _ => "更新失败：" + ex.Message,
    };
}
