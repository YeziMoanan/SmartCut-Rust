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
    private bool _preparingModel;

    private sealed record RankTier(string Id, string Label, string Details);
    private async void RankTier_Loaded(object sender, RoutedEventArgs e)
    {
        if (RankTierBox.Items.Count != 0) return;
        try
        {
            var response = await RunCliAsync(["inspect-asr-model", "--rank-catalog", "true"], CancellationToken.None);
            using var doc = ParseLastJson(response);
            if (doc == null || response.ExitCode != 0) throw new InvalidDataException("无法读取排序模型目录。");
            var tiers = doc.RootElement.GetProperty("profiles").EnumerateArray().Select(row =>
            {
                var id = row.GetProperty("id").GetString()!;
                var bytes = row.GetProperty("bytes").GetUInt64();
                var revision = row.GetProperty("revision").GetString()!;
                return new RankTier(id, $"{id[5..].ToUpperInvariant()} · {FormatModelBytes(bytes)}", $"{row.GetProperty("file")}\n{bytes:N0} 字节 · {row.GetProperty("format")} · 修订 {revision}");
            }).ToArray();
            RankTierBox.ItemsSource = tiers;
            RankTierBox.SelectedIndex = 0;
        }
        catch (Exception ex) { ModelDownloadStatus.Text = ex.Message; }
    }

    private void RankTier_Changed(object sender, System.Windows.Controls.SelectionChangedEventArgs e)
    {
        if (RankTierBox.SelectedItem is RankTier tier) RankTierInfo.Text = tier.Details;
    }

    private async void PrepareModel_Click(object sender, RoutedEventArgs e)
    {
        if (_modelInspection is not null || _isClosing || _closePending ||
            sender is not System.Windows.Controls.Button { Tag: string profile }) return;
        bool existing = profile == "rank-existing";
        if (profile is "rank-selected" or "rank-existing")
        {
            if (RankTierBox.SelectedItem is not RankTier tier) { ModelDownloadStatus.Text = "请先选择排序模型档位。"; return; }
            profile = tier.Id;
        }
        var dialog = new Microsoft.Win32.OpenFolderDialog { Title = existing ? "选择直接包含所选 GGUF 的目录" : "选择模型父目录（再次选择同一目录可续传）" };
        if (dialog.ShowDialog(this) != true) return;
        using var session = new CancellationTokenSource();
        _preparingModel = true;
        _modelInspection = session;
        UpdateTranscriptionControls();
        try
        {
            _modelInspectionTask = PrepareModelAsync(profile, dialog.FolderName, session, existing);
            await _modelInspectionTask;
        }
        finally
        {
            _modelInspectionTask = null;
            _modelInspection = null;
            _preparingModel = false;
            UpdateTranscriptionControls();
        }
    }

    private void PauseModel_Click(object sender, RoutedEventArgs e)
    {
        if (_preparingModel) _modelInspection?.Cancel();
        PauseModelButton.IsEnabled = false;
    }

    private async void PrepareHub_Click(object sender, RoutedEventArgs e)
    {
        if (_modelInspection is not null || _isClosing || _closePending || !PrepareHubButton.IsEnabled) return;
        using var session = new CancellationTokenSource();
        _preparingModel = true;
        _modelInspection = session;
        UpdateTranscriptionControls();
        try
        {
            _modelInspectionTask = PrepareHubAsync(HubFileLink.Text.Trim(), session);
            await _modelInspectionTask;
        }
        finally
        {
            _modelInspectionTask = null;
            _modelInspection = null;
            _preparingModel = false;
            UpdateTranscriptionControls();
        }
    }

    private async Task PrepareHubAsync(string link, CancellationTokenSource session)
    {
        try
        {
            ModelDownloadStatus.Text = "正在读取模型版本和下载量…";
            var response = await RunCliAsync(["inspect-asr-model", "--inspect-hub", link, "--json"], session.Token);
            session.Token.ThrowIfCancellationRequested();
            using var doc = ParseLastJson(response);
            if (doc is null || response.ExitCode != 0 || !ReadOk(doc.RootElement))
                throw new InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } error
                    ? FindString(error, "message") : "无法读取该模型的下载信息。");
            var file = doc.RootElement;
            var bytes = file.GetProperty("bytes").GetUInt64();
            var name = file.GetProperty("name").GetString();
            var revision = file.GetProperty("revision").GetString()!;
            var hash = file.GetProperty("sha256").GetString()!;
            var pinned = file.GetProperty("url").GetString()!;
            string details = $"{name}\n{FormatModelBytes(bytes)} · {file.GetProperty("host")}\n{file.GetProperty("repository")} · {revision[..12]}\nSHA-256  {hash}";
            ModelDownloadStatus.Text = details;
            if (MessageBox.Show(this, details + "\n\n继续选择保存位置并下载？", "下载排序模型",
                MessageBoxButton.OKCancel, MessageBoxImage.Question) != MessageBoxResult.OK) return;
            var dialog = new Microsoft.Win32.OpenFolderDialog { Title = "选择模型父目录（再次选择同一目录可续传）" };
            if (dialog.ShowDialog(this) != true) return;
            await PrepareModelAsync("hub", dialog.FolderName, session, false, ["--prepare-hub", pinned,
                "--bytes", bytes.ToString(CultureInfo.InvariantCulture), "--sha256", hash]);
        }
        catch (OperationCanceledException) when (session.IsCancellationRequested) { ModelDownloadStatus.Text = "已取消检查。"; }
        catch (Exception ex) { ModelDownloadStatus.Text = LimitText(ex.Message, 450); }
    }

    private async Task PrepareModelAsync(string profile, string directory, CancellationTokenSource session, bool existing,
                                        string[]? sourceArgs = null)
    {
        var token = session.Token;
        try
        {
            await Task.Yield();
            ModelDownloadStatus.Text = "正在检查下载目录…";
            sourceArgs ??= [existing ? "--verify-rank" : "--prepare", profile];
            var response = await RunCliAsync(["inspect-asr-model", .. sourceArgs, "--directory", directory, "--json"], token, line =>
            {
                if (!ReferenceEquals(_modelInspection, session) || token.IsCancellationRequested || _isClosing || _closePending) return;
                try
                {
                    using var progress = JsonDocument.Parse(line);
                    var p = progress.RootElement;
                    if (FindString(p, "event") != "modelProgress") return;
                    var file = FindString(p, "file");
                    ModelDownloadStatus.Text = FindString(p, "stage") == "download"
                        ? $"正在下载 {file}  ·  {FormatModelBytes(p.GetProperty("completedBytes").GetUInt64())} / {FormatModelBytes(p.GetProperty("totalBytes").GetUInt64())}"
                        : $"正在校验 {file}…";
                }
                catch (JsonException) { }
            });
            token.ThrowIfCancellationRequested();
            using var doc = ParseLastJson(response);
            if (response.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
                throw new InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } error
                    ? FindString(error, "message") : "Rust 核心没有返回有效结果。");
            var path = doc.RootElement.GetProperty(profile == "hub" ? "file" : "directory").GetString()
                ?? throw new InvalidDataException("模型结果缺少保存路径。");
            if (profile == "large-v3") AsrModelPathBox.Text = path;
            else
            {
                var mode = CandidateCard.RankingMode.Items.OfType<System.Windows.Controls.ComboBoxItem>()
                    .FirstOrDefault(item => Equals(item.Tag, "local"));
                if (mode is not null) CandidateCard.RankingMode.SelectedItem = mode;
                if (!await RememberRankPathAsync(path)) return;
            }
            ModelDownloadStatus.Text = profile == "large-v3"
                ? "语音模型已校验并填入目录。点“保存设置”可供下次使用。"
                : $"排序模型已校验，已选为本地 GGUF。\n{path}";
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            ModelDownloadStatus.Text = "已暂停。再次点同一模型并选择同一父目录可续传。";
        }
        catch (Exception ex) { ModelDownloadStatus.Text = LimitText(ex.Message, 450); }
    }

    private async Task<bool> RememberRankPathAsync(string path)
    {
        CandidateCard.RankModelDir.Text = path;
        try
        {
            var result = await RunCliAsync(["inspect-asr-model", "--remember-rank", path, "--json"], CancellationToken.None);
            using var doc = ParseLastJson(result);
            if (result.ExitCode == 0 && doc is not null && ReadOk(doc.RootElement)) return true;
            throw new IOException("无法写入本地设置。");
        }
        catch (Exception ex)
        {
            CandidateCard.CandidateStatus.Text = ModelDownloadStatus.Text = $"本次可使用所选路径，下次需重新选择。{LimitText(ex.Message, 120)}";
            return false;
        }
    }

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
