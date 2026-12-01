using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private CancellationTokenSource? _preferenceSession;
    private TaskCompletionSource? _preferenceFinished;
    private string? _preferenceCandidate;
    private bool _preferenceActive;
    private (string Path, long Bytes, DateTime Time, string Hash)? _preferenceSource;

    private void InitializePreferences()
    {
        CandidateCard.PreferencePanel.Expanded += async (_, _) => await ManagePreferenceAsync("status");
        CandidateCard.PreferenceRefresh.Click += async (_, _) => await ManagePreferenceAsync("status");
        CandidateCard.PreferenceKeep.Click += async (_, _) => await ManagePreferenceAsync("keep");
        CandidateCard.PreferenceDrop.Click += async (_, _) => await ManagePreferenceAsync("drop");
        CandidateCard.PreferenceForget.Click += async (_, _) => await ManagePreferenceAsync("forget");
        CandidateCard.PreferenceTrain.Click += async (_, _) => await ManagePreferenceAsync("train");
        CandidateCard.PreferenceAdopt.Click += async (_, _) => await ManagePreferenceAsync("adopt");
        CandidateCard.PreferenceDisable.Click += async (_, _) => await ManagePreferenceAsync("disable");
        Closed += (_, _) => _preferenceSession?.Cancel();
    }

    private void UpdatePreferenceControls(bool idle)
    {
        var available = idle && _preferenceSession is null;
        var selected = available && TranscriptsGrid.SelectedItems.Count > 0;
        CandidateCard.PreferenceKeep.IsEnabled = CandidateCard.PreferenceDrop.IsEnabled = CandidateCard.PreferenceForget.IsEnabled = selected;
        CandidateCard.PreferenceRefresh.IsEnabled = CandidateCard.PreferenceTrain.IsEnabled = CandidateCard.PreferenceEvaluation.IsEnabled = available;
        CandidateCard.PreferenceAdopt.IsEnabled = available && _preferenceCandidate is not null;
        CandidateCard.PreferenceDisable.IsEnabled = available && _preferenceActive;
    }

    private async Task<JsonElement> PreferenceCommandAsync(List<string> args, CancellationToken token)
    {
        var r = await RunCliAsync(args, token);
        using var json = JsonDocument.Parse(r.LastJsonLine ?? throw new IOException("偏好操作没有返回结果。"));
        if (r.ExitCode != 0 || !ReadOk(json.RootElement))
            throw new InvalidDataException(json.RootElement.GetProperty("error").GetProperty("message").GetString());
        return json.RootElement.Clone();
    }

    private async Task<string> PreferenceSourceAsync(string source, CancellationToken token)
    {
        var info = new FileInfo(source);
        var size = info.Length;
        var modified = info.LastWriteTimeUtc;
        if (_preferenceSource is { } hit && (hit.Path, hit.Bytes, hit.Time) == (source, size, modified)) return hit.Hash;
        var result = await PreferenceCommandAsync(["suggest-plan", "--preference", "identify", "--source", source], token);
        info.Refresh();
        if (info.Length != size || info.LastWriteTimeUtc != modified) throw new IOException("素材在读取期间变化，请重新导入。");
        var id = result.GetProperty("source").GetString()!;
        _preferenceSource = (source, size, modified, id);
        return id;
    }

    private async Task ManagePreferenceAsync(string action)
    {
        if (_preferenceSession is not null || _isClosing || _closePending || _calculatingCandidate is not null) return;
        var marking = action is "keep" or "drop" or "forget";
        var selected = TranscriptsGrid.SelectedItems.OfType<TranscriptSegmentDraft>().ToArray();
        var current = CurrentCandidateInputs();
        var evaluation = CandidateCard.PreferenceEvaluation.IsChecked == true;
        if (marking && (selected.Length == 0 || current.Source is null || current.Track is null)) return;
        using var session = new CancellationTokenSource();
        _preferenceSession = session;
        _preferenceFinished = new(TaskCreationOptions.RunContinuationsAsynchronously);
        UpdateCandidateControls();
        string? temp = null;
        try
        {
            var args = new List<string> { "suggest-plan", "--preference", action is "keep" or "drop" ? "label" : action };
            if (marking)
            {
                CandidateCard.PreferenceStatus.Text = "正在识别素材并保存所选句段…";
                var id = await PreferenceSourceAsync(current.Source!, session.Token);
                if (current != CurrentCandidateInputs()) throw new IOException("素材或分析轨已更改，请重新选择标注。");
                var request = new { source = id, stream = current.Track!.StreamIndex, evaluation, keep = action == "keep",
                    rows = selected.Select(s => new { startMs = CandidateMs(s.StartSeconds), endMs = CandidateMs(s.EndSeconds), text = s.Text }) };
                temp = Path.Combine(Path.GetTempPath(), $"smartcut-reviewed-{Guid.NewGuid():N}.json");
                await using (var file = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None,4096,true))
                    await JsonSerializer.SerializeAsync(file, request, cancellationToken:session.Token);
                args.AddRange(["--request",temp]);
            }
            if (action == "adopt") args.AddRange(["--id", _preferenceCandidate ?? throw new IOException("请先训练并检查评估结果。")]);
            var result = await PreferenceCommandAsync(args, session.Token);
            session.Token.ThrowIfCancellationRequested();
            var candidate = result.GetProperty("candidate");
            var active = result.GetProperty("active");
            _preferenceCandidate = candidate.ValueKind == JsonValueKind.Object ? candidate.GetProperty("id").GetString() : null;
            _preferenceActive = active.ValueKind == JsonValueKind.Object;
            var counts = result.GetProperty("counts");
            var activeId = _preferenceActive ? active.GetProperty("id").GetString() : "未采用";
            var status = $"训练：保留 {counts[0][1]}，移除 {counts[0][0]}。评估：保留 {counts[1][1]}，移除 {counts[1][0]}。\n当前模型：{activeId}";
            if (_preferenceCandidate is not null)
            {
                var n = candidate.GetProperty("validation");
                var c = candidate.GetProperty("correct");
                status += $"\n评估 {_preferenceCandidate}：保留判对 {c[1]}/{n[1]}，移除判对 {c[0]}/{n[0]}。两类平均召回率 {candidate.GetProperty("balancedAccuracy").GetDouble():P0}。";
                status += $"\n来自 {candidate.GetProperty("validationSources")} 份独立评估素材，排除与训练台词重复的 {candidate.GetProperty("excludedTrainingTextMatches")} 条。";
            }
            CandidateCard.PreferenceStatus.Text = status;
            if (action == "adopt")
                CandidateCard.RankingMode.SelectedItem = CandidateCard.RankingMode.Items.OfType<ComboBoxItem>().First(i => Equals(i.Tag,"preference"));
            else if (!_preferenceActive && RankProvider == "preference") CandidateCard.RankingMode.SelectedIndex = 0;
            if (action is "adopt" or "disable" or "forget") CandidateOptionsChanged();
        }
        catch (OperationCanceledException) when (session.Token.IsCancellationRequested) { }
        catch (Exception ex) { CandidateCard.PreferenceStatus.Text = LimitText(ex.Message, 260); }
        finally
        {
            if (temp is not null) { try { File.Delete(temp); } catch (IOException) { } }
            _preferenceSession = null;
            _preferenceFinished?.TrySetResult();
            _preferenceFinished = null;
            if (!_isClosing) UpdateCandidateControls();
        }
    }
}
