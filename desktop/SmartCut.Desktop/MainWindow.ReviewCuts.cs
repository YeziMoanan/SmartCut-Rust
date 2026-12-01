using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Threading;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private KeepDto[] _manualLocks = [];
    private KeepDto[]? _oldLocks;
    private sealed record LockRow(KeepDto Span)
    {
        public string Label => $"已锁定　{Span.StartSeconds:F3} – {Span.EndSeconds:F3} 秒";
    }
    private sealed record ReviewRange(long SourceStart, long SourceEnd, long OutputStart, long OutputEnd)
    {
        public string Label => $"成片 {OutputStart/1000d:F3}–{OutputEnd/1000d:F3} s　｜　源 {SourceStart/1000d:F3}–{SourceEnd/1000d:F3} s";
    }

    private void InitializeCutReview()
    {
        KeepGrid.SelectionChanged += (_, _) => UpdateCandidateControls();
        CandidateCard.LockedRows.SelectionChanged += (_, _) => UpdateCandidateControls();
        CandidateCard.LockRows.Click += async (_, _) =>
        {
            CommitGridEdits();
            var selected = KeepGrid.SelectedItems.OfType<KeepSegment>().Select(k =>
                new KeepDto(k.StartSeconds, k.EndSeconds));
            var combined = _manualLocks.Concat(selected).OrderBy(k => k.StartSeconds).ToArray();
            var next = new List<KeepDto>();
            foreach (var item in combined)
            {
                if (!double.IsFinite(item.StartSeconds) || !double.IsFinite(item.EndSeconds) ||
                    item.StartSeconds < 0 || item.EndSeconds <= item.StartSeconds || item.EndSeconds > _durationSeconds + .001)
                { SetStatus("选中的区间越界，请调整后再锁定。"); return; }
                if (next.Count > 0 && next[^1].EndSeconds > item.StartSeconds)
                    next[^1] = next[^1] with { EndSeconds = Math.Max(next[^1].EndSeconds, item.EndSeconds) };
                else next.Add(item);
            }
            await ChangeLocksAsync(next.ToArray());
        };
        CandidateCard.UnlockRows.Click += async (_, _) =>
        {
            var selected = CandidateCard.LockedRows.SelectedItems.Cast<LockRow>().Select(r=>r.Span).ToHashSet();
            await ChangeLocksAsync(_manualLocks.Where(k=>!selected.Contains(k)).ToArray());
        };
        CandidateCard.UndoLock.Click += async (_, _) =>
        {
            if (_oldLocks is { } previous) await ChangeLocksAsync(previous, true);
        };
        CandidateCard.ReviewCuts.Click += async (_, _) => await OpenCutReviewAsync();
    }

    private void UpdateCutReview(bool idle)
    {
        CandidateCard.LockRows.IsEnabled = idle && KeepGrid.SelectedItems.Count > 0;
        CandidateCard.UnlockRows.IsEnabled = idle && CandidateCard.LockedRows.SelectedItems.Count > 0;
        CandidateCard.UndoLock.IsEnabled = idle && _oldLocks is not null;
        CandidateCard.ReviewCuts.IsEnabled = idle && Keeps.Count > 0 && !string.IsNullOrEmpty(_sourcePath);
    }
    private void RestoreManualLocks(IReadOnlyList<KeepDto> rows)
    {
        _manualLocks = rows.ToArray();
        _oldLocks = null;
        CandidateCard.LockedRows.ItemsSource = _manualLocks.Select(k => new LockRow(k)).ToArray();
        CandidateCard.LockedRows.Visibility = _manualLocks.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        UpdateCandidateControls();
    }
    private async Task ChangeLocksAsync(KeepDto[] next, bool undo = false)
    {
        _appliedEvidence = null;
        var previous = _manualLocks;
        RestoreManualLocks(next);
        _oldLocks = undo ? null : previous;
        DropCandidate("人工锁定已变更，请重新生成候选。", true);
        UpdateCandidateControls();
        var saved = await SaveDraftQuietlyAsync();
        SetStatus(saved ? $"已保存 {_manualLocks.Length} 个锁定区间。" : "锁定状态尚未写入数据库，请检查草稿。");
    }

    private async Task OpenCutReviewAsync()
    {
        CommitGridEdits();
        if (string.IsNullOrWhiteSpace(_sourcePath) || !TryGetCli(out var cli)) return;
        var snapshot = Path.Combine(Path.GetTempPath(), $"smartcut-review-{Guid.NewGuid():N}.json");
        try
        {
            var source = _sourcePath;
            await _draftSaveLock.WaitAsync();
            try
            {
                var planPath = await WritePlanFileAsync(OutputPathBox.Text, Path.ChangeExtension(OutputPathBox.Text, ".srt"));
                File.Copy(planPath, snapshot);
            }
            finally { _draftSaveLock.Release(); }
            var response = await new Services.CliClient(cli).RunAsync(["suggest-plan","--review",snapshot,"--json"],null,null,CancellationToken.None);
            using var doc = ParseLastJson(response);
            if (doc is null || response.ExitCode != 0 || !ReadOk(doc.RootElement))
                throw new InvalidDataException(doc is not null && FindObject(doc.RootElement,"error") is { } error ? FindString(error,"message") : "无法冻结当前计划。");
            var rows = doc.RootElement.GetProperty("ranges").EnumerateArray().Select(x=>new ReviewRange(
                x.GetProperty("sourceStart").GetInt64(),x.GetProperty("sourceEnd").GetInt64(),
                x.GetProperty("outputStart").GetInt64(),x.GetProperty("outputEnd").GetInt64())).ToArray();
            if (rows.Length == 0 || _isClosing || _closePending || source != _sourcePath) return;
            PreviewElement.Pause(); PlayButton.Content = "▶"; _previewTimer.Stop();
            ShowPlanPlayer(source, rows);
        }
        catch(Exception ex) { SetStatus("无法预览当前计划。" + LimitText(ex.Message,180)); }
        finally { try { File.Delete(snapshot); } catch (IOException) { } }
    }

    private void ShowPlanPlayer(string source, ReviewRange[] ranges)
    {
        var layout = new DockPanel { Margin=new Thickness(16) };
        var evidencePane = new Expander { Header="已应用的剪辑依据与审片意见" };
        DockPanel.SetDock(evidencePane,Dock.Bottom); layout.Children.Add(evidencePane);
        if (ContinuousTrackBox.SelectedItem is ContinuousOption { Stream: not null }) {
            var note = new TextBlock { Text="源片段预演按剪点跳转。连续背景轨请在导出的 MP4 或 WAV 中试听。", TextWrapping=TextWrapping.Wrap };
            DockPanel.SetDock(note,Dock.Top); layout.Children.Add(note);
        }
        var list = new ListBox { ItemsSource=ranges, DisplayMemberPath="Label", MaxHeight=145, Margin=new Thickness(0,8,0,0) };
        DockPanel.SetDock(list,Dock.Bottom); layout.Children.Add(list);
        var clock = new TextBlock { Margin=new Thickness(0,8,0,2) };
        DockPanel.SetDock(clock,Dock.Bottom); layout.Children.Add(clock);
        var buttons = new WrapPanel { Margin=new Thickness(0,8,0,0) };
        DockPanel.SetDock(buttons,Dock.Bottom); layout.Children.Add(buttons);
        var player = new MediaElement { LoadedBehavior=MediaState.Manual, UnloadedBehavior=MediaState.Close, Stretch=Stretch.Uniform };
        layout.Children.Add(new Border { Background=Brushes.Black, Child=player, CornerRadius=new CornerRadius(8) });
        var dialog = new Window { Owner=this,Content=layout,Title="成片时间轴与接缝",Width=760,Height=620,
            WindowStartupLocation=WindowStartupLocation.CenterOwner };
        var timer = new DispatcherTimer { Interval=TimeSpan.FromMilliseconds(20) };
        bool running=false, ready=false, selecting=false;
        int index=0, lastIndex=ranges.Length-1;
        long stopAt=ranges[^1].SourceEnd;
        void Pause()
        {
            running=false; player.Pause(); timer.Stop();
        }
        var review = CurrentEvidence(_jobId ?? "",source,Keeps.Select(k=>new KeepDto(k.StartSeconds,k.EndSeconds)).ToArray(),
            AudioTracks.FirstOrDefault(t=>t.IsAnalysisSelected)?.StreamIndex);
        evidencePane.Content=MakeEvidencePanel(review,time=>{
            if (!ready) return;
            Pause();
            player.Position=TimeSpan.FromMilliseconds(time);
            clock.Text=$"审片依据 · 源 {time/1000d:F3} 秒";
        });
        void ShowPosition(long pos)
        {
            var span=ranges[index];
            var output=span.OutputStart+Math.Clamp(pos-span.SourceStart,0,span.SourceEnd-span.SourceStart);
            clock.Text=$"成片 {output/1000d:F3} / {ranges[^1].OutputEnd/1000d:F3} 秒　　源 {pos/1000d:F3} 秒";
        }
        void MoveTo(int target,long pos)
        {
            index=target;
            selecting=true;
            try { list.SelectedIndex=index; list.ScrollIntoView(ranges[index]); }
            finally { selecting=false; }
            if (ready) player.Position=TimeSpan.FromMilliseconds(pos);
            ShowPosition(pos);
        }
        void Begin(int target,long pos,int last,long stop)
        {
            if (!ready) return;
            lastIndex=last; stopAt=stop;
            MoveTo(target,pos);
            running=true; player.Play(); timer.Start();
        }
        void Advance()
        {
            if (!running) return;
            var pos=(long)player.Position.TotalMilliseconds;
            if (index==lastIndex && pos>=stopAt) { Pause(); MoveTo(index,stopAt); }
            else if (pos>=ranges[index].SourceEnd && index<lastIndex) { MoveTo(index+1,ranges[index+1].SourceStart); player.Play(); }
            else ShowPosition(pos);
        }
        Button AddButton(string title,Action action)
        {
            var button=new Button {Content=title, Style=(Style)FindResource("ActionButton"),Margin=new Thickness(0,0,6,0)};
            button.Click+=(_,_)=>action(); buttons.Children.Add(button); return button;
        }
        AddButton("从头连续预览",()=>Begin(0,ranges[0].SourceStart,ranges.Length-1,ranges[^1].SourceEnd));
        AddButton("播放选中段",()=>Begin(index,ranges[index].SourceStart,index,ranges[index].SourceEnd));
        var seamButton=AddButton("复听所选段与下一段",()=>
        {
            if (index+1<ranges.Length) Begin(index,Math.Max(ranges[index].SourceStart,ranges[index].SourceEnd-1000),
                index+1,Math.Min(ranges[index+1].SourceEnd,ranges[index+1].SourceStart+1000));
        });
        seamButton.IsEnabled=ranges.Length>1;
        AddButton("暂停",Pause);
        list.SelectionChanged+=(_,_)=>
        {
            if (selecting || list.SelectedIndex < 0) return;
            Pause(); MoveTo(list.SelectedIndex,ranges[list.SelectedIndex].SourceStart);
            seamButton.IsEnabled=index+1<ranges.Length;
        };
        timer.Tick+=(_,_)=>Advance();
        player.MediaOpened+=(_,_)=>{ ready=true; MoveTo(0,ranges[0].SourceStart); };
        player.MediaEnded+=(_,_)=>{ if (running) { Advance(); Pause(); } };
        player.MediaFailed+=(_,_)=>{ Pause(); clock.Text="系统解码器无法播放此源文件。各段源时间和成片位置见列表。"; };
        dialog.Closed+=(_,_)=>{ timer.Stop(); player.Close(); };
        player.Source = new Uri(source);
        list.SelectedIndex=0;
        dialog.ShowDialog();
    }
}
