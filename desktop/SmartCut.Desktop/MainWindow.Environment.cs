using System.IO;
using System.Text.Json;
using System.Windows;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private bool _readingInitialTools;
    private CancellationTokenSource? _environmentCancellation;
    private Task? _environmentTask;

    private void UpdateEnvironmentControls()
    {
        if (RankSetupStatus is null) return;
        var idle = _editorEnabled && !_readingInitialTools && !_isClosing && !_closePending && _environmentCancellation is null;
        SaveToolsButton.IsEnabled = ChooseFfmpegButton.IsEnabled = ChooseFfprobeButton.IsEnabled = idle;
        FfmpegPathBox.IsEnabled = FfprobePathBox.IsEnabled = RefreshDiagnosticsButton.IsEnabled = idle;
        var canPrepare = idle && _transcriptionCancellation is null && !_savingAsrConfig && !_preparingModel
            && _calculatingCandidate is null && _preferenceSession is null;
        PrepareEnvironmentButton.IsEnabled = IncludeAsrEnvironment.IsEnabled = IncludeRankEnvironment.IsEnabled = canPrepare;
        RetryAsrEnvironmentButton.IsEnabled = RetryRankEnvironmentButton.IsEnabled = canPrepare;
        CancelEnvironmentButton.Visibility = _environmentCancellation is null ? Visibility.Collapsed : Visibility.Visible;
        CancelEnvironmentButton.IsEnabled = _environmentCancellation is { IsCancellationRequested: false };
    }

    private async void PrepareEnvironment_Click(object sender, RoutedEventArgs e) =>
        await StartEnvironmentAsync(null);

    private async void RetryEnvironment_Click(object sender, RoutedEventArgs e) =>
        await StartEnvironmentAsync((string)((FrameworkElement)sender).Tag);

    private void CancelEnvironment_Click(object sender, RoutedEventArgs e)
    {
        _environmentCancellation?.Cancel();
        UpdateEnvironmentControls();
    }

    private async Task StartEnvironmentAsync(string? retryProfile)
    {
        if (!PrepareEnvironmentButton.IsEnabled || _environmentCancellation is not null) return;
        using var cancellation = new CancellationTokenSource();
        _environmentCancellation = cancellation;
        UpdateTranscriptionControls();
        try
        {
            _environmentTask = PrepareEnvironmentAsync(retryProfile, cancellation.Token);
            await _environmentTask;
        }
        finally
        {
            _environmentCancellation = null;
            _environmentTask = null;
            UpdateTranscriptionControls();
        }
    }

    private async Task PrepareEnvironmentAsync(string? retryProfile, CancellationToken token)
    {
        if (retryProfile is null)
        {
            EnvironmentSetupStatus.Visibility = Visibility.Visible;
            try
            {
                var report = await RunEnvironmentStageAsync("Setup-SmartCut.ps1", new()
                {
                    ["-FfmpegPath"] = FfmpegPathBox.Text.Trim(), ["-FfprobePath"] = FfprobePathBox.Text.Trim(),
                }, EnvironmentSetupStatus, "正在检查基础环境…", token);
                var ffmpeg = EnvironmentSetup.RequiredExecutable(report, "ffmpeg");
                var ffprobe = EnvironmentSetup.RequiredExecutable(report, "ffprobe");
                EnvironmentSetup.RequiredExecutable(report, "dotnet");
                token.ThrowIfCancellationRequested();
                await SavePreparedToolsAsync(ffmpeg, ffprobe);
                FfmpegPathBox.Text = ffmpeg;
                FfprobePathBox.Text = ffprobe;
                if (!await RefreshDiagnosticsAsync()) throw new InvalidDataException("媒体工具未通过体检，请查看下方诊断后重试。");
                EnvironmentSetupStatus.Text = "基础环境已就绪，可以导入和导出视频。";
            }
            catch (OperationCanceledException)
            {
                EnvironmentSetupStatus.Text = "已取消基础环境准备。可以再次点击补齐。";
                return;
            }
            catch (Exception ex)
            {
                EnvironmentSetupStatus.Text = $"基础环境准备失败：{ex.Message}";
                return;
            }
        }
        if (retryProfile == "asr-cpu" || (retryProfile is null && IncludeAsrEnvironment.IsChecked == true))
            await PreparePythonEnvironmentAsync("asr-cpu", token);
        if (retryProfile == "rank-cpu" || (retryProfile is null && IncludeRankEnvironment.IsChecked == true))
            await PreparePythonEnvironmentAsync("rank-cpu", token);
    }

    private async Task PreparePythonEnvironmentAsync(string profile, CancellationToken token)
    {
        var asr = profile == "asr-cpu";
        var label = asr ? "语音识别" : "本地模型排序";
        var pathBox = asr ? AsrPythonPathBox : CandidateCard.RankPython;
        var status = asr ? AsrSetupStatus : RankSetupStatus;
        var retry = asr ? RetryAsrEnvironmentButton : RetryRankEnvironmentButton;
        status.Visibility = Visibility.Visible;
        retry.Visibility = Visibility.Collapsed;
        try
        {
            token.ThrowIfCancellationRequested();
            var report = await RunEnvironmentStageAsync("Setup-SmartCutAI.ps1", new()
            {
                ["-Profile"] = profile, ["-PythonPath"] = pathBox.Text.Trim(),
            }, status, $"正在检查{label}环境…", token);
            if (FindString(report, "profile") != profile) throw new InvalidDataException("环境报告与所选功能不符。");
            var selected = EnvironmentSetup.RequiredExecutable(report, "python");
            token.ThrowIfCancellationRequested();
            await RequireSettingsSaveAsync([asr ? "set-asr-config" : "set-rank-python", "--python", selected, "--json"]);
            pathBox.Text = selected;
            status.Text = $"{label}环境已就绪，可在模型卡中选择或下载模型。";
        }
        catch (OperationCanceledException)
        {
            status.Text = $"{label}环境准备已取消。";
            retry.Visibility = Visibility.Visible;
        }
        catch (Exception ex)
        {
            status.Text = $"{label}环境准备失败：{ex.Message}";
            retry.Visibility = Visibility.Visible;
        }
    }

    private static async Task<JsonElement> RunEnvironmentStageAsync(string script, Dictionary<string, string> options,
        System.Windows.Controls.TextBlock status, string message, CancellationToken token)
    {
        status.Text = message;
        var active = true;
        var progress = new Progress<string>(line =>
        {
            if (active && !token.IsCancellationRequested) status.Text = line;
        });
        try { return await EnvironmentSetup.RunAsync(script, options, progress, token); }
        finally { active = false; }
    }

    private Task SavePreparedToolsAsync(string ffmpeg, string ffprobe) =>
        RequireSettingsSaveAsync(["set-tools", "--ffmpeg", ffmpeg, "--ffprobe", ffprobe, "--json"]);

    private async Task RequireSettingsSaveAsync(string[] args)
    {
        var result = await RunCliAsync(args, CancellationToken.None);
        using var doc = ParseLastJson(result);
        if (result.ExitCode != 0 || doc is null || !ReadOk(doc.RootElement))
        {
            var detail = doc is not null && FindObject(doc.RootElement, "error") is { } error ? FindString(error, "message") : null;
            throw new IOException(detail ?? result.Error.LastOrDefault() ?? "未能保存环境设置到任务库。");
        }
    }

    private static bool MediaReady(JsonElement diagnostics) =>
        FindPropertyByName(diagnostics, "outputEncoders") is { } encoders && FindBoolean(encoders, "ready") == true &&
        ToolResponds(diagnostics, "ffmpeg") && ToolResponds(diagnostics, "ffprobe");

    private static bool ToolResponds(JsonElement diagnostics, string name) =>
        FindPropertyByName(diagnostics, name) is { } tool &&
        FindString(tool, "version")?.StartsWith(name + " version ", StringComparison.OrdinalIgnoreCase) == true;

    private async Task<bool> AdoptPreparedToolsAsync(JsonElement diagnostics)
    {
        try
        {
            var path = Path.Combine(EnvironmentSetup.Root, "ready.json");
            if (!File.Exists(path)) return false;
            var report = await EnvironmentSetup.ReadReportAsync(path, CancellationToken.None);
            var configuredFfmpeg = FindConfiguredToolPath(diagnostics, "ffmpeg");
            var configuredFfprobe = FindConfiguredToolPath(diagnostics, "ffprobe");
            var keepFfmpeg = !string.IsNullOrWhiteSpace(configuredFfmpeg) && ToolResponds(diagnostics, "ffmpeg")
                && FindPropertyByName(diagnostics, "outputEncoders") is { } encoders && FindBoolean(encoders, "ready") == true;
            var keepFfprobe = !string.IsNullOrWhiteSpace(configuredFfprobe) && ToolResponds(diagnostics, "ffprobe");
            if (keepFfmpeg && keepFfprobe) return false;
            var ffmpeg = keepFfmpeg ? configuredFfmpeg! : EnvironmentSetup.RequiredExecutable(report, "ffmpeg");
            var ffprobe = keepFfprobe ? configuredFfprobe! : EnvironmentSetup.RequiredExecutable(report, "ffprobe");
            // A report can outlive the files it checked. Probe the exact proposed pair before saving anything.
            var result = await RunCliAsync(["diagnostics", "--ffmpeg", ffmpeg, "--ffprobe", ffprobe, "--json"], CancellationToken.None);
            using var doc = ParseLastJson(result);
            if (result.ExitCode != 0 || doc is null || !MediaReady(doc.RootElement))
                throw new InvalidDataException("之前准备的媒体工具已不可用。");
            await SavePreparedToolsAsync(ffmpeg, ffprobe);
            return true;
        }
        catch (Exception ex)
        {
            EnvironmentSetupStatus.Visibility = Visibility.Visible;
            EnvironmentSetupStatus.Text = $"无法采用上次的环境：{ex.Message} 可点击“一键补齐环境”重试。";
            return false;
        }
    }
}
