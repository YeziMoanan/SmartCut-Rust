using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Controls;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private sealed record ContinuousOption(uint? Stream, string Label);
    private sealed record ContinuousClock(uint StreamIndex, ulong SourceStartMs);
    private bool _changingContinuous;

    private void SetContinuousChoices(ContinuousClock? saved = null)
    {
        _changingContinuous = true;
        try
        {
            var choices = new List<ContinuousOption> { new(null, "全部音轨跟随剪点") };
            choices.AddRange(AudioTracks.Select(t => new ContinuousOption(t.StreamIndex, $"A{t.Number}　{t.Title ?? t.Codec}")));
            if (saved != null && choices.All(c => c.Stream != saved.StreamIndex))
                choices.Add(new(saved.StreamIndex, $"缺少源流 {saved.StreamIndex}，请重新选择"));
            ContinuousTrackBox.ItemsSource = choices;
            ContinuousTrackBox.SelectedItem = choices.First(c => c.Stream == saved?.StreamIndex);
            ContinuousStartBox.IsEnabled = saved != null;
            ContinuousStartBox.Text = ((saved?.SourceStartMs ?? 0) / 1000d).ToString("0.###", CultureInfo.InvariantCulture);
        }
        finally { _changingContinuous = false; }
    }

    private ContinuousClock? ReadContinuousClock()
    {
        if (ContinuousTrackBox.SelectedItem is not ContinuousOption { Stream: { } stream }) return null;
        if (!AudioTracks.Any(t => t.StreamIndex == stream && t.IsSelected))
            throw new InvalidDataException("连续背景轨必须是已勾选的成片音轨。");
        if (!double.TryParse(ContinuousStartBox.Text, NumberStyles.Float, CultureInfo.InvariantCulture, out var start)
            || !double.IsFinite(start) || start < 0 || start >= _durationSeconds)
            throw new InvalidDataException("背景轨源起点须在素材范围内，请输入秒数。");
        var ms = (ulong)Math.Round(start * 1000, MidpointRounding.AwayFromZero);
        if (ms >= _durationSeconds * 1000) throw new InvalidDataException("背景轨源起点超出素材范围。");
        return new(stream, ms);
    }

    private async void ContinuousTrack_Changed(object sender, SelectionChangedEventArgs e)
    {
        if (_changingContinuous || ContinuousStartBox == null) return;
        var choice = ContinuousTrackBox.SelectedItem as ContinuousOption;
        ContinuousStartBox.IsEnabled = choice?.Stream != null;
        if (choice?.Stream is { } stream && AudioTracks.FirstOrDefault(t => t.StreamIndex == stream) is { } track)
            track.IsSelected = true;
        if (!_suppressAudioSelectionEvents && !string.IsNullOrWhiteSpace(_sourcePath)) await SaveDraftQuietlyAsync();
    }

    private async void ContinuousStart_Changed(object sender, RoutedEventArgs e)
    {
        if (!_changingContinuous && !string.IsNullOrWhiteSpace(_sourcePath)) await SaveDraftQuietlyAsync();
    }
}
