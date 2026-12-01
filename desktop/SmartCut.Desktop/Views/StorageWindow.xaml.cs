using System.Text.Json;
using System.Windows;
using Microsoft.Win32;

namespace SmartCut.Desktop.Views;

public partial class StorageWindow : Window
{
    private readonly Func<List<string>, Task<JsonElement>> _invoke;
    public StorageWindow(Func<List<string>, Task<JsonElement>> invoke)
    {
        InitializeComponent();
        _invoke = invoke;
    }

    private async Task Execute(List<string> command)
    {
        Panel.IsEnabled = false;
        try
        {
            var result = (await _invoke(command)).GetProperty("cache");
            var status = (await _invoke(["cache", "--action", "status"])).GetProperty("cache");
            Budget.Text = (status.GetProperty("budgetBytes").GetInt64() / 1048576).ToString();
            Usage.Text = $"分析轨 PCM 和转写共占 {status.GetProperty("usedBytes").GetInt64() / 1048576.0:0.0} MiB。";
            if (result.TryGetProperty("path", out var path)) Outcome.Text = $"数据库已保存到 {path.GetString()}";
            else if (result.TryGetProperty("releasedBytes", out var released) && command.Last() != "status")
                Outcome.Text = $"释放 {released.GetInt64() / 1048576.0:0.0} MiB，跳过 {result.GetProperty("busyItems")} 个使用中的项目。";
        }
        catch (Exception ex) { Outcome.Text = ex.Message; }
        finally { Panel.IsEnabled = true; }
    }

    private async void LoadStatus(object sender, RoutedEventArgs e) => await Execute(["cache", "--action", "status"]);
    private async void SetQuota(object sender, RoutedEventArgs e) => await Execute(["cache", "--action", "set", "--mib", Budget.Text.Trim()]);
    private async void ClearCache(object sender, RoutedEventArgs e) => await Execute(["cache", "--action", "clear"]);

    private SaveFileDialog Destination(string filename) => new()
        { Title = "保存为一个新的 SQLite 数据库", FileName = filename, Filter = "SQLite 数据库|*.db", AddExtension = true };

    private async void Backup(object sender, RoutedEventArgs e)
    {
        var file = Destination($"SmartCut-备份-{DateTime.Now:yyyyMMdd-HHmmss}.db");
        if (file.ShowDialog(this) == true) await Execute(["cache", "--action", "backup", "--file", file.FileName]);
    }
    private async void Restore(object sender, RoutedEventArgs e)
    {
        var source = new OpenFileDialog { Title = "选择备份", Filter = "SQLite 数据库|*.db" };
        if (source.ShowDialog(this) != true) return;
        var target = Destination($"SmartCut-恢复-{DateTime.Now:yyyyMMdd-HHmmss}.db");
        if (target.ShowDialog(this) == true) await Execute(["cache", "--action", "restore", "--file", source.FileName, "--destination", target.FileName]);
    }
}
