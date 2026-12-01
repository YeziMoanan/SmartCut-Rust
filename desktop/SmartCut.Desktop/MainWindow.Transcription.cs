using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Microsoft.Win32;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private CancellationTokenSource? _transcriptionCancellation;
    private Task? _activeTranscriptionTask;
    private bool _editorEnabled = true;
    private bool _restoringPlan;
    private bool _savingAsrConfig;
    private int _asrConfigRevision;

    private void UpdateTranscriptionControls()
    {
        UpdateEnvironmentControls();
        UpdateSoundControls();
        UpdateCandidateControls();
        if (TranscriptsGrid is null) return;
        var idle = _editorEnabled && !_isClosing && !_closePending && !_restoringPlan
                   && _transcriptionCancellation is null && !_savingAsrConfig && !_preparingModel && _environmentCancellation is null && !_readingInitialTools;
        PrepareAsrButton.IsEnabled = PrepareRankButton.IsEnabled = PrepareHubButton.IsEnabled = idle && _modelInspection is null;
        PauseModelButton.IsEnabled = _preparingModel && _modelInspection is { IsCancellationRequested: false } && !_closePending;
        AsrModelPathBox.IsEnabled = AsrPythonPathBox.IsEnabled = idle;
        InspectAsrModelButton.IsEnabled = idle && _modelInspection is null;
        ChooseAsrModelButton.IsEnabled = ChooseAsrPythonButton.IsEnabled = SaveAsrConfigButton.IsEnabled = idle;
        TranscribeButton.IsEnabled = idle && _soundCancellation is null && AudioTracks.Any(t => t.IsAnalysisSelected)
                                     && !string.IsNullOrWhiteSpace(AsrModelPathBox.Text);
        CancelTranscriptionButton.IsEnabled = !_isClosing && !_closePending && _transcriptionCancellation is { IsCancellationRequested: false };
        TranscriptsGrid.IsEnabled = _editorEnabled && !_restoringPlan;
        AddTranscriptSubtitlesButton.IsEnabled = idle && TranscriptsGrid.SelectedItems.Count > 0;
    }

    private void ClearTranscript(string status)
    {
        _transcriptionCancellation?.Cancel();
        TranscriptsGrid.ItemsSource = null;
        TranscriptCountText.Text = "未载入转写";
        TranscriptionStatusText.Text = status;
        UpdateTranscriptionControls();
    }

    private void AsrConfig_TextChanged(object sender, TextChangedEventArgs e)
    {
        _asrConfigRevision++;
        if (ReferenceEquals(sender, AsrModelPathBox)) InvalidateModelInspection();
        if (TranscriptsGrid is not null) ClearTranscript("选择分析轨后可使用当前设置转写。");
    }

    private void ChooseAsrModel_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new OpenFolderDialog { Title = "选择 faster-whisper 本地模型目录" };
        if (Directory.Exists(AsrModelPathBox.Text.Trim())) dialog.InitialDirectory = AsrModelPathBox.Text.Trim();
        if (dialog.ShowDialog(this) == true) AsrModelPathBox.Text = dialog.FolderName;
    }

    private void ChooseAsrPython_Click(object sender, RoutedEventArgs e)
    {
        var dialog = NewExecutableDialog("选择 Python 解释器", "python.exe");
        if (dialog.ShowDialog(this) == true) AsrPythonPathBox.Text = dialog.FileName;
    }

    private async Task RestoreAsrSettingsAsync(int revision)
    {
        try
        {
            var result = await RunCliAsync(["get-asr-config", "--json"], CancellationToken.None);
            if (_asrConfigRevision != revision || _transcriptionCancellation is not null || _savingAsrConfig || _isClosing) return;
            using var doc = ParseLastJson(result);
            if (result.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement) || FindObject(doc.RootElement, "asrConfig") is not { } config)
                throw new InvalidDataException("未能读取模型与解释器配置");
            AsrModelPathBox.Text = FindString(config, "modelDirectory") ?? string.Empty;
            AsrPythonPathBox.Text = FindString(config, "pythonPath") ?? "python";
        }
        catch (Exception ex)
        {
            if (!_isClosing) TranscriptionStatusText.Text = $"读取转写设置失败：{ex.Message}";
        }
    }

    private async void SaveAsrConfig_Click(object sender, RoutedEventArgs e)
    {
        if (_savingAsrConfig || _transcriptionCancellation is not null) return;
        _savingAsrConfig = true;
        UpdateTranscriptionControls();
        try
        {
            var result = await RunCliAsync(["set-asr-config", "--model-dir", AsrModelPathBox.Text.Trim(),
                "--python", AsrPythonPathBox.Text.Trim(), "--json"], CancellationToken.None);
            if (_isClosing || _closePending) return;
            using var doc = ParseLastJson(result);
            if (result.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
                ShowCliFailure("保存转写设置失败", result, doc);
            else TranscriptionStatusText.Text = "已保存模型与解释器设置。";
        }
        catch (Exception ex) { if (!_isClosing && !_closePending) ShowError("保存转写设置失败", ex.Message); }
        finally { _savingAsrConfig = false; UpdateTranscriptionControls(); }
    }

    private async void Transcribe_Click(object sender, RoutedEventArgs e) => await StartTranscriptionAsync(cacheOnly: false);

    private async Task StartTranscriptionAsync(bool cacheOnly)
    {
        if (_soundCancellation is not null || _transcriptionCancellation is not null || (!_editorEnabled && !cacheOnly) || _isClosing || _closePending || _isImporting
            || _activeExportTask is { IsCompleted: false } || (_restoringPlan && !cacheOnly)) return;
        var source = _sourcePath;
        var track = AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected);
        var model = AsrModelPathBox.Text.Trim();
        if (source is null || track is null || model.Length == 0)
        {
            TranscriptionStatusText.Text = "导入有音轨的素材，选择分析轨和本地语音模型后可载入转写。";
            return;
        }

        using var session = new CancellationTokenSource();
        _transcriptionCancellation = session;
        UpdateTranscriptionControls();
        TranscriptionProgress.Value = 0;
        TranscriptionProgress.Visibility = Visibility.Visible;
        TranscriptionStatusText.Text = cacheOnly ? "正在读取已有转写…" : $"正在准备 A{track.Number} 的本地转写…";
        var arguments = WithToolPaths(["transcribe", "--input", source, "--stream-index", track.StreamIndex.ToString(CultureInfo.InvariantCulture),
                                     "--language", "zh", "--model-dir", model, "--python", AsrPythonPathBox.Text.Trim(), "--json"]);
        if (cacheOnly) arguments.Add("--cache-only");
        try
        {
            _activeTranscriptionTask = RunTranscriptionAsync(arguments, cacheOnly, session);
            await _activeTranscriptionTask;
        }
        finally
        {
            _activeTranscriptionTask = null;
            _transcriptionCancellation = null;
            TranscriptionProgress.Visibility = Visibility.Collapsed;
            UpdateTranscriptionControls();
        }
    }

    private async Task RunTranscriptionAsync(List<string> arguments, bool cacheOnly, CancellationTokenSource session)
    {
        var token = session.Token;
        try
        {
            // Publish the task handle before draft saving, cancellation, or modal error handling.
            await Task.Yield();
            token.ThrowIfCancellationRequested();
            if (!cacheOnly && !await SaveDraftQuietlyAsync(token)) throw new IOException("无法保存任务草稿，请检查 SQLite 状态目录。");
            token.ThrowIfCancellationRequested();
            if (_jobId is { } id) arguments.AddRange(["--job-id", id]);
            var response = await RunCliAsync(arguments, token, line =>
            {
                if (ReferenceEquals(_transcriptionCancellation, session) && !token.IsCancellationRequested)
                    HandleTranscriptionProgressLine(line);
            });
            token.ThrowIfCancellationRequested();
            using var doc = ParseLastJson(response);
            if (response.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
            {
                var error = doc is null ? null : FindObject(doc.RootElement, "error");
                throw new InvalidDataException(error is { } detail ? FindString(detail, "message") : "Rust 核心没有返回有效结果。");
            }
            if (cacheOnly && FindBoolean(doc.RootElement, "cached") == false)
            {
                TranscriptionStatusText.Text = "当前素材、分析轨和模型没有可用转写。可点击“转写分析轨”开始。";
                return;
            }
            var path = FindString(doc.RootElement, "transcriptPath") ?? throw new InvalidDataException("缺少转写文件路径。");
            var evidence = await TranscriptReader.ReadAsync(path, token);
            token.ThrowIfCancellationRequested();
            TranscriptsGrid.ItemsSource = evidence.Rows;
            var cached = FindBoolean(doc.RootElement, "cached") == true;
            TranscriptCountText.Text = $"{evidence.Rows.Length} 段 · {(cached ? "已复用缓存" : "转写完成")}";
            TranscriptionStatusText.Text = evidence.Rows.Length == 0 ? "没有识别到语音，可更换分析轨或手动添加字幕。"
                : $"{evidence.Language} · 双击片段定位到源视频，选中后可加入字幕。";
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { }
        catch (Exception ex)
        {
            if (token.IsCancellationRequested || _isClosing || _closePending) return;
            TranscriptionStatusText.Text = cacheOnly ? $"已有转写暂不可用：{ex.Message}" : $"转写失败：{ex.Message}";
        }
    }

    private void HandleTranscriptionProgressLine(string line)
    {
        try
        {
            using var doc = JsonDocument.Parse(line);
            if (FindString(doc.RootElement, "event") != "progress") return;
            if (FindDouble(doc.RootElement, "progress") is { } value)
                TranscriptionProgress.Value = Math.Max(TranscriptionProgress.Value, Math.Clamp(value * 100, 0, 100));
            TranscriptionStatusText.Text = FindString(doc.RootElement, "message") ?? "正在识别…";
        }
        catch (JsonException) { }
    }

    private async Task StopTranscriptionAsync()
    {
        _transcriptionCancellation?.Cancel();
        if (_activeTranscriptionTask is { } task) await task;
    }

    private async void CancelTranscription_Click(object sender, RoutedEventArgs e)
    {
        var session = _transcriptionCancellation;
        if (session is null) return;
        CancelTranscriptionButton.IsEnabled = false;
        TranscriptionStatusText.Text = "正在停止转写…";
        var revision = _asrConfigRevision;
        var track = AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected);
        var source = _sourcePath;
        await StopTranscriptionAsync();
        if (!_isClosing && !_isImporting && !_restoringPlan && _asrConfigRevision == revision && _sourcePath == source
            && track?.IsAnalysisSelected == true && (_transcriptionCancellation is null || ReferenceEquals(_transcriptionCancellation, session)))
            TranscriptionStatusText.Text = "转写已停止，可重新提交。";
    }

    private void TranscriptsGrid_SelectionChanged(object sender, SelectionChangedEventArgs e) => UpdateTranscriptionControls();

    private void TranscriptsGrid_MouseDoubleClick(object sender, MouseButtonEventArgs e)
    {
        if (e.OriginalSource is DependencyObject target && ItemsControl.ContainerFromElement(TranscriptsGrid, target) is DataGridRow { Item: TranscriptSegmentDraft row })
            SeekTranscript(row);
    }

    private void TranscriptsGrid_PreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key != Key.Enter || TranscriptsGrid.SelectedItem is not TranscriptSegmentDraft row) return;
        e.Handled = true;
        SeekTranscript(row);
    }

    private void SeekTranscript(TranscriptSegmentDraft row)
    {
        SeekSlider.Value = Math.Clamp(row.StartSeconds, 0, SeekSlider.Maximum);
        SetStatus($"已定位到源视频 {FormatClock(row.StartSeconds)}");
    }

    private async void AddTranscriptSubtitles_Click(object sender, RoutedEventArgs e)
    {
        if (!AddTranscriptSubtitlesButton.IsEnabled) return;
        CommitGridEdits();
        var existing = Subtitles.Select(s => (s.StartSeconds, s.EndSeconds, s.Text)).ToHashSet();
        var edges = Keeps.SelectMany(k => new[] { k.StartSeconds, k.EndSeconds })
            .Concat(_manualLocks.SelectMany(k => new[] { k.StartSeconds, k.EndSeconds }))
            .Select(seconds => (long)Math.Round(seconds * 1000)).Distinct().Order().ToArray();
        var additions = TranscriptsGrid.SelectedItems.OfType<TranscriptSegmentDraft>()
            .Where(s => !existing.Contains((s.StartSeconds, s.EndSeconds, s.Text)))
            .SelectMany(s => CaptionBreaker.Split(s, edges))
            .Where(s => existing.Add((s.StartSeconds, s.EndSeconds, s.Text)))
            .Select(s => new SubtitleDraft { StartSeconds = s.StartSeconds, EndSeconds = s.EndSeconds, Text = s.Text, Words = s.Words }).ToArray();
        if (additions.Length > 0)
        {
            Subtitles.ReplaceAll(Subtitles.Concat(additions).OrderBy(s => s.StartSeconds).ThenBy(s => s.EndSeconds).ToArray());
        }
        TranscriptsGrid.SelectedItems.Clear();
        SetStatus(additions.Length == 0 ? "选中片段已在字幕列表中" : $"已加入 {additions.Length} 条字幕，可复听并调整。");
        if (additions.Length > 0) await SaveDraftQuietlyAsync();
    }
}
