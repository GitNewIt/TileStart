using System.Windows;
using System.Windows.Controls;

namespace TileStart;

/// <summary>删除非空分组时选择其中磁贴的处理方式</summary>
public static class DeleteGroupDialog
{
    /// <param name="MoveTo">接收磁贴的分组；null 表示取消固定</param>
    public sealed record Choice(TileGroup? MoveTo);

    /// <summary>返回 null 表示用户取消</summary>
    public static Choice? Ask(Window owner, TileGroup group, IReadOnlyList<TileGroup> others, TileGroup? suggested, bool light)
    {
        var heading = new TextBlock
        {
            Text = $"分组「{group.Name}」中有 {group.Tiles.Count} 个磁贴，如何处理？",
            FontSize = 14, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 14),
        };
        var unpin = new RadioButton { Content = "从开始屏幕取消固定这些磁贴", Margin = new Thickness(0, 0, 0, 8) };
        var move = new RadioButton { Content = "移到其他分组", Margin = new Thickness(0, 0, 0, 8), IsEnabled = others.Count > 0 };
        var combo = new ComboBox { Margin = new Thickness(28, 0, 0, 0), HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (var g in others)
            combo.Items.Add(new ComboBoxItem { Content = Describe(g), Tag = g });
        if (others.Count > 0)
            combo.SelectedItem = combo.Items.Cast<ComboBoxItem>().FirstOrDefault(i => i.Tag == suggested) ?? combo.Items[0];

        move.Checked += (_, _) => combo.IsEnabled = true;
        unpin.Checked += (_, _) => combo.IsEnabled = false;
        if (others.Count > 0) move.IsChecked = true; // 默认选不丢磁贴的方式
        else unpin.IsChecked = true;

        var ok = new Button { Content = "删除分组", MinWidth = 96, IsDefault = true, Margin = new Thickness(0, 0, 8, 0) };
        var cancel = new Button { Content = "取消", MinWidth = 96, IsCancel = true };
        var buttons = new StackPanel
        {
            Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right,
            Margin = new Thickness(0, 20, 0, 0),
        };
        buttons.Children.Add(ok);
        buttons.Children.Add(cancel);

        var panel = new StackPanel { Margin = new Thickness(20) };
        foreach (var child in new UIElement[] { heading, unpin, move, combo, buttons })
            panel.Children.Add(child);

        var w = new Window
        {
            Title = "删除分组",
            Content = panel,
            Width = 440,
            SizeToContent = SizeToContent.Height,
            ResizeMode = ResizeMode.NoResize,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            ShowInTaskbar = false,
            Topmost = true,
            Owner = owner,
        };
#pragma warning disable WPF0001
        w.ThemeMode = light ? ThemeMode.Light : ThemeMode.Dark;
#pragma warning restore WPF0001
        ok.Click += (_, _) => w.DialogResult = true;
        if (w.ShowDialog() != true) return null;
        return new Choice(move.IsChecked == true ? (combo.SelectedItem as ComboBoxItem)?.Tag as TileGroup : null);
    }

    /// <summary>分组名常常重复（如多个「新分组」），附上前几个磁贴名便于区分</summary>
    static string Describe(TileGroup g)
    {
        var name = string.IsNullOrWhiteSpace(g.Name) ? "未命名分组" : g.Name;
        if (g.Tiles.Count == 0) return $"{name}（空）";
        var titles = string.Join("、", g.Tiles.Take(3).Select(t => t.Title));
        return $"{name}（{titles}{(g.Tiles.Count > 3 ? " 等" : "")}）";
    }
}
