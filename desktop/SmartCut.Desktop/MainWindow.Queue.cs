using System.IO;
using System.Text.Json;
using System.Windows;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private void InitializeQueue()
    {
        QueueSheet.Freeze = FreezePlanAsync;
        QueueSheet.Invoke = async (arguments, progress) =>
        {
            var result = await RunCliAsync(WithToolPaths(arguments), CancellationToken.None, progress);
            using var response = JsonDocument.Parse(result.LastJsonLine ?? throw new IOException("队列没有返回结果。"));
            var root = response.RootElement;
            if (result.ExitCode != 0 || !root.GetProperty("ok").GetBoolean())
                throw new InvalidOperationException(root.GetProperty("error").GetProperty("message").GetString());
            return root.Clone();
        };
    }

    private async Task<string> FreezePlanAsync()
    {
        if (!TryValidatePlan(out var error)) throw new InvalidOperationException(error);
        await _draftSaveLock.WaitAsync();
        try { return await WritePlanFileAsync(OutputPathBox.Text, Path.ChangeExtension(OutputPathBox.Text, ".srt")); }
        finally { _draftSaveLock.Release(); }
    }

    private async void ExportCaptions_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            var draft = await FreezePlanAsync();
            var pick = new Microsoft.Win32.OpenFolderDialog { Title = "选择字幕包的父目录" };
            if (pick.ShowDialog(this) != true) return;
            var dir = Path.Combine(pick.FolderName, $"SmartCut-字幕-{DateTime.Now:yyyyMMdd-HHmmss-fff}");
            var reply = await QueueSheet.Invoke(["subtitle-bundle","--plan",draft,"--directory",dir],null);
            SetStatus($"已导出 {reply.GetProperty("included")} 条简繁 SRT 和 ASS，省略 {reply.GetProperty("omitted")} 条。路径：{dir}");
        }
        catch (Exception ex) { SetStatus(ex.Message); }
    }

    private async void OpenQueue_Click(object sender, RoutedEventArgs e) => await QueueSheet.ShowAsync();
}

