using System.Windows;
using System.Text;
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
    private TaskCompletionSource? _candidateFinished;
    private (RankingIdentity Key, RankResult Result)? _rankCache;
    private sealed record RankingIdentity(TranscriptSegmentDraft[] Speech, string Provider, string Python, string Model, string Endpoint, string ModelSignature);
    private (string Source, long Size, long Modified, long Duration, ReviewScene[] Scenes)? _sceneCache;
    private sealed record ReviewScene(long TimeMs, long StartMs, long EndMs, int ChangePercent)
    {
        public string Label => $"{FormatClock(TimeMs / 1000d)} · 画面变化 {ChangePercent}% · 保护 {StartMs/1000d:F2}–{EndMs/1000d:F2} 秒";
    }

    private async Task StopCandidateAsync()
    {
        _calculatingCandidate?.Cancel();
        _preferenceSession?.Cancel();
        if (_candidateFinished is { } finished) await finished.Task;
        if (_preferenceFinished is { } preference) await preference.Task;
    }

    private sealed record CandidateInputs(string? Source, AudioTrackDraft? Track,
        TranscriptSegmentDraft[]? Speech, SoundInterval[]? Sound);

    private CandidateInputs CurrentCandidateInputs() => new(_sourcePath,
        AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected), TranscriptsGrid.ItemsSource as TranscriptSegmentDraft[],
        SoundGrid.ItemsSource as SoundInterval[]);

    private void InitializeSuggestions()
    {
        _suggestionInitialized = true;
        InitializeTerms();
        InitializePreferences();
        InitializeCutReview();
        CandidateCard.GameMode.Checked += (_, _) => CandidateOptionsChanged();
        CandidateCard.GameMode.Unchecked += (_, _) => CandidateOptionsChanged();
        CandidateCard.SceneRows.SelectionChanged += (_, _) =>
        {
            if (CandidateCard.SceneRows.SelectedItem is ReviewScene hit)
                SeekSlider.Value = Math.Clamp(hit.TimeMs / 1000d, 0, SeekSlider.Maximum);
        };
        CandidateCard.RankingMode.SelectionChanged += (_, _) => ConfigureRanking();
        CandidateCard.RankEndpoint.TextChanged += (_, _) => { CandidateCard.RankKey.Clear(); CandidateOptionsChanged(); };
        CandidateCard.RankModelDir.TextChanged += (_, _) => CandidateOptionsChanged();
        CandidateCard.RankModelId.TextChanged += (_, _) => CandidateOptionsChanged();
        CandidateCard.RankPython.TextChanged += (_, _) => CandidateOptionsChanged();
        CandidateCard.BrowseRankModel.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFolderDialog { Title = "选择包含单个受支持 Qwen GGUF 文件的目录" };
            if (dialog.ShowDialog(this) == true) CandidateCard.RankModelDir.Text = dialog.FolderName;
        };
        CandidateCard.CancelCandidateButton.Click += (_, _) =>
        {
            _calculatingCandidate?.Cancel();
            CandidateCard.CandidateStatus.Text = "正在停止排序…";
        };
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

    private string RankProvider => (CandidateCard.RankingMode.SelectedItem as ComboBoxItem)?.Tag as string ?? "rule";

    private void ConfigureRanking()
    {
        var provider = RankProvider;
        CandidateCard.RankingSettings.Visibility = provider is "rule" or "preference" ? Visibility.Collapsed : Visibility.Visible;
        CandidateCard.LocalRankSettings.Visibility = provider == "local" ? Visibility.Visible : Visibility.Collapsed;
        CandidateCard.CloudRankSettings.Visibility = provider is "local" or "rule" ? Visibility.Collapsed : Visibility.Visible;
        CandidateCard.RankKey.Clear();
        CandidateCard.RankModelId.Clear();
        CandidateCard.RankEndpoint.Text = provider switch
        {
            "openai" => "https://api.openai.com/v1/chat/completions",
            "claude" => "https://api.anthropic.com/v1/messages",
            "gemini" => "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent",
            _ => ""
        };
        CandidateOptionsChanged();
    }

    private bool ConfirmRanking(string endpoint, string model, RankSentence[] sentences)
    {
        var content = new DockPanel { Margin = new Thickness(18) };
        var header = new TextBlock { Text = $"发送至 {endpoint}\n模型 {model}\n以下 {sentences.Length} 条原文和 ID 将用于语义排序。",
            TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10) };
        DockPanel.SetDock(header, Dock.Top);
        content.Children.Add(header);
        var actions = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 12, 0, 0) };
        DockPanel.SetDock(actions, Dock.Bottom);
        content.Children.Add(actions);
        var dialog = new Window { Title = "确认发送转写文字", Width = 550, Height = 440, Owner = this,
            WindowStartupLocation = WindowStartupLocation.CenterOwner, Content = content };
        var cancel = new Button { Content = "取消", IsCancel = true, Style = (Style)FindResource("ActionButton") };
        var send = new Button { Content = "发送并生成候选", Style = (Style)FindResource("PrimaryButton"), Margin = new Thickness(8,0,0,0) };
        send.Click += (_, _) => dialog.DialogResult = true;
        actions.Children.Add(cancel); actions.Children.Add(send);
        content.Children.Add(new TextBox { Text = string.Join("\n", sentences.Select(s => $"{s.Id}　{s.Text}")),
            IsReadOnly = true, TextWrapping = TextWrapping.Wrap, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        return dialog.ShowDialog() == true;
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
        _candidateEvidence = null;
        CandidateCard.RankReasons.ItemsSource = null;
        CandidateCard.RankReview.Visibility = Visibility.Collapsed;
        CandidateCard.SceneReview.Visibility = Visibility.Collapsed;
        CandidateCard.SceneRows.ItemsSource = null;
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
        _undoEvidence = null;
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
            if (_candidateInputs?.Speech != context.Speech || changedTrack) _rankCache = null;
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
        var idle = editorIdle && !_readingInitialTools && _environmentCancellation is null && !_savingCandidate && _calculatingCandidate is null && _preferenceSession is null;
        UpdateCutReview(idle);
        UpdateTermsControls(idle);
        UpdatePreferenceControls(idle);
        CandidateCard.GameMode.IsEnabled = idle;
        CandidateCard.RankingMode.IsEnabled = CandidateCard.RankingSettings.IsEnabled = idle;
        CandidateCard.CancelCandidateButton.Visibility = _calculatingCandidate is null ? Visibility.Collapsed : Visibility.Visible;
        CandidateCard.CandidatePercentLabel.Text = $"{CandidateCard.CandidatePercent.Value:F0}%";
        CandidateCard.CandidatePercent.IsEnabled = CandidateCard.ProtectSelectedKeeps.IsEnabled = idle;
        CandidateCard.AllowQuietCuts.IsEnabled = idle && (context.Sound is { Length: > 0 } || CandidateCard.AllowQuietCuts.IsChecked == true);
        CandidateCard.PreviewCandidateButton.IsEnabled = idle && context.Source is not null &&
            (SelectedAuxiliary is null || context.Sound is { Length: > 0 }) &&
            (context.Speech is { Length: > 0 } || (CandidateCard.GameMode.IsChecked == true && RankProvider == "rule")) &&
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
        if (!CandidateCard.PreviewCandidateButton.IsEnabled || _candidateInputs?.Source is not { } source) return;
        var speech = _candidateInputs.Speech ?? [];
        var gameMode = CandidateCard.GameMode.IsChecked == true;
        if (!TryGetCli(out var cli)) { CandidateCard.CandidateStatus.Text = "找不到 Rust 核心，请先构建 smartcut-cli。"; return; }
        var inputs = _candidateInputs;
        var quiet = CandidateCard.AllowQuietCuts.IsChecked == true ? inputs.Sound : null;
        var selected = CandidateCard.ProtectSelectedKeeps.IsChecked == true
            ? KeepGrid.SelectedItems.OfType<KeepSegment>().Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)) : [];
        var locked = _manualLocks.Concat(selected).ToArray();
        var percent = (int)Math.Round(CandidateCard.CandidatePercent.Value);
        var duration = _durationSeconds;
        var provider = RankProvider;
        var remote = provider is "openai" or "gemini" or "claude";
        RankRequest? ranking = null;
        RankResult? cachedRanking = null;
        RankingIdentity? rankIdentity = null;
        var python = CandidateCard.RankPython.Text.Trim();
        var key = "";
        if (provider == "preference")
        {
            var sentences = speech.Select((row, id) => new RankSentence(id, row.Text)).ToArray();
            ranking = new RankRequest(provider, "", "", "", false, sentences);
        }
        else if (provider != "rule")
        {
            var model = CandidateCard.RankModelId.Text.Trim();
            var directory = CandidateCard.RankModelDir.Text.Trim();
            var endpoint = CandidateCard.RankEndpoint.Text.Trim();
            if (speech.Length > 5000 || speech.Any(s => s.Text.EnumerateRunes().Count() > 300))
            { CandidateCard.CandidateStatus.Text = "模型排序支持最多 5000 句，每句最多 300 字。可选择按源时间生成候选。"; return; }
            if (string.IsNullOrEmpty(python) || (remote ? string.IsNullOrEmpty(model) : !System.IO.Directory.Exists(directory)))
            { CandidateCard.CandidateStatus.Text = "请先填写排序用 Python 解释器和模型。"; return; }
            if (remote && (!Uri.TryCreate(endpoint.Replace("{model}", Uri.EscapeDataString(model)), UriKind.Absolute, out var uri)
                || (uri.Scheme != Uri.UriSchemeHttps && !(uri.Scheme == Uri.UriSchemeHttp && uri.IsLoopback))
                || uri.Query.Length != 0 || uri.Fragment.Length != 0 || uri.UserInfo.Length != 0))
            { CandidateCard.CandidateStatus.Text = "请填写完整 HTTPS 接口地址，自建回环服务也可使用 HTTP。"; return; }
            string signature;
            try
            {
                signature = remote ? "" : string.Join("|", System.IO.Directory.EnumerateFiles(directory,"*.gguf").Take(2)
                    .Select(p => new System.IO.FileInfo(p)).Select(f=>$"{f.FullName}/{f.Length}/{f.LastWriteTimeUtc.Ticks}"));
            }
            catch (Exception ex) { CandidateCard.CandidateStatus.Text = LimitText(ex.Message,180); return; }
            rankIdentity = new RankingIdentity(speech,provider,python, model,endpoint,signature);
            if (_rankCache is { } hit && hit.Key == rankIdentity) cachedRanking = hit.Result;
            else
            {
                var sentences = speech.Select((row, id) => new RankSentence(id, row.Text)).ToArray();
                if (remote && !ConfirmRanking(endpoint.Replace("{model}", Uri.EscapeDataString(model)), model, sentences)) return;
                if (remote) { key = CandidateCard.RankKey.Password; CandidateCard.RankKey.Clear(); }
                ranking = new RankRequest(provider, remote ? "" : directory, model, endpoint, remote, sentences);
            }
        }
        DropCandidate("正在生成候选…", false);
        using var session = new CancellationTokenSource();
        _calculatingCandidate = session;
        _candidateFinished = new(TaskCreationOptions.RunContinuationsAsynchronously);
        UpdateCandidateControls();
        CandidateCard.CandidateStatus.Text = "正在根据当前证据生成预览…";
        try
        {
            ReviewScene[] scenes = [];
            if (gameMode)
            {
                CandidateCard.CandidateStatus.Text = "正在分析游戏画面…";
                scenes = await ReadScenesAsync(source, CandidateMs(duration), session.Token);
            }
            var result = await Task.Run(() =>
            {
                session.Token.ThrowIfCancellationRequested();
                var req = new SuggestionRequest(CandidateMs(duration), percent,
                    speech.Select(r => new CandidateSpan(CandidateMs(r.StartSeconds), CandidateMs(r.EndSeconds))).ToArray(),
                    quiet?.Where(r => r.IsQuiet).Select(r => new CandidateSpan(r.StartMs, r.EndMs)).ToArray() ?? [],
                    locked.Select(r => new CandidateSpan(CandidateMs(r.StartSeconds), CandidateMs(r.EndSeconds)))
                        .Concat((inputs.Sound ?? []).Where(row => row.IsAuxiliary).Select(row => new CandidateSpan(row.StartMs, row.EndMs)))
                        .Concat(scenes.Select(s => new CandidateSpan(s.StartMs,s.EndMs))).ToArray(), ranking, gameMode, cachedRanking);
                return SuggestionClient.PreviewAsync(cli, req, python, key, session.Token);
            }, session.Token);
            if (session.IsCancellationRequested || _isClosing || _closePending || inputs != CurrentCandidateInputs()) return;
            var job = _jobId ??= Guid.NewGuid().ToString("N");
            var stream = inputs.Track?.StreamIndex;
            var evidence = await Task.Run(() => FreezeEvidence(job, source, stream, provider,
                gameMode, result, speech, scenes, locked, inputs.Sound ?? []), session.Token);
            if (session.IsCancellationRequested || _isClosing || _closePending || inputs != CurrentCandidateInputs()) return;
            _candidateEvidence = evidence;
            _candidate = result;
            CandidateCard.CandidateGrid.ItemsSource = result.Keep;
            CandidateCard.CandidateGrid.Visibility = Visibility.Visible;
            if (gameMode)
            {
                CandidateCard.SceneReview.Header = $"游戏画面 · {scenes.Length} 个变化窗口";
                CandidateCard.SceneReview.Visibility = Visibility.Visible;
                CandidateCard.SceneRows.ItemsSource = scenes;
            }
            if (result.Ranking is { } ranked)
            {
                if (rankIdentity is not null) _rankCache = (rankIdentity,ranked);
                CandidateCard.RankReview.Header = $"{ranked.Model} · 查看 {ranked.Reasons.Length} 条依据";
                CandidateCard.RankReview.Visibility = Visibility.Visible;
                CandidateCard.RankReasons.ItemsSource = ranked.Reasons.Select(r =>
                    $"{FormatClock(speech[r.Id].StartSeconds)}　{speech[r.Id].Text}\n{r.Reason}").ToArray();
            }
            CandidateCard.CandidateStatus.Text = $"候选 {result.Keep.Length} 段，共 {FormatDuration(result.ActualMs / 1000d)}。" +
                $"有效时长 {FormatDuration(result.EffectiveMs / 1000d)}，目标 {FormatDuration(result.TargetMs / 1000d)}，" +
                $"保护 {FormatDuration(result.ProtectedMs / 1000d)}。{result.Reason}" +
                (cachedRanking is null ? "" : " 已复用本次排序。");
        }
        catch (OperationCanceledException) when (session.IsCancellationRequested)
        {
            if (!_isClosing && !_closePending && inputs == CurrentCandidateInputs())
                CandidateCard.CandidateStatus.Text = "已取消，当前草稿可继续编辑。";
        }
        catch (Exception ex)
        {
            if (!session.IsCancellationRequested && !_isClosing) CandidateCard.CandidateStatus.Text = $"无法生成候选：{LimitText(ex.Message, 230)}";
        }
        finally
        {
            _calculatingCandidate = null;
            _candidateFinished?.TrySetResult();
            _candidateFinished = null;
            UpdateCandidateControls();
        }
    }

    private async Task<ReviewScene[]> ReadScenesAsync(string source, long duration, CancellationToken token)
    {
        var info = new System.IO.FileInfo(source);
        long size = info.Length, modified = info.LastWriteTimeUtc.Ticks;
        if (_sceneCache is { } cached && cached.Source == source && cached.Size == size && cached.Modified == modified && cached.Duration == duration)
            return cached.Scenes;
        var reply = await RunCliAsync(["suggest-plan", "--scene-input", source, "--json"], token);
        using var doc = ParseLastJson(reply);
        if (reply.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
            throw new System.IO.InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } error
                ? FindString(error,"message") : "镜头分析没有有效结果。");
        var root = doc.RootElement;
        var values = root.GetProperty("events");
        if (Math.Abs(root.GetProperty("durationMs").GetInt64() - duration) > 1 || values.GetArrayLength() > 100_000)
            throw new System.IO.InvalidDataException("镜头证据与当前素材不符。");
        var scenes = values.EnumerateArray().Select(s => new ReviewScene(s.GetProperty("timeMs").GetInt64(),
            s.GetProperty("startMs").GetInt64(), s.GetProperty("endMs").GetInt64(), s.GetProperty("changePercent").GetInt32())).ToArray();
        if (scenes.Any(s => s.StartMs < 0 || s.TimeMs < s.StartMs || s.TimeMs >= s.EndMs || s.EndMs > duration || s.ChangePercent is < 0 or > 100))
            throw new System.IO.InvalidDataException("镜头保护区间越界。");
        token.ThrowIfCancellationRequested();
        _sceneCache = (source, size, modified, duration, scenes);
        return scenes;
    }

    private async void ChangeCandidateKeeps(bool undo)
    {
        CommitGridEdits();
        UpdateCandidateControls();
        if (undo ? !CandidateCard.UndoCandidateButton.IsEnabled : !CandidateCard.ApplyCandidateButton.IsEnabled) return;
        var inputs = _candidateInputs;
        var previous = Keeps.Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)).ToArray();
        var lastEvidence = _appliedEvidence;
        var evidence = undo ? _undoEvidence : _candidateEvidence! with { Note = CandidateCard.ReviewNote.Text.Trim() };
        var next = undo ? _undoKeeps! : _candidate!.Keep.Select(k => new KeepDto(k.StartSeconds, k.EndSeconds)).ToArray();
        var nextRows = next.Select((k, i) => new KeepSegment { Number = i + 1, StartSeconds = k.StartSeconds, EndSeconds = k.EndSeconds }).ToArray();
        _savingCandidate = true;
        SetExportEditingEnabled(false);
        ExportButton.IsEnabled = false;
        UpdateCandidateControls();
        try
        {
            if (!await SaveDraftQuietlyAsync(candidate: new(next,evidence))) {
                CandidateCard.CandidateStatus.Text = "无法保存此修订。已保留原计划和候选，请查看状态后重试。";
                return;
            }
            if (_isClosing || _closePending || inputs != CurrentCandidateInputs() ||
                !previous.SequenceEqual(Keeps.Select(k => new KeepDto(k.StartSeconds,k.EndSeconds)))) {
                SetStatus("候选已保存为新修订。编辑器已有其他变动，可在修订历史中查看。");
                return;
            }
            _replacingKeeps = true;
            try
            {
                Keeps.ReplaceAll(nextRows);
                RefreshKeepSummary();
            }
            finally { _replacingKeeps = false; }
            DropCandidate("保留区间已更新。", false);
            _undoKeeps = undo ? null : previous;
            _undoEvidence = undo ? null : lastEvidence;
            _appliedEvidence = evidence;
            CandidateCard.ReviewNote.Clear();
            UpdateCandidateControls();
            if (_isClosing || _closePending || inputs != CurrentCandidateInputs()) return;
            var action = undo ? "已恢复应用前的保留区间" : $"已应用 {next.Length} 个保留区间";
            CandidateCard.CandidateStatus.Text = action + $"，已保存至修订 {_planRevision}。";
        }
        catch (Exception ex)
        {
            if (!_isClosing) CandidateCard.CandidateStatus.Text = "未能更新保留区间：" + LimitText(ex.Message, 230);
        }
        finally
        {
            _savingCandidate = false;
            if (!_isClosing && !_closePending && !_restoringPlan && !_isImporting) {
                SetExportEditingEnabled(true);
                ExportButton.IsEnabled = true;
            }
            UpdateCandidateControls();
        }
    }
}
