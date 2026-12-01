using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private sealed record TermChange(SubtitleDraft Row, string Before, string After, string Reason);
    private TermChange[]? _termUndo;
    private bool _termsBusy;
    private void InitializeTerms()
    {
        CandidateCard.ImportTerms.Click += async (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFileDialog { Title = "选择 UTF-8 词表", Filter = "词表 (*.txt;*.tsv)|*.txt;*.tsv|所有文件|*.*" };
            if (dialog.ShowDialog(this) != true) return;
            try
            {
                await using var source = File.OpenRead(dialog.FileName);
                if (source.Length > 256 * 1024) throw new InvalidDataException("词表超过 256 KiB。");
                using var reader = new StreamReader(source, new UTF8Encoding(false, true));
                CandidateCard.TermRules.Text = await reader.ReadToEndAsync();
                CandidateCard.TermStatus.Text = "已读取词表，复核后可应用。";
            }
            catch (Exception ex) { CandidateCard.TermStatus.Text = LimitText(ex.Message, 180); }
        };
        CandidateCard.ReviewTerms.Click += async (_, _) => await ReviewTermsAsync();
        CandidateCard.UndoTerms.Click += async (_, _) =>
        {
            if (_termUndo is not { } edits) return;
            var rows = Subtitles.ToHashSet();
            if (!edits.All(e => rows.Contains(e.Row) && e.Row.Text == e.After))
            {
                _termUndo = null;
                CandidateCard.TermStatus.Text = "字幕已重新编辑，请重新校对。";
                UpdateCandidateControls();
                return;
            }
            foreach (var edit in edits) edit.Row.Text = edit.Before;
            _termUndo = null;
            UpdateCandidateControls();
            CandidateCard.TermStatus.Text = await SaveDraftQuietlyAsync() ? "已撤销并保存草稿。" : "已撤销，草稿尚未保存。";
        };
        Subtitles.CollectionChanged += (_, _) => { _termUndo = null; UpdateCandidateControls(); };
    }

    private void UpdateTermsControls(bool idle)
    {
        CandidateCard.ImportTerms.IsEnabled = CandidateCard.TermRules.IsEnabled = idle && !_termsBusy;
        CandidateCard.ReviewTerms.IsEnabled = idle && !_termsBusy && Subtitles.Count > 0;
        CandidateCard.UndoTerms.IsEnabled = idle && !_termsBusy && _termUndo is { Length: > 0 };
    }

    private async Task ReviewTermsAsync()
    {
        CommitGridEdits();
        if (_termsBusy || Subtitles.Count == 0) return;
        var rows = Subtitles.ToArray();
        var lines = rows.Select(row => row.Text).ToArray();
        var rules = CandidateCard.TermRules.Text;
        var path = Path.Combine(Path.GetTempPath(), $"smartcut-terms-{Guid.NewGuid():N}.json");
        _termsBusy = true;
        UpdateCandidateControls();
        try
        {
            await using (var file = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None, 64 * 1024, true))
                await JsonSerializer.SerializeAsync(file, new { rules, lines });
            var response = await RunCliAsync(["suggest-plan", "--proofread", path, "--json"], CancellationToken.None);
            using var doc = ParseLastJson(response);
            if (response.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
                throw new InvalidDataException(doc is not null && FindObject(doc.RootElement, "error") is { } error
                    ? FindString(error,"message") : "校对结果不可用。");
            if (_isClosing || _closePending || !rows.SequenceEqual(Subtitles) || rows.Where((r,i) => r.Text != lines[i]).Any()) return;
            var edits = doc.RootElement.GetProperty("changes").EnumerateArray().Select(r =>
            {
                var row = rows[r.GetProperty("id").GetInt32()];
                string before = r.GetProperty("before").GetString()!, after = r.GetProperty("after").GetString()!;
                if (before != row.Text || string.IsNullOrWhiteSpace(after)) throw new InvalidDataException("字幕已变化，请重试。");
                var reason = string.Join("、", r.GetProperty("matches").EnumerateArray().Select(s => s.GetString()));
                return new TermChange(row, before, after, reason);
            }).ToArray();
            if (edits.Length == 0) { CandidateCard.TermStatus.Text = "当前字幕没有命中词表。"; return; }
            if (!ReviewTermChanges(edits)) return;
            foreach (var edit in edits) edit.Row.Text = edit.After;
            _termUndo = edits;
            var saved = await SaveDraftQuietlyAsync();
            CandidateCard.TermStatus.Text = $"已校对 {edits.Length} 行，" + (saved ? "草稿已保存。" : "草稿尚未保存。");
        }
        catch (Exception ex) { CandidateCard.TermStatus.Text = LimitText(ex.Message, 220); }
        finally
        {
            try { File.Delete(path); } catch (IOException) { }
            _termsBusy = false;
            UpdateCandidateControls();
        }
    }

    private bool ReviewTermChanges(TermChange[] edits)
    {
        var content = new DockPanel { Margin = new Thickness(16) };
        var actions = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        DockPanel.SetDock(actions, Dock.Bottom);
        content.Children.Add(actions);
        var dialog = new Window { Owner = this, Title = $"复核 {edits.Length} 条字幕", Width = 620, Height = 470, Content = content,
            WindowStartupLocation = WindowStartupLocation.CenterOwner };
        actions.Children.Add(new Button { Content = "取消", Style = (Style)FindResource("ActionButton"), IsCancel = true });
        var apply = new Button { Content="应用词表替换", Style=(Style)FindResource("PrimaryButton"), Margin=new Thickness(6,0,0,0) };
        apply.Click += (_, _) => dialog.DialogResult=true;
        actions.Children.Add(apply);
        content.Children.Add(new TextBox { IsReadOnly=true, TextWrapping=TextWrapping.Wrap, VerticalScrollBarVisibility=ScrollBarVisibility.Auto,
            Text=string.Join("\n\n", edits.Select(e => $"{FormatClock(e.Row.StartSeconds)}　{e.Reason}\n原文　{e.Before}\n改为　{e.After}")) });
        return dialog.ShowDialog()==true;
    }
}
