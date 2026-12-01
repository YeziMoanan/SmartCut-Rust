using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private SuggestionReply? _candidate;
    private KeepDto[]? _undoKeeps;
    private CandidateInputs? _candidateInputs;
    private CancellationTokenSource? _calculatingCandidate;
    private bool _suggestionInitialized;
    private bool _replacingKeeps;
    private bool _savingCandidate;

    private sealed record CandidateInputs(string? Source, AudioTrackDraft? Track,
        TranscriptSegmentDraft[]? Speech, SoundInterval[]? Sound);

    private CandidateInputs CurrentCandidateInputs() => new(_sourcePath,
        AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected), TranscriptsGrid.ItemsSource as TranscriptSegmentDraft[],
        SoundGrid.ItemsSource as SoundInterval[]);

    private void InitializeSuggestions()
    {
        _suggestionInitialized = true;
        CandidateCard.CandidatePercent.ValueChanged += (_, _) => CandidateOptionsChanged();
        CandidateCard.AllowQuietCuts.Checked += (_, _) => CandidateOptionsChanged();
        CandidateCard.AllowQuietCuts.Unchecked += (_, _) => CandidateOptionsChanged();
        CandidateCard.ProtectSelectedKeeps.Checked += (_, _) => CandidateOptionsChanged();
        CandidateCard.ProtectSelectedKeeps.Unchecked += (_, _) => CandidateOptionsChanged();
        KeepGrid.SelectionChanged += (_, _) => { if (!_replacingKeeps && CandidateCard.ProtectSelectedKeeps.IsChecked == true) CandidateOptionsChanged(); };
        KeepGrid.BeginningEdit += (_, _) => KeepPlanChanged();
        Keeps.CollectionChanged += (_, _) => KeepPlanChanged();
        CandidateCard.CandidateGrid.MouseDoubleClick += (_, e) =>
        {
            if (e.OriginalSource is DependencyObject element && ItemsControl.ContainerFromElement(CandidateCard.CandidateGrid, element) is DataGridRow { Item: CandidateSpan span })
                SeekCandidate(span);
        };
        CandidateCard.CandidateGrid.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != Key.Enter || CandidateCard.CandidateGrid.SelectedItem is not CandidateSpan span) return;
            e.Handled = true;
            SeekCandidate(span);
        };
        CandidateCard.PreviewCandidateButton.Click += PreviewCandidate_Click;
        CandidateCard.ApplyCandidateButton.Click += (_, _) => ChangeCandidateKeeps(false);
        CandidateCard.UndoCandidateButton.Click += (_, _) => ChangeCandidateKeeps(true);
        Closed += (_, _) => _calculatingCandidate?.Cancel();
        UpdateCandidateControls();
    }

    private void SeekCandidate(CandidateSpan span)
    {
        UpdateCandidateControls();
        if (_candidate is null || !CandidateCard.ApplyCandidateButton.IsEnabled) return;
        SeekSlider.Value = Math.Clamp(span.StartSeconds, 0, SeekSlider.Maximum);
        SetStatus($"已定位到候选起点 {FormatClock(span.StartSeconds)}");
    }

    private void DropCandidate(string reason, bool dropUndo)
    {
        if (dropUndo) _undoKeeps = null;
        if (_candidate is not null || _calculatingCandidate is not null)
            CandidateCard.CandidateStatus.Text = reason;
        _calculatingCandidate?.Cancel();
        _candidate = null;
        CandidateCard.CandidateGrid.ItemsSource = null;
        CandidateCard.CandidateGrid.Visibility = Visibility.Collapsed;
    }

    private void CandidateOptionsChanged()
    {
        if (!_suggestionInitialized || _replacingKeeps) return;
        DropCandidate("候选条件已变化，请重新生成预览。", false);
        UpdateCandidateControls();
    }

    private void KeepPlanChanged()
    {
        if (!_suggestionInitialized || _replacingKeeps) return;
        var hadUndo = _undoKeeps is not null;
        DropCandidate("保留区间已变化，请重新生成预览。", true);
        if (hadUndo) CandidateCard.CandidateStatus.Text = "保留区间已重新编辑，旧的撤销记录已清除。";
        UpdateCandidateControls();
    }

    private void UpdateCandidateControls()
    {
        if (!_suggestionInitialized) return;
        var context = CurrentCandidateInputs();
        if (_candidateInputs != context)
        {
            var changedTrack = _candidateInputs?.Source != context.Source || _candidateInputs?.Track != context.Track;
            DropCandidate("素材、分析轨或证据已变化，请重新生成预览。", changedTrack);
            _candidateInputs = context;
            if (changedTrack)
            {
                CandidateCard.AllowQuietCuts.IsChecked = false;
                CandidateCard.ProtectSelectedKeeps.IsChecked = false;
                CandidateCard.CandidateStatus.Text = "转写当前分析轨后可生成候选。";
            }
        }
        var editorIdle = _editorEnabled && !_isClosing && !_closePending && !_restoringPlan && !_isImporting
                      && _transcriptionCancellation is null && _soundCancellation is null && _activeExportTask is not { IsCompleted: false };
        var idle = editorIdle && !_savingCandidate && _calculatingCandidate is null;
        CandidateCard.CandidatePercentLabel.Text = $"{CandidateCard.CandidatePercent.Value:F0}%";
        CandidateCard.CandidatePercent.IsEnabled = CandidateCard.ProtectSelectedKeeps.IsEnabled = idle;
        CandidateCard.AllowQuietCuts.IsEnabled = idle && (context.Sound is { Length: > 0 } || CandidateCard.AllowQuietCuts.IsChecked == true);
        CandidateCard.PreviewCandidateButton.IsEnabled = idle && context.Speech is { Length: > 0 } &&
            (CandidateCard.ProtectSelectedKeeps.IsChecked != true || KeepGrid.SelectedItems.Count > 0) &&
            (CandidateCard.AllowQuietCuts.IsChecked != true || context.Sound is { Length: > 0 });
        CandidateCard.ApplyCandidateButton.IsEnabled = idle && _candidate is not null;
        CandidateCard.UndoCandidateButton.IsEnabled = idle && _undoKeeps is not null;
    }

    private static long CandidateMs(double seconds) => checked((long)Math.Round(seconds * 1000, MidpointRounding.AwayFromZero));

    private async void PreviewCandidate_Click(object sender, RoutedEventArgs e)
    {
        if (!CandidateCard.PreviewCandidateButton.IsEnabled) return;
        CommitGridEdits();
        UpdateCandidateControls();
        if (!CandidateCard.PreviewCandidateButton.IsEnabled || _candidateInputs?.Speech is not { } speech) return;
        if (!TryGetCli(out var cli)) { CandidateCard.CandidateStatus.Text = "找不到 Rust 核心，请先构建 smartcut-cli。"; return; }
        var inputs = _candidateInputs;
        var quiet = CandidateCard.AllowQuietCuts.IsChecked == true ? inputs.Sound : null;
        var locked = CandidateCard.ProtectSelectedKeeps.IsChecked == true
            ? KeepGrid.SelectedItems.OfType<KeepSegment>().Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)).ToArray() : [];
        var percent = (int)Math.Round(CandidateCard.CandidatePercent.Value);
        var duration = _durationSeconds;
        DropCandidate("正在生成候选…", false);
        using var session = new CancellationTokenSource();
        _calculatingCandidate = session;
        UpdateCandidateControls();
        CandidateCard.CandidateStatus.Text = "正在根据当前证据生成预览…";
        try
        {
            var result = await Task.Run(() =>
            {
                session.Token.ThrowIfCancellationRequested();
                var req = new SuggestionRequest(CandidateMs(duration), percent,
                    speech.Select(r => new CandidateSpan(CandidateMs(r.StartSeconds), CandidateMs(r.EndSeconds))).ToArray(),
                    quiet?.Where(r => r.IsQuiet).Select(r => new CandidateSpan(r.StartMs, r.EndMs)).ToArray() ?? [],
                    locked.Select(r => new CandidateSpan(CandidateMs(r.StartSeconds), CandidateMs(r.EndSeconds))).ToArray());
                return SuggestionClient.PreviewAsync(cli, req, session.Token);
            }, session.Token);
            if (session.IsCancellationRequested || _isClosing || _closePending || inputs != CurrentCandidateInputs()) return;
            _candidate = result;
            CandidateCard.CandidateGrid.ItemsSource = result.Keep;
            CandidateCard.CandidateGrid.Visibility = Visibility.Visible;
            CandidateCard.CandidateStatus.Text = $"候选 {result.Keep.Length} 段，共 {FormatDuration(result.ActualMs / 1000d)}。" +
                $"有效时长 {FormatDuration(result.EffectiveMs / 1000d)}，目标 {FormatDuration(result.TargetMs / 1000d)}，" +
                $"保护 {FormatDuration(result.ProtectedMs / 1000d)}。{result.Reason}";
        }
        catch (OperationCanceledException) when (session.IsCancellationRequested) { }
        catch (Exception ex)
        {
            if (!session.IsCancellationRequested && !_isClosing) CandidateCard.CandidateStatus.Text = $"无法生成候选：{LimitText(ex.Message, 230)}";
        }
        finally
        {
            _calculatingCandidate = null;
            UpdateCandidateControls();
        }
    }

    private async void ChangeCandidateKeeps(bool undo)
    {
        CommitGridEdits();
        UpdateCandidateControls();
        if (undo ? !CandidateCard.UndoCandidateButton.IsEnabled : !CandidateCard.ApplyCandidateButton.IsEnabled) return;
        var inputs = _candidateInputs;
        var previous = Keeps.Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)).ToArray();
        var next = undo ? _undoKeeps! : _candidate!.Keep.Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)).ToArray();
        var nextRows = next.Select((k, i) => new KeepSegment { Number = i + 1, StartSeconds = k.StartSeconds, EndSeconds = k.EndSeconds }).ToArray();
        _savingCandidate = true;
        try
        {
            _replacingKeeps = true;
            try
            {
                Keeps.ReplaceAll(nextRows);
                RefreshKeepSummary();
            }
            finally { _replacingKeeps = false; }
            DropCandidate("保留区间已更新。", false);
            _undoKeeps = undo ? null : previous;
            UpdateCandidateControls();
            var saved = await SaveDraftQuietlyAsync();
            if (_isClosing || _closePending || inputs != CurrentCandidateInputs()) return;
            var action = undo ? "已恢复应用前的保留区间" : $"已应用 {next.Length} 个保留区间";
            CandidateCard.CandidateStatus.Text = saved ? action + "，草稿已保存。" : action + "，但草稿未写入数据库，请检查保存状态。";
        }
        catch (Exception ex)
        {
            if (!_isClosing) CandidateCard.CandidateStatus.Text = "未能更新保留区间：" + LimitText(ex.Message, 230);
        }
        finally
        {
            _savingCandidate = false;
            UpdateCandidateControls();
        }
    }
}
