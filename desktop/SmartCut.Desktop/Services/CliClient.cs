using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;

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
        var requestId = Guid.NewGuid().ToString("N");
        var name = "smartcut-" + requestId;
        using var pipe = new NamedPipeServerStream(name, PipeDirection.InOut, 1,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
        var parameters = new Dictionary<string, string>();
        for (var i = 1; i < arguments.Count; i++)
        {
            var key = arguments[i].TrimStart('-');
            parameters[key] = key is "json" or "cache-only" or "default" ? "true" : arguments[++i];
        }
        var request = JsonSerializer.Serialize(new { schema = 1, requestId, method = arguments[0], @params = parameters });
        startInfo.ArgumentList.Add("pipe");
        startInfo.ArgumentList.Add("--name");
        startInfo.ArgumentList.Add(name);
        startInfo.Environment.Remove("SMARTCUT_RANK_API_KEY");
        if (!string.IsNullOrEmpty(rankingApiKey))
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

        using (var handshake = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken))
        {
            handshake.CancelAfter(TimeSpan.FromSeconds(8));
            try
            {
                var connection = pipe.WaitForConnectionAsync(handshake.Token);
                if (await Task.WhenAny(connection, process.WaitForExitAsync(handshake.Token)).ConfigureAwait(false) != connection)
                {
                    handshake.Cancel();
                    throw new IOException("Rust 服务未连接任务管道，请检查桌面与 CLI 的版本。");
                }
                await connection.ConfigureAwait(false);
                using var writer = new StreamWriter(pipe, new UTF8Encoding(false), 4096, leaveOpen:true) { AutoFlush = true };
                await writer.WriteLineAsync(request.AsMemory(), handshake.Token).ConfigureAwait(false);
                using var reader = new StreamReader(pipe, Encoding.UTF8, false, 4096, leaveOpen:true);
                var line = await reader.ReadLineAsync(handshake.Token).ConfigureAwait(false) ?? throw new IOException("任务握手中断。");
                using var reply = JsonDocument.Parse(line);
                if (reply.RootElement.GetProperty("schema").GetInt32() != 1 || reply.RootElement.GetProperty("requestId").GetString() != requestId)
                    throw new IOException("任务协议版本或请求编号不匹配。");
            }
            catch
            {
                try { if (!process.HasExited) process.Kill(entireProcessTree:true); } catch (InvalidOperationException) { }
                cancellationToken.ThrowIfCancellationRequested();
                throw;
            }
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
            lock (destination)
            {
                if (destination.Count >= 128) destination.RemoveRange(0, 64);
                destination.Add(line);
            }
            callback?.Invoke(line);
        }
    }
}
