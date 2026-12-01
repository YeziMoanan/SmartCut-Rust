using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private CancellationTokenSource? _soundCancellation;
    private Task? _soundTask;
    private int _soundGeneration;

    private void UpdateSoundControls()
    {
        if (SoundGrid is null) return;
        var idle = _editorEnabled && !_closePending && !_isClosing && !_isImporting && !_restoringPlan
                   && _activeExportTask is not { IsCompleted: false } && _soundCancellation is null;
        AnalyzeSoundButton.IsEnabled = idle && _transcriptionCancellation is null && AudioTracks.Any(t => t.IsAnalysisSelected);
        CancelSoundButton.IsEnabled = !_closePending && !_isClosing && _soundCancellation is { IsCancellationRequested: false };
        LocateSoundButton.IsEnabled = ListenSoundButton.IsEnabled = idle && SoundGrid.SelectedItem is SoundInterval;
    }

    private void ClearSoundEvidence()
    {
        ++_soundGeneration;
        _soundCancellation?.Cancel();
        SoundGrid.ItemsSource = null;
        SoundGrid.Visibility = Visibility.Collapsed;
        SoundStatus.Text = "可分析当前音轨的音量区间。";
        UpdateSoundControls();
    }

    private async void AnalyzeSound_Click(object sender, RoutedEventArgs e)
    {
        if (!AnalyzeSoundButton.IsEnabled || _sourcePath is not { } source
            || AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected) is not { } track) return;
        ClearSoundEvidence();
        var generation = _soundGeneration;
        using var session = new CancellationTokenSource();
        _soundCancellation = session;
        UpdateTranscriptionControls();
        SoundStatus.Text = $"正在分析 A{track.Number} 的声音区间…";
        try
        {
            _soundTask = ReadSoundEvidenceAsync(source, track, generation, session.Token);
            await _soundTask;
        }
        finally
        {
            _soundTask = null;
            _soundCancellation = null;
            UpdateTranscriptionControls();
        }
    }

    private async Task ReadSoundEvidenceAsync(string source, AudioTrackDraft track, int generation, CancellationToken token)
    {
        try
        {
            await Task.Yield();
            token.ThrowIfCancellationRequested();
            var arguments = WithToolPaths(["analyze-audio", "--input", source, "--stream-index",
                track.StreamIndex.ToString(CultureInfo.InvariantCulture), "--threshold-db", "-45", "--minimum-ms", "500", "--json"]);
            if (!TryGetCli(out var cli)) throw new FileNotFoundException("找不到 Rust 核心，请先构建 smartcut-cli。");
            // Avoid queuing a UI callback for the potentially large JSON evidence line.
            var result = await new CliClient(cli).RunAsync(arguments, null, null, token);
            token.ThrowIfCancellationRequested();
            var rows = await Task.Run(() => ParseSoundResult(result, track.StreamIndex, token), token);
            token.ThrowIfCancellationRequested();
            if (generation != _soundGeneration || _sourcePath != source || !track.IsAnalysisSelected) return;
            SoundGrid.ItemsSource = rows;
            SoundGrid.Visibility = rows.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
            SoundStatus.Text = $"A{track.Number} · {rows.Length} 个区间 · 请选择区间定位或试听。音量不能判断内容是否有用。";
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            if (generation == _soundGeneration && !_closePending && !_isClosing)
                SoundStatus.Text = "声音分析已停止，可重新开始。";
        }
        catch (Exception ex)
        {
            if (generation == _soundGeneration && !token.IsCancellationRequested && !_isClosing)
                SoundStatus.Text = $"无法分析当前音轨：{LimitText(ex.Message, 200)}";
        }
    }

    private static SoundInterval[] ParseSoundResult(CliResult result, uint streamIndex, CancellationToken token)
    {
        var line = result.LastJsonLine;
        if (string.IsNullOrEmpty(line) || line.Length > 32 * 1024 * 1024)
            throw new InvalidDataException("声音分析结果为空或过大。");
        using var doc = JsonDocument.Parse(line);
        var root = doc.RootElement;
        if (result.ExitCode != 0 || !ReadOk(root))
            throw new InvalidDataException(FindObject(root, "error") is { } error ? FindString(error, "message") : "Rust 声音分析失败。");
        var data = root.GetProperty("analysis");
        if (data.GetProperty("streamIndex").GetUInt32() != streamIndex) throw new InvalidDataException("音轨索引与分析请求不符。");
        var duration = data.GetProperty("durationMs").GetInt64();
        var items = data.GetProperty("intervals");
        var count = items.GetArrayLength();
        if (duration <= 0 || count > 200_000) throw new InvalidDataException("结果时长或区间数量无效。");
        var spans = new SoundInterval[count];
        long previous = 0;
        var index = 0;
        foreach (var item in items.EnumerateArray())
        {
            token.ThrowIfCancellationRequested();
            var start = item.GetProperty("startMs").GetInt64();
            var end = item.GetProperty("endMs").GetInt64();
            if (start < previous || end <= start || end > duration) throw new InvalidDataException("声音区间超出素材或顺序错误。");
            var quiet = item.GetProperty("kind").GetString() switch
            {
                "silence" => true,
                "activity" => false,
                _ => throw new InvalidDataException("未知声音区间类型。"),
            };
            spans[index++] = new SoundInterval(start, end, quiet);
            previous = end;
        }
        return spans;
    }

    private async Task StopSoundAnalysisAsync()
    {
        _soundCancellation?.Cancel();
        if (_soundTask is { } task) await task;
    }

    private void CancelSound_Click(object sender, RoutedEventArgs e)
    {
        _soundCancellation?.Cancel();
        CancelSoundButton.IsEnabled = false;
        SoundStatus.Text = "正在停止声音分析…";
    }

    private void SoundGrid_SelectionChanged(object sender, SelectionChangedEventArgs e) => UpdateSoundControls();

    private void LocateSound_Click(object sender, RoutedEventArgs e)
    {
        if (SoundGrid.SelectedItem is not SoundInterval span) return;
        SeekSlider.Value = Math.Clamp(span.StartSeconds, 0, SeekSlider.Maximum);
        SetStatus($"已定位到源视频 {FormatClock(span.StartSeconds)}");
    }

    private async void ListenSound_Click(object sender, RoutedEventArgs e)
    {
        if (SoundGrid.SelectedItem is not SoundInterval span || AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected) is not { } track) return;
        SeekSlider.Value = Math.Clamp(span.StartSeconds, 0, SeekSlider.Maximum);
        await PreviewAudioTrackAsync(track, span.StartMs, Math.Min(5000, span.EndMs - span.StartMs));
    }

    private sealed record SoundInterval(long StartMs, long EndMs, bool IsQuiet)
    {
        public string Label => IsQuiet ? "低音量" : "有声音";
        public double StartSeconds => StartMs / 1000d;
        public double EndSeconds => EndMs / 1000d;
    }
}
