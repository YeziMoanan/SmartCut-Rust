using System.Diagnostics;
using System.IO;

namespace SmartCut.Desktop.Services;

public sealed record CliResult(int ExitCode, IReadOnlyList<string> Output, IReadOnlyList<string> Error)
{
    public string? LastJsonLine => Output.LastOrDefault(line =>
    {
        var trimmed = line.Trim();
        return trimmed.StartsWith('{') && trimmed.EndsWith('}');
    });
}

public sealed class CliClient
{
    private readonly string _executable;

    public CliClient(string executable) => _executable = executable;

    public async Task<CliResult> RunAsync(
        IReadOnlyList<string> arguments,
        Action<string>? onOutput,
        Action<string>? onError,
        CancellationToken cancellationToken,
        string? rankingApiKey = null)
    {
        var startInfo = new ProcessStartInfo
        {
            FileName = _executable,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            StandardOutputEncoding = System.Text.Encoding.UTF8,
            StandardErrorEncoding = System.Text.Encoding.UTF8,
        };
        foreach (var argument in arguments)
            startInfo.ArgumentList.Add(argument);
        if (rankingApiKey is not null)
            startInfo.Environment["SMARTCUT_RANK_API_KEY"] = rankingApiKey;

        using var process = new Process { StartInfo = startInfo, EnableRaisingEvents = true };
        var output = new List<string>();
        var error = new List<string>();
        try
        {
            if (!process.Start())
                throw new InvalidOperationException("无法启动 SmartCut Rust CLI。");
        }
        catch (Exception ex) when (ex is not InvalidOperationException)
        {
            throw new InvalidOperationException($"无法启动 CLI：{_executable}。请先在仓库根目录运行 cargo build -p smartcut-cli。", ex);
        }

        var stdoutTask = ReadLinesAsync(process.StandardOutput, output, onOutput);
        var stderrTask = ReadLinesAsync(process.StandardError, error, onError);
        var exitTask = process.WaitForExitAsync();
        if (cancellationToken.CanBeCanceled)
        {
            var cancellationTask = Task.Delay(Timeout.InfiniteTimeSpan, cancellationToken);
            if (await Task.WhenAny(exitTask, cancellationTask).ConfigureAwait(false) == cancellationTask)
            {
                try
                {
                    await process.StandardInput.WriteLineAsync("cancel").ConfigureAwait(false);
                    await process.StandardInput.FlushAsync().ConfigureAwait(false);
                    process.StandardInput.Close();
                }
                catch (InvalidOperationException) { }
                catch (IOException) { }

                var gracefulExit = await Task.WhenAny(exitTask, Task.Delay(TimeSpan.FromSeconds(15))).ConfigureAwait(false);
                if (gracefulExit != exitTask)
                {
                    try { process.Kill(entireProcessTree: true); }
                    catch (InvalidOperationException) { }
                    catch (System.ComponentModel.Win32Exception) { }
                }
                await exitTask.ConfigureAwait(false);
                await Task.WhenAll(stdoutTask, stderrTask).ConfigureAwait(false);
                throw new OperationCanceledException(cancellationToken);
            }
        }

        await exitTask.ConfigureAwait(false);
        process.StandardInput.Close();
        await Task.WhenAll(stdoutTask, stderrTask).ConfigureAwait(false);
        return new CliResult(process.ExitCode, output, error);
    }

    private static async Task ReadLinesAsync(StreamReader reader, List<string> destination, Action<string>? callback)
    {
        while (await reader.ReadLineAsync().ConfigureAwait(false) is { } line)
        {
            lock (destination) destination.Add(line);
            callback?.Invoke(line);
        }
    }
}
