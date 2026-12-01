using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Windows;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private const string LargeV3ModelPage = "https://huggingface.co/Systran/faster-whisper-large-v3/tree/edaa852ec7e145841d8ffdb056a99866b5f0a478";
    private CancellationTokenSource? _modelInspection;
    private Task? _modelInspectionTask;
    private int _modelPathVersion;

    private void InvalidateModelInspection()
    {
        ++_modelPathVersion;
        _modelInspection?.Cancel();
        if (ModelInspectionStatus is not null)
            ModelInspectionStatus.Text = string.IsNullOrWhiteSpace(AsrModelPathBox.Text)
                ? "请选择模型目录，例如直接包含 model.bin 的文件夹。"
                : "尚未检查当前目录。";
    }

    private async void InspectAsrModel_Click(object sender, RoutedEventArgs e)
    {
        if (_modelInspection is not null || !InspectAsrModelButton.IsEnabled || _isClosing || _closePending) return;
        var directory = AsrModelPathBox.Text.Trim();
        if (directory.Length == 0)
        {
            ModelInspectionStatus.Text = "请先点“模型…”选择直接包含 model.bin 的目录。";
            return;
        }
        var version = _modelPathVersion;
        using var session = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        _modelInspection = session;
        UpdateTranscriptionControls();
        ModelInspectionStatus.Text = "正在检查所选目录的文件名和大小…";
        try
        {
            _modelInspectionTask = InspectModelAsync(directory, version, session.Token);
            await _modelInspectionTask;
        }
        finally
        {
            _modelInspectionTask = null;
            _modelInspection = null;
            UpdateTranscriptionControls();
        }
    }

    private async Task InspectModelAsync(string directory, int version, CancellationToken token)
    {
        try
        {
            await Task.Yield();
            token.ThrowIfCancellationRequested();
            var response = await RunCliAsync(["inspect-asr-model", "--model-dir", directory, "--json"], token);
            token.ThrowIfCancellationRequested();
            if (version != _modelPathVersion || _isClosing || _closePending) return;
            using var doc = ParseLastJson(response);
            if (response.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
                throw new InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } error
                    ? FindString(error, "message") ?? "核心返回错误。" : "Rust 核心没有返回有效结果。");
            ModelInspectionStatus.Text = DescribeModelFiles(doc.RootElement.GetProperty("inspection"));
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            if (version == _modelPathVersion && !_isClosing && !_closePending)
                ModelInspectionStatus.Text = "检查未完成。确认磁盘可访问后可重试。";
        }
        catch (Exception ex)
        {
            if (version == _modelPathVersion && !_isClosing && !_closePending)
                ModelInspectionStatus.Text = $"无法检查模型文件：{LimitText(ex.Message, 200)}";
        }
    }

    private static string DescribeModelFiles(JsonElement inspection)
    {
        var directory = inspection.GetProperty("directoryState").GetString();
        if (directory != "directory")
            return directory switch
            {
                "missing" => "目录不存在。请重新选择直接包含 model.bin 的目录。",
                "notDirectory" => "当前选择是文件。请选择它所在的模型目录。",
                "unavailable" => "无法读取目录信息。请检查磁盘连接和目录权限后再试。",
                _ => throw new InvalidDataException("无法识别目录检查状态。"),
            };
        var files = inspection.GetProperty("files").EnumerateArray()
            .ToDictionary(item => item.GetProperty("name").GetString()!, StringComparer.Ordinal);
        string Label(string name) => files[name].GetProperty("state").GetString() switch
        {
            "present" => FormatModelBytes(files[name].GetProperty("sizeBytes").GetUInt64()),
            "missing" => "缺少", "empty" => "空文件", "notFile" => "不是普通文件", "unavailable" => "无法读取信息",
            _ => throw new InvalidDataException("无法识别文件检查状态。"),
        };
        var required = inspection.GetProperty("requiredNames").EnumerateArray().Select(name => name.GetString()!).ToArray();
        var details = string.Join("；", required.Select(name => $"{name}：{Label(name)}"));
        var bytes = inspection.GetProperty("requiredFileBytes").GetUInt64().ToString("N0", CultureInfo.CurrentCulture);
        var complete = inspection.GetProperty("requiredFilesPresent").GetBoolean();
        var headline = complete ? "离线必需文件均非空。" : "请从同一模型版本补齐下列异常文件，再检查。";
        var result = $"{headline}\n{details}\n已找到的必需文件共 {bytes} 字节。";
        if (complete && !inspection.GetProperty("referenceLayoutPresent").GetBoolean())
        {
            var missing = new[] { "vocabulary.json", "config.json", "preprocessor_config.json" }
                .Where(name => files[name].GetProperty("state").GetString() != "present").ToArray();
            result += $"\n若使用参考版 large-v3，还需检查：{string.Join("、", missing)}。";
        }
        return result + "\n未加载权重，也未检查 Python 或推理能力。";
    }

    private static string FormatModelBytes(ulong bytes)
    {
        if (bytes < 1024) return $"{bytes} B";
        if (bytes < 1024 * 1024) return $"{bytes / 1024d:F1} KiB";
        if (bytes < 1024L * 1024 * 1024) return $"{bytes / (1024d * 1024):F1} MiB";
        return $"{bytes / (1024d * 1024 * 1024):F2} GiB";
    }

    private void OpenAsrModelSite_Click(object sender, RoutedEventArgs e)
    {
        try { Process.Start(new ProcessStartInfo(LargeV3ModelPage) { UseShellExecute = true }); }
        catch (Exception ex) { ShowError("无法打开模型页", $"{ex.Message}\n{LargeV3ModelPage}"); }
    }
}
