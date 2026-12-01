using System.Text.Json.Serialization;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private sealed record EvidenceRow(long StartMs, long EndMs, bool Kept, string Kind, string Reason)
    {
        [JsonIgnore] public string Label => $"{(Kept ? "保留" : "移除")}　{StartMs/1000d:F3}–{EndMs/1000d:F3} 秒　{Reason}";
    }
    private sealed record CutReview(string JobId, string SourcePath, long SourceMs, uint? AnalysisTrack, string Provider,
        bool GameMode, int TargetPercent, long TargetMs, long ActualMs, long EffectiveMs, long ProtectedMs,
        string Note, EvidenceRow[] Rows);
    private sealed record CandidateWrite(KeepDto[] Keep, CutReview? Review);
    private CutReview? _appliedEvidence, _undoEvidence, _candidateEvidence;
    private static string ProviderName(string provider) => provider switch {
        "preference" => "我的剪辑偏好", "local" => "本地模型", "openai" => "OpenAI 兼容接口",
        "claude" => "Claude", "gemini" => "Gemini", _ => "按源时间"
    };

    private static CutReview FreezeEvidence(string job, string source, uint? track, string provider,
        bool game, SuggestionReply cut, TranscriptSegmentDraft[] speech, ReviewScene[] scenes, KeepDto[] locks,
        SoundInterval[] sound)
    {
        var kept = cut.Keep;
        bool Retained(long start)
        {
            int low=0, high=kept.Length;
            while (low<high) {
                int mid=low+(high-low)/2;
                if (kept[mid].EndMs<=start) low=mid+1; else high=mid;
            }
            return low<kept.Length && kept[low].StartMs<=start;
        }
        var rows=new List<EvidenceRow>();
        long cursor=0;
        void Removed(long end) {
            if (cursor<end) rows.Add(new(cursor,end,false,"range","该区间未进入目标保留量，包含未选语句或允许省略的低音量留白。"));
        }
        foreach(var span in kept) {
            Removed(span.StartMs);
            rows.Add(new(span.StartMs,span.EndMs,true,"range",cut.Reason));
            cursor=span.EndMs;
        }
        Removed(cut.SourceMs);
        var reasons=cut.Ranking?.Reasons.ToDictionary(row=>row.Id, row=>row.Reason);
        for(int i=0;i<speech.Length;i++) {
            var s=speech[i];
            var start=CandidateMs(s.StartSeconds);
            var keep=Retained(start);
            var reason = reasons?.GetValueOrDefault(i) ??
                (keep ? "此整句进入预算或受保护。" : "按目标时长和优先级，此整句未入选。");
            var text = LimitText(s.Text,300);
            rows.Add(new(start,CandidateMs(s.EndSeconds),keep,"sentence",$"第 {i+1} 句「{text}」{LimitText(reason,500)}"));
        }
        foreach (var s in scenes) rows.Add(new(s.StartMs,s.EndMs,true,"scene",$"游戏画面变化 {s.ChangePercent}%，变化点 {s.TimeMs/1000d:F3} 秒。"));
        foreach (var s in locks) rows.Add(new(CandidateMs(s.StartSeconds),CandidateMs(s.EndSeconds),true,"lock","受本次候选的保护区间约束。"));
        foreach (var activity in sound.Where(row => row.IsAuxiliary))
            rows.Add(new(activity.StartMs, activity.EndMs, true, "lock",
                $"{activity.Auxiliary}有声音，保护源音轨流 {activity.StreamIndex} 的这段活动。"));
        return new(job,source,cut.SourceMs,track,provider,game,cut.TargetPercent,cut.TargetMs,cut.ActualMs,
                   cut.EffectiveMs,cut.ProtectedMs,"",rows.ToArray());
    }

    private CutReview? CurrentEvidence(string job, string source, IReadOnlyList<KeepDto> keep, uint? track)
    {
        var review=_appliedEvidence;
        if (review is null || job!=review.JobId || source!=review.SourcePath || track!=review.AnalysisTrack) return null;
        var spans=review.Rows.Where(r=>r.Kind=="range" && r.Kept);
        return spans.Select(r=>(r.StartMs,r.EndMs)).SequenceEqual(keep.Select(k=>(CandidateMs(k.StartSeconds),CandidateMs(k.EndSeconds))))
            ? review : null;
    }
    private static string ReviewSummary(CutReview review) =>
        $"{ProviderName(review.Provider)}{(review.GameMode ? " · 游戏画面" : "")}　目标 {review.TargetPercent}%（{review.TargetMs/1000d:F3} 秒），实际保留 {review.ActualMs/1000d:F3} 秒，保护 {review.ProtectedMs/1000d:F3} 秒。\n" +
        (string.IsNullOrWhiteSpace(review.Note) ? "未填写人工意见。" : "人工意见：" + review.Note);

    private FrameworkElement MakeEvidencePanel(CutReview? review, Action<long>? seek)
    {
        if(review is null) return new TextBlock {Text="此修订没有已应用的候选依据。", Margin=new Thickness(0,5,0,5)};
        var panel=new StackPanel();
        panel.Children.Add(new TextBlock {Text=ReviewSummary(review),TextWrapping=TextWrapping.Wrap,Margin=new Thickness(0,4,0,4)});
        var list=new ListBox {ItemsSource=review.Rows, DisplayMemberPath="Label",MaxHeight=165};
        panel.Children.Add(list);
        var locate=new Button {Content="定位选中依据到源时间",Style=(Style)FindResource("ActionButton"),IsEnabled=false};
        list.SelectionChanged+=(_,_)=>locate.IsEnabled=seek is not null && list.SelectedItem is EvidenceRow;
        locate.Click+=(_,_)=>{if (list.SelectedItem is EvidenceRow row) seek?.Invoke(row.StartMs);};
        panel.Children.Add(locate);
        if(seek is null) panel.Children.Add(new TextBlock {Text="打开此任务的源素材后可定位。",TextWrapping=TextWrapping.Wrap});
        return panel;
    }

    private void ShowHistoricalSource(string source,long time)
    {
        if (!System.IO.File.Exists(source)) { SetStatus("此修订的源文件已不可用。"); return; }
        if (string.Equals(source, _sourcePath, StringComparison.OrdinalIgnoreCase)) {
            SeekSlider.Value = Math.Clamp(time/1000d, 0, SeekSlider.Maximum);
            return;
        }
        var player = new MediaElement { LoadedBehavior=MediaState.Manual, UnloadedBehavior=MediaState.Close };
        var dialog = new Window { Owner=this, Title=$"修订源画面 · {time/1000d:F3} 秒", Width=680, Height=420,
            WindowStartupLocation=WindowStartupLocation.CenterOwner, Content=player };
        player.MediaOpened += (_,_)=>{ player.Position=TimeSpan.FromMilliseconds(time); player.Pause(); };
        dialog.Closed += (_,_)=>player.Close();
        player.Source=new Uri(source);
        dialog.ShowDialog();
    }
}
