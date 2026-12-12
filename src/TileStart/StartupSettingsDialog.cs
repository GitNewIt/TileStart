using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;

namespace TileStart;

/// <summary>集中编辑程序路径、启动参数及工作目录，保存成功后才关闭窗口。
/// 非模态窗口，由开始屏幕持有并跟随其显示 / 隐藏。</summary>
public static class StartupSettingsDialog
{
    public static Window Create(Window owner, Tile tile, bool light, Action saved)
    {
        var initial = TileStartup.Read(tile);
        var target = new TextBox { Text = initial.Target, Padding = new Thickness(6), MinWidth = 0 };
        var arguments = new TextBox { Text = initial.Arguments, Padding = new Thickness(6) };
        var directory = new TextBox { Text = initial.WorkingDirectory, Padding = new Thickness(6), MinWidth = 0 };
        var programBrowse = new Button { Content = "浏览…", MinWidth = 72, Margin = new Thickness(8, 0, 0, 0) };
        var directoryBrowse = new Button { Content = "浏览…", MinWidth = 72, Margin = new Thickness(8, 0, 0, 0) };
        var error = new TextBlock { TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 12, 0, 0), Visibility = Visibility.Collapsed };
        var save = new Button { Content = "保存", MinWidth = 80, IsDefault = true, Margin = new Thickness(0, 0, 8, 0) };
        var cancel = new Button { Content = "取消", MinWidth = 80, IsCancel = true };
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 20, 0, 0) };
        buttons.Children.Add(save);
        buttons.Children.Add(cancel);
        var panel = new StackPanel { Margin = new Thickness(20) };
        AddField(panel, "程序路径", target, programBrowse);
        AddField(panel, "启动参数", arguments);
        AddField(panel, "工作目录", directory, directoryBrowse);
        panel.Children.Add(new TextBlock { Text = "留空时使用程序所在目录", Margin = new Thickness(0, 6, 0, 0), Opacity = 0.7 });
        panel.Children.Add(error);
        panel.Children.Add(buttons);
        var window = new Window
        {
            Title = "启动设置", Content = panel, Width = 580, SizeToContent = SizeToContent.Height,
            ResizeMode = ResizeMode.NoResize, WindowStartupLocation = WindowStartupLocation.CenterOwner,
            // 不设 Topmost：作为开始屏幕的所有者窗口已始终位于其上方，并随其隐藏
            ShowInTaskbar = false, Owner = owner,
        };
#pragma warning disable WPF0001
        window.ThemeMode = light ? ThemeMode.Light : ThemeMode.Dark;
#pragma warning restore WPF0001
        programBrowse.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFileDialog { Title = "选择程序或快捷方式", Filter = "程序和快捷方式|*.exe;*.lnk;*.cmd;*.bat|所有文件|*.*" };
            if (dialog.ShowDialog(window) != true) return;
            target.Text = dialog.FileName;
            // 浏览选择快捷方式时展示其真实字段，避免把上一个程序的参数带入新快捷方式。
            if (System.IO.Path.GetExtension(dialog.FileName).Equals(".lnk", StringComparison.OrdinalIgnoreCase))
            {
                try
                {
                    var settings = TileStartup.Read(new Tile { Target = dialog.FileName, ShortcutPath = dialog.FileName });
                    arguments.Text = settings.Arguments;
                    directory.Text = settings.WorkingDirectory;
                }
                catch (Exception ex) { ShowError(ex); }
            }
        };
        directoryBrowse.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFolderDialog { Title = "选择工作目录" };
            if (dialog.ShowDialog(window) == true) directory.Text = dialog.FolderName;
        };
        save.Click += (_, _) =>
        {
            try
            {
                TileStartup.Apply(tile, new(target.Text, arguments.Text, directory.Text));
                saved();
                window.Close();
            }
            catch (Exception ex) { ShowError(ex); }
        };
        cancel.Click += (_, _) => window.Close(); // 非模态窗口中 IsCancel 不会自动关闭
        window.ContentRendered += (_, _) => { arguments.Focus(); arguments.SelectAll(); Keyboard.Focus(arguments); };
        return window;

        void ShowError(Exception ex)
        {
            error.Text = ex.Message;
            error.Visibility = Visibility.Visible;
            App.Log(ex);
        }
    }

    static void AddField(Panel panel, string label, TextBox box, Button? browse = null)
    {
        var caption = new Label { Content = label, Target = box, Padding = new Thickness(0), Margin = new Thickness(0, panel.Children.Count == 0 ? 0 : 16, 0, 6) };
        panel.Children.Add(caption);
        var row = new DockPanel();
        if (browse != null)
        {
            DockPanel.SetDock(browse, Dock.Right);
            row.Children.Add(browse);
        }
        row.Children.Add(box);
        panel.Children.Add(row);
    }
}
