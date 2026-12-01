using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;

namespace SmartCut.Desktop.Services;

internal static class EnvironmentSetup
{
    public static string Root => Environment.GetEnvironmentVariable("SMARTCUT_ENVIRONMENT_ROOT") is { Length: > 0 } directory
        ? Path.GetFullPath(directory)
        : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "SmartCut-Rust", "environment");

    public static async Task<JsonElement> ReadReportAsync(string path, CancellationToken token)
    {
        using var reader = new StreamReader(path, Encoding.UTF8, detectEncodingFromByteOrderMarks: true);
        if (reader.BaseStream.Length > 65536) throw new InvalidDataException("环境报告过大。");
        using var document = JsonDocument.Parse(await reader.ReadToEndAsync(token));
        if (document.RootElement.ValueKind != JsonValueKind.Object)
            throw new InvalidDataException("环境脚本返回了无效报告。");
        return document.RootElement.Clone();
    }

    public static string RequiredExecutable(JsonElement report, string name)
    {
        if (report.TryGetProperty(name, out var field) && field.ValueKind == JsonValueKind.String &&
            field.GetString() is { } path && Path.IsPathFullyQualified(path) && File.Exists(path))
            return path;
        throw new InvalidDataException($"环境报告中没有可用的 {name} 路径。");
    }

    public static async Task<JsonElement> RunAsync(string scriptName, Dictionary<string, string> options,
        IProgress<string> progress, CancellationToken token)
    {
        var script = Path.Combine(AppContext.BaseDirectory, scriptName);
        if (!File.Exists(script)) throw new FileNotFoundException($"找不到 {scriptName}，请重新解压完整的 SmartCut 发行包。");
        var report = Path.Combine(Path.GetTempPath(), $"smartcut-environment-{Guid.NewGuid():N}.json");
        var start = new ProcessStartInfo
        {
            FileName = Path.Combine(Environment.SystemDirectory, @"WindowsPowerShell\v1.0\powershell.exe"),
            WorkingDirectory = AppContext.BaseDirectory,
            UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardOutput = true, RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8,
        };
        foreach (var arg in new[] { "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                                    "-File", script, "-Root", Root, "-ReportPath", report })
            start.ArgumentList.Add(arg);
        foreach (var (key, value) in options.Where(entry => !string.IsNullOrWhiteSpace(entry.Value)))
        {
            start.ArgumentList.Add(key);
            start.ArgumentList.Add(value);
        }
        token.ThrowIfCancellationRequested();
        using var process = Process.Start(start) ?? throw new IOException("无法启动环境准备脚本。");
        try
        {
            var stdout = DrainAsync(process.StandardOutput, progress);
            var stderr = DrainAsync(process.StandardError, progress);
            try { await process.WaitForExitAsync(token).ConfigureAwait(false); }
            catch (OperationCanceledException)
            {
                try { process.Kill(entireProcessTree: true); }
                catch (InvalidOperationException) { /* Already exited. */ }
                await process.WaitForExitAsync().ConfigureAwait(false);
                await Task.WhenAll(stdout, stderr).ConfigureAwait(false);
                throw;
            }
            var lines = await Task.WhenAll(stdout, stderr).ConfigureAwait(false);
            if (process.ExitCode != 0)
                throw new InvalidOperationException(lines[1] ?? lines[0] ?? $"环境脚本返回 {process.ExitCode}。");
            token.ThrowIfCancellationRequested();
            if (!File.Exists(report)) throw new InvalidDataException("环境脚本未生成完成报告，可再次尝试。");
            return await ReadReportAsync(report, token).ConfigureAwait(false);
        }
        finally
        {
            try { File.Delete(report); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    private static async Task<string?> DrainAsync(StreamReader reader, IProgress<string> progress)
    {
        string? first = null;
        while (await reader.ReadLineAsync().ConfigureAwait(false) is { } line)
        {
            var text = line.Trim();
            if (text.Length == 0) continue;
            if (text.Length > 500) text = text[..500] + "…";
            first ??= text;
            progress.Report(text);
        }
        return first;
    }
}
