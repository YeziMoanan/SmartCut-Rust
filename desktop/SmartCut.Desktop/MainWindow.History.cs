using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private async Task<JsonElement> HistoryRequestAsync(params string[] args)
    {
        var response = await RunCliAsync(args, CancellationToken.None);
        using var doc = ParseLastJson(response);
        if (doc is null || response.ExitCode != 0 || !ReadOk(doc.RootElement))
            throw new InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } detail
                ? FindString(detail, "message") : "无法读取修订历史。");
        return doc.RootElement.Clone();
    }

    private static string RevisionComparison(PlanDto current, PlanDto selected)
    {
        static string Span(KeepDto keep) => $"{keep.StartSeconds:F3}–{keep.EndSeconds:F3} 秒";
        var oldKeeps = selected.Keep.ToHashSet();
        var currentKeeps = current.Keep.ToHashSet();
        var oldOnly = selected.Keep.Where(k => !currentKeeps.Contains(k)).ToArray();
        var currentOnly = current.Keep.Where(k => !oldKeeps.Contains(k)).ToArray();
        var comparer = EqualityComparer<SubtitleDto>.Create(
            (a, b) => a != null && b != null && a.StartSeconds == b.StartSeconds && a.EndSeconds == b.EndSeconds
                && a.Text == b.Text && (a.Words ?? []).SequenceEqual(b.Words ?? []),
            cue => HashCode.Combine(cue.StartSeconds, cue.EndSeconds, cue.Text));
        var unmatched = new Dictionary<SubtitleDto, int>(comparer);
        foreach (var cue in current.Subtitles) unmatched[cue] = unmatched.GetValueOrDefault(cue) + 1;
        var added = 0;
        foreach (var cue in selected.Subtitles)
        {
            if (unmatched.TryGetValue(cue, out var count) && count > 0) unmatched[cue] = count - 1;
            else added++;
        }
        var removed = unmatched.Values.Sum();
        var lines = new List<string> {
            $"选中修订 {selected.Revision}　·　当前修订 {current.Revision}",
            $"选中版本保留 {selected.Keep.Count} 段，共 {selected.Keep.Sum(k => k.EndSeconds - k.StartSeconds):F3} 秒。当前保留 {current.Keep.Count} 段，共 {current.Keep.Sum(k => k.EndSeconds - k.StartSeconds):F3} 秒。",
            $"选中版本含 {selected.Subtitles.Count} 条字幕。与当前比较，恢复后新增 {added} 条、移除 {removed} 条（含词时间变更）。"
        };
        if (oldOnly.Length > 0) lines.Add($"恢复后增加 {oldOnly.Length} 个区间，前五项：" + string.Join("，", oldOnly.Take(5).Select(Span)));
        if (currentOnly.Length > 0) lines.Add($"恢复后移除 {currentOnly.Length} 个区间，前五项：" + string.Join("，", currentOnly.Take(5).Select(Span)));
        if (selected.AnalysisAudioStreamIndex != current.AnalysisAudioStreamIndex ||
            !Enumerable.SequenceEqual(selected.OutputAudioStreamIndices ?? [], current.OutputAudioStreamIndices ?? []) ||
            (selected.OutputAudioStreamIndices is null) != (current.OutputAudioStreamIndices is null) ||
            selected.ContinuousAudio != current.ContinuousAudio)
            lines.Add("两个修订的音轨设置不同，恢复后将采用所选修订的设置。");
        if (!(selected.Locked ?? []).SequenceEqual(current.Locked ?? [])) lines.Add("人工锁定区间将采用所选修订的设置。");
        return string.Join("\n\n", lines);
    }

    private async void History_Click(object sender, RoutedEventArgs e)
    {
        if (JobsList.SelectedItem is not JobItem job) { SetStatus("请先在最近任务中选择一项。"); return; }
        if (!_editorEnabled || _isClosing || _closePending || _restoringPlan || _isImporting) return;
        HistoryButton.IsEnabled = false;
        try
        {
            if (_jobId == job.Id && !await SaveDraftQuietlyAsync()) return;
            if (_isClosing || _closePending) return;
            var head = (await HistoryRequestAsync("load-plan","--id",job.Id)).GetProperty("plan").Deserialize<PlanDto>(JsonOptions)
                ?? throw new InvalidDataException("当前修订缺少计划。");
            if (_isClosing || _closePending) return;
            var list = new ListBox { MinHeight=90, MaxHeight=160 };
            var details = new TextBlock { TextWrapping=TextWrapping.Wrap, Margin=new Thickness(0,12,0,12) };
            var earlier = new Button {Content="显示更早修订", Style=(Style)FindResource("ActionButton")};
            var restore = new Button {Content="恢复为新修订", IsEnabled=false, Style=(Style)FindResource("PrimaryButton")};
            var cancel = new Button {Content="关闭", IsCancel=true, Style=(Style)FindResource("ActionButton"), Margin=new Thickness(8,0,0,0)};
            var actions = new StackPanel {Orientation=Orientation.Horizontal, HorizontalAlignment=HorizontalAlignment.Right};
            actions.Children.Add(restore); actions.Children.Add(cancel);
            var body = new DockPanel {Margin=new Thickness(16)};
            DockPanel.SetDock(actions,Dock.Bottom); body.Children.Add(actions);
            var panel = new StackPanel();
            panel.Children.Add(list); panel.Children.Add(earlier); panel.Children.Add(details);
            var evidence = new ContentControl(); panel.Children.Add(evidence);
            body.Children.Add(new ScrollViewer {Content=panel, VerticalScrollBarVisibility=ScrollBarVisibility.Auto});
            var dialog = new Window {Owner=this, Title=job.Title + " · 修订历史", Width=570, Height=485,
                Content=body, WindowStartupLocation=WindowStartupLocation.CenterOwner};
            ulong? before = null;
            ulong? reviewed = null;
            int request = 0;
            bool closed = false;
            dialog.Closed += (_,_) => { closed=true; request++; };
            async Task Page()
            {
                earlier.IsEnabled=false;
                var args = new List<string>{"plan-history","--id",job.Id};
                if (before is { } cursor) args.AddRange(["--before",cursor.ToString(CultureInfo.InvariantCulture)]);
                var result = await HistoryRequestAsync(args.ToArray());
                if (closed) return;
                var ids=result.GetProperty("revisions").EnumerateArray().Select(i=>i.GetUInt64()).ToArray();
                foreach(var id in ids) list.Items.Add(new ListBoxItem {Content="修订 " + id + (id==head.Revision ? " · 当前" : ""), Tag=id});
                if (ids.Length>0) before=ids[^1];
                earlier.Visibility=ids.Length==50 ? Visibility.Visible : Visibility.Collapsed;
                earlier.IsEnabled=true;
            }
            earlier.Click += async (_,_) => {
                try { await Page(); } catch(Exception ex) { if (!closed) { details.Text=ex.Message; earlier.IsEnabled=true; } }
            };
            list.SelectionChanged += async (_,_) => {
                var ticket=++request;
                reviewed=null; restore.IsEnabled=false;
                evidence.Content = null;
                if (list.SelectedItem is not ListBoxItem {Tag:ulong id}) return;
                try {
                    var chosen = id==head.Revision ? head :
                        (await HistoryRequestAsync("load-plan","--id",job.Id,"--revision",id.ToString(CultureInfo.InvariantCulture))).GetProperty("plan").Deserialize<PlanDto>(JsonOptions);
                    if (ticket!=request || chosen is null) return;
                    var comparison = await Task.Run(() => RevisionComparison(head, chosen));
                    if (ticket != request) return;
                    details.Text = comparison;
                    evidence.Content = MakeEvidencePanel(chosen.CutReview, time => {
                        dialog.Close();
                        ShowHistoricalSource(chosen.SourcePath,time);
                    });
                    reviewed=id; restore.IsEnabled=id!=head.Revision;
                } catch(Exception ex) { if (ticket==request) details.Text=ex.Message; }
            };
            restore.Click += (_,_) => { if (reviewed is not null) dialog.DialogResult=true; };
            await Page();
            if (_isClosing || _closePending) return;
            if (list.Items.Count>0) list.SelectedIndex=0;
            if (dialog.ShowDialog()!=true || reviewed is not { } chosenId) return;
            var result=await HistoryRequestAsync("restore-revision","--id",job.Id,"--revision",chosenId.ToString(CultureInfo.InvariantCulture),
                "--expected-revision",head.Revision.ToString(CultureInfo.InvariantCulture));
            var editorLoaded = _jobId != job.Id || await RestoreJobAsync(job);
            await RefreshJobsAsync();
            var updated = result.GetProperty("revision").GetUInt64();
            SetStatus(editorLoaded
                ? $"已将修订 {chosenId} 的剪辑计划恢复至修订 {updated}。"
                : $"任务库已恢复至修订 {updated}。编辑器暂未载入，请在最近任务中重新打开。");
        }
        catch(Exception ex) { if (!_isClosing) SetStatus("无法操作修订历史。" + LimitText(ex.Message,240)); }
        finally { HistoryButton.IsEnabled=_editorEnabled && !_isClosing && !_closePending; }
    }
}
