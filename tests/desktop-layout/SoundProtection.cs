using System.Collections;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Reflection;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop;
using SmartCut.Desktop.Models;

static class SoundProtection
{
    sealed class Continuations : SynchronizationContext
    {
        readonly BlockingCollection<(SendOrPostCallback Callback, object? State)> work = new();
        public override void Post(SendOrPostCallback callback, object? state) => work.Add((callback, state));
        public void RunOne()
        {
            if (work.TryTake(out var next, 25)) next.Callback(next.State);
        }
    }

    // Prime the editor with the same imported track objects, without presenting the media player.
    public static void Check(MainWindow window, string cli, string fixture)
    {
        // Service just this test's continuations. Never dispatch WPF application startup.
        var work = new Continuations();
        SynchronizationContext.SetSynchronizationContext(work);
        Environment.SetEnvironmentVariable("SMARTCUT_CLI", cli);
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        var type = typeof(MainWindow);
        type.GetField("_sourcePath", flags)!.SetValue(window, fixture);
        type.GetField("_durationSeconds", flags)!.SetValue(window, 6d);
        AudioTrackDraft[] tracks = [new(1, 1, "pcm", "mono", "16000", "Voice", true), new(2, 2, "pcm", "mono", "16000", "Game", false)];
        type.GetMethod("ReplaceAudioTracks", flags)!.Invoke(window, [tracks]);
        T Control<T>(string name) where T : FrameworkElement => (T)window.FindName(name);
        var picker = Control<ComboBox>("AuxiliaryTrackBox");
        var rows = Control<DataGrid>("SoundGrid");
        var start = Control<Button>("AnalyzeSoundButton");
        var cancel = Control<Button>("CancelSoundButton");
        var status = Control<TextBlock>("SoundStatus");
        var session = type.GetField("_soundCancellation", flags)!;
        void Click(Button button)
        {
            if (!button.IsEnabled) throw new InvalidOperationException("Disabled: " + button.Name);
            button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        }
        void WaitForAnalysis()
        {
            var clock = Stopwatch.StartNew();
            while (session.GetValue(window) != null && clock.Elapsed.TotalSeconds < 20) work.RunOne();
            if (session.GetValue(window) != null) throw new TimeoutException(status.Text);
        }
        if (picker.Items.Count != 4) throw new InvalidOperationException("Expected one independent auxiliary track and three roles");
        picker.SelectedIndex = 1;
        Click(start);
        picker.SelectedIndex = 2;
        WaitForAnalysis();
        if (rows.ItemsSource != null) throw new InvalidOperationException("Previous auxiliary analysis repopulated the list");
        Click(start);
        Click(cancel);
        WaitForAnalysis();
        if (rows.ItemsSource != null) throw new InvalidOperationException("Cancelled analysis published stale evidence");
        picker.SelectedIndex = 1;
        Click(start);
        WaitForAnalysis();
        var found = (rows.ItemsSource as IEnumerable)?.Cast<object>().Where(row =>
            (bool)row.GetType().GetProperty("IsAuxiliary")!.GetValue(row)!).ToArray() ?? [];
        if (found.Length != 2 || found.Any(row => (uint)row.GetType().GetProperty("StreamIndex")!.GetValue(row)! != 2))
            throw new InvalidOperationException("Unexpected protected rows: " + status.Text);
        var seek = Control<Slider>("SeekSlider");
        seek.Maximum = 6;
        rows.SelectedItem = found[1];
        Click(Control<Button>("LocateSoundButton"));
        if (Math.Abs(seek.Value - 3.1) > .005) throw new InvalidOperationException("Location did not use the protected source time");
        tracks[1].IsAnalysisSelected = true;
        if (rows.ItemsSource != null || picker.SelectedIndex != 0) throw new InvalidOperationException("Analysis track change retained prior auxiliary evidence");
        if (Application.Current.Windows.Cast<Window>().Any(w => w.IsVisible || w.IsLoaded))
            throw new InvalidOperationException("Unexpected presented window");
        Console.WriteLine("Offscreen sound controls rejected switched/cancelled analysis and located a protected source interval.");
    }
}
