using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop;
using SmartCut.Desktop.Views;

static class EnvironmentChecks
{
    sealed class Continuations : SynchronizationContext
    {
        readonly BlockingCollection<(SendOrPostCallback Callback, object? State)> work = new();
        public override void Post(SendOrPostCallback callback, object? state) => work.Add((callback, state));
        public void Until(Func<bool> done)
        {
            var clock = Stopwatch.StartNew();
            while (!done())
            {
                if (clock.Elapsed.TotalSeconds > 75) throw new TimeoutException("Environment check timed out.");
                if (work.TryTake(out var step, 30)) step.Callback(step.State);
            }
        }
    }

    public static void Check(MainWindow main, string cli, string ffmpeg, string ffprobe)
    {
        var work = new Continuations();
        SynchronizationContext.SetSynchronizationContext(work);
        var data = Path.GetDirectoryName(Environment.GetEnvironmentVariable("SMARTCUT_DATABASE")!)!;
        var root = Path.Combine(data, "准备 环境");
        Directory.CreateDirectory(root);
        Environment.SetEnvironmentVariable("SMARTCUT_ENVIRONMENT_ROOT", root);
        Environment.SetEnvironmentVariable("SMARTCUT_CLI", Path.GetFullPath(cli));
        var customFfprobe = Path.Combine(Path.GetDirectoryName(ffprobe)!, ".", Path.GetFileName(ffprobe));
        JsonElement Cli(params string[] args)
        {
            var info = new ProcessStartInfo(cli) { UseShellExecute = false, RedirectStandardOutput = true };
            foreach (var arg in args) info.ArgumentList.Add(arg);
            using var process = Process.Start(info)!;
            using var doc = JsonDocument.Parse(process.StandardOutput.ReadToEnd());
            process.WaitForExit();
            if (process.ExitCode != 0) throw new InvalidDataException(doc.RootElement.GetRawText());
            return doc.RootElement.Clone();
        }

        T Named<T>(MainWindow w, string name) where T : FrameworkElement => (T)w.FindName(name);
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        void Load(MainWindow w)
        {
            Task load = (Task)typeof(MainWindow).GetMethod("LoadEnvironmentAsync", flags)!.Invoke(w, [])!;
            work.Until(() => load.IsCompleted);
            load.GetAwaiter().GetResult();
        }
        static void Assert(bool condition, string message)
        {
            if (!condition) throw new InvalidDataException(message);
        }
        void Click(string name) => Named<Button>(main, name).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        void Finish() => work.Until(() => Named<Button>(main, "PrepareEnvironmentButton").IsEnabled);
        var python = Environment.GetEnvironmentVariable("SMARTCUT_TEST_PYTHON")!;
        Cli("set-tools", "--ffmpeg", Path.Combine(root, "missing.exe"), "--ffprobe", customFfprobe);
        Cli("set-asr-config", "--model-dir", root, "--python", python);
        File.WriteAllText(Path.Combine(root, "ready.json"), JsonSerializer.Serialize(new { ffmpeg, ffprobe }));
        Load(main);
        var saved = Cli("get-tools");
        Assert(saved.GetProperty("ffmpeg").GetString() == ffmpeg, "Did not adopt the prepared FFmpeg.");
        Assert(saved.GetProperty("ffprobe").GetString() == customFfprobe, "A valid custom probe path was replaced.");
        Assert(Named<TextBlock>(main, "ToolStatusText").Text == "导出就绪", "Media failed diagnostics.");

        Named<CheckBox>(main, "IncludeAsrEnvironment").IsChecked = true;
        Named<CheckBox>(main, "IncludeRankEnvironment").IsChecked = true;
        Click("PrepareEnvironmentButton");
        Assert(!Named<Button>(main, "PrepareEnvironmentButton").IsEnabled, "Duplicate setup remained available.");
        Finish();
        Assert(Named<TextBlock>(main, "EnvironmentSetupStatus").Text.Contains("已就绪"), Named<TextBlock>(main, "EnvironmentSetupStatus").Text);
        Assert(Named<Button>(main, "RetryAsrEnvironmentButton").Visibility == Visibility.Visible, Named<TextBlock>(main, "AsrSetupStatus").Text);
        Assert(Named<TextBlock>(main, "RankSetupStatus").Text.Contains("已就绪"), Named<TextBlock>(main, "RankSetupStatus").Text);
        Assert(Cli("diagnostics").GetProperty("capabilities").GetProperty("ai").GetProperty("rankPythonPath").GetString() == python,
            "Ranking interpreter was not persisted after ASR failed.");

        File.WriteAllText(Path.Combine(root, "asr-ok"), "retry");
        Click("RetryAsrEnvironmentButton");
        Finish();
        var asr = Cli("get-asr-config").GetProperty("asrConfig");
        Assert(asr.GetProperty("modelDirectory").GetString() == root, "Applying the ASR interpreter lost the model path.");
        Assert(asr.GetProperty("pythonPath").GetString() == python &&
               Named<TextBlock>(main, "AsrSetupStatus").Text.Contains("已就绪"), Named<TextBlock>(main, "AsrSetupStatus").Text);
        Assert(File.ReadAllLines(Path.Combine(root, "fixture-profiles")).SequenceEqual(["asr-cpu", "rank-cpu", "asr-cpu"]),
            "Retry did not limit work to the failed provider.");

        Click("PrepareEnvironmentButton");
        Click("CancelEnvironmentButton");
        Finish();
        Assert(Named<TextBlock>(main, "EnvironmentSetupStatus").Text.Contains("已取消"), "Cancelled setup reported success.");
        var reopened = new MainWindow();
        Load(reopened);
        var rankPython = (TextBox)Named<CandidatePlanCard>(reopened, "CandidateCard").FindName("RankPython");
        Assert(rankPython.Text == python &&
               Named<TextBox>(reopened, "AsrPythonPathBox").Text == python, "Restart did not restore interpreters.");
        Assert(!reopened.IsVisible && !reopened.IsLoaded, "The test presented a window.");
        Console.WriteLine("Offscreen environment setup preserved valid custom tools, diagnosed real media, isolated an ASR failure, registered ranking, retried ASR alone, cancelled, and restored both interpreters.");
    }
}
