using System.IO;
using System.Text.Json;
using System.Windows;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private async void RecoverOutputs_Click(object sender,RoutedEventArgs e)
    {
        if (JobsList.SelectedItem is not SmartCut.Desktop.Models.JobItem job) { SetStatus("先在最近任务中选择要核对的任务。"); return; }
        var action = (string)((System.Windows.Controls.Button)sender).Tag;
        if (action == "discard" && MessageBox.Show(this,"放弃这次中断的交付登记？已写入的文件会保留，可为新导出选择其他文件名。","放弃补登",MessageBoxButton.OKCancel) != MessageBoxResult.OK) return;
        try
        {
            var reply = await QueueSheet.Invoke(["recover-outputs","--id",job.Id,"--action",action],null);
            await RefreshJobsAsync();
            SetStatus(reply.GetProperty("message").GetString() ?? "核对结束");
        }
        catch (Exception ex) { SetStatus(ex.Message); }
    }

    private void InitializeQueue()
    {
        CaptionStyleBox.Items.Add("默认字幕样式");
        CaptionStyleBox.SelectedIndex = 0;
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
        try
        {
            var draft = await WritePlanFileAsync(OutputPathBox.Text, Path.ChangeExtension(OutputPathBox.Text, ".srt"));
            var copy = Path.Combine(Path.GetTempPath(), $"smartcut-frozen-{Guid.NewGuid():N}.json");
            File.Copy(draft, copy);
            return copy;
        }
        finally { _draftSaveLock.Release(); }
    }

    private string? _captionStyleFile;
    private JsonElement[] _captionStyles = [];

    private async void ImportCaptionStyles_Click(object sender, RoutedEventArgs e)
    {
        var picker = new Microsoft.Win32.OpenFileDialog { Title = "选择旧字幕样式或命名样式库", Filter = "JSON 样式文件 (*.json)|*.json" };
        if (picker.ShowDialog(this) != true) return;
        try
        {
            var result = await QueueSheet.Invoke(["subtitle-styles", "--style-file", picker.FileName], null);
            var styles = result.GetProperty("styles").EnumerateArray().ToArray();
            CaptionStyleBox.Items.Clear();
            _captionStyles = styles;
            _captionStyleFile = picker.FileName;
            CaptionStyleBox.Items.Add("默认字幕样式");
            foreach (var style in styles) CaptionStyleBox.Items.Add(style.GetProperty("name").GetString());
            CaptionStyleBox.SelectedIndex = 1;
        }
        catch (Exception ex) { SetStatus(ex.Message); }
    }

    private void CaptionStyle_Changed(object sender, System.Windows.Controls.SelectionChangedEventArgs e)
    {
        var index = CaptionStyleBox.SelectedIndex - 1;
        if (index < 0 || index >= _captionStyles.Length) return;
        var item = _captionStyles[index];
        var mapped = string.Join("、", item.GetProperty("mapped").EnumerateObject().Select(field => field.Name));
        var ignored = string.Join("、", item.GetProperty("ignored").EnumerateObject().Select(field => field.Name));
        SetStatus($"已映射 {mapped}。忽略项：{(ignored.Length == 0 ? "无" : ignored)}。");
    }

    private async void ExportCaptions_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            var pick = new Microsoft.Win32.OpenFolderDialog { Title = "选择字幕包的父目录" };
            if (pick.ShowDialog(this) != true) return;
            var dir = Path.Combine(pick.FolderName, $"SmartCut-字幕-{DateTime.Now:yyyyMMdd-HHmmss-fff}");
            var draft = await FreezePlanAsync();
            JsonElement reply;
            try
            {
                var arguments = new List<string> { "subtitle-bundle", "--plan", draft, "--directory", dir };
                if (CaptionStyleBox.SelectedIndex > 0 && _captionStyleFile != null)
                    arguments.AddRange(["--style-file", _captionStyleFile, "--style-name", (string)CaptionStyleBox.SelectedItem]);
                reply = await QueueSheet.Invoke(arguments, null);
            }
            finally { File.Delete(draft); }
            var review = reply.GetProperty("reviewCueIndices").EnumerateArray().Select(index => index.GetInt32()).ToArray();
            var reviewText = review.Length == 0 ? "" : $" 请复核字幕表第 {string.Join("、", review.Take(10))}{(review.Length > 10 ? " 等" : "")} 条。";
            SetStatus($"已导出 {reply.GetProperty("included")} 条简繁 SRT 和 ASS，省略 {reply.GetProperty("omitted")} 条。{reviewText} 路径：{dir}");
        }
        catch (Exception ex) { SetStatus(ex.Message); }
    }

    private async void OpenQueue_Click(object sender, RoutedEventArgs e) => await QueueSheet.ShowAsync();
}

