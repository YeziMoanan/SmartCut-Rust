using System.ComponentModel;
using System.Text;
using System.Text.Json;
using System.Windows;
using Microsoft.Win32;

namespace SmartCut.Desktop.Views;

public partial class MigrationWindow : Window
{
    private readonly Func<string[], CancellationToken, Task<JsonElement>> _run;
    private string[]? _args;
    private string? _hash;
    private CancellationTokenSource? _working;
    public JsonElement? ImportedSettings { get; private set; }
    public bool ImportedIndex { get; private set; }

    public MigrationWindow(Func<string[], CancellationToken, Task<JsonElement>> run)
    {
        InitializeComponent();
        _run = run;
    }

    private async void Index_Click(object sender, RoutedEventArgs e) => await InspectAsync("index");
    private async void Settings_Click(object sender, RoutedEventArgs e) => await InspectAsync("settings");
    private void Done_Click(object sender, RoutedEventArgs e) => Close();
    private void Window_Closing(object? sender, CancelEventArgs e)
    {
        if (_working is null) return;
        e.Cancel = true;
        _working.Cancel();
    }

    private async Task InspectAsync(string kind)
    {
        _args = null;
        _hash = null;
        Apply.IsEnabled = false;
        var picker = new OpenFileDialog { Title = kind == "index" ? "选择旧版素材索引" : "选择旧版设置", Filter = "JSON 文件|*.json" };
        if (picker.ShowDialog(this) != true) return;
        var args = new List<string> { "--kind", kind, "--file", picker.FileName };
        if (kind == "index")
        {
            var media = new OpenFileDialog { Title = "选择与索引匹配的原素材", Filter = "视频|*.mp4;*.mkv;*.mov;*.avi;*.ts;*.m4v;*.webm;*.flv|所有文件|*.*" };
            if (media.ShowDialog(this) != true) return;
            args.AddRange(["--source", media.FileName]);
        }
        await RunAsync(async token =>
        {
            var result = await _run(["--action", "inspect", .. args], token);
            var summary = new StringBuilder();
            if (kind == "index")
            {
                var track = result.GetProperty("analysisAudioStreamIndex");
                summary.AppendLine($"原素材：{result.GetProperty("source").GetString()}")
                    .AppendLine($"时长 {result.GetProperty("durationSeconds").GetDouble():0.##} 秒，字幕 {result.GetProperty("subtitles")} 条，旧卡片 {result.GetProperty("cardsReported")} 张。")
                    .AppendLine(track.ValueKind == JsonValueKind.Number ? $"人声轨编号：{track}" : "人声轨需重新选取。");
            }
            else
            {
                var prefs = result.GetProperty("preferences");
                if (prefs.TryGetProperty("keepPercent", out var ratio)) summary.AppendLine($"保留比例：{ratio}%");
                if (prefs.TryGetProperty("gameMode", out var mode)) summary.AppendLine(mode.GetBoolean() ? "剪辑模式：游戏实况" : "剪辑模式：通用视频");
                if (prefs.TryGetProperty("asrModelHint", out var model)) summary.AppendLine($"识别模型提示：{model.GetString()}");
                summary.AppendLine($"无法映射的其他字段：{result.GetProperty("unrecognizedFields")} 个。");
            }
            foreach (var note in result.GetProperty("notes").EnumerateArray()) summary.AppendLine(note.GetString());
            Report.Text = summary.ToString();
            if (kind == "settings" && !result.GetProperty("preferences").EnumerateObject().Any()) return;
            _hash = result.GetProperty("sha256").GetString();
            _args = [.. args];
        });
    }

    private async void Apply_Click(object sender, RoutedEventArgs e)
    {
        if (_hash is not { } hash || _args is not { } args) return;
        await RunAsync(async token =>
        {
            var result = await _run(["--action", "import", "--sha256", hash, .. args], token);
            if (result.GetProperty("kind").GetString() == "settings")
            {
                ImportedSettings = result.GetProperty("preferences").Clone();
                Report.Text = "偏好已保存。关闭此窗口后会应用到剪辑工作台。";
            }
            else
            {
                ImportedIndex = true;
                Report.Text = "素材索引已建为新草稿。关闭此窗口后，在最近任务中双击打开。";
            }
            _hash = null;
            _args = null;
        });
    }

    private async Task RunAsync(Func<CancellationToken, Task> action)
    {
        using var cts = new CancellationTokenSource();
        _working = cts;
        Actions.IsEnabled = Apply.IsEnabled = false;
        Done.Content = "取消";
        Report.Text = "正在核对本地文件…";
        try { await action(cts.Token); }
        catch (OperationCanceledException) { Report.Text = "操作已取消。"; }
        catch (Exception ex) { _hash = null; Report.Text = ex.Message; }
        finally
        {
            _working = null;
            Done.Content = "关闭";
            Actions.IsEnabled = true;
            Apply.IsEnabled = _hash is not null;
        }
    }
}
