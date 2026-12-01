using System.IO;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace SmartCut.Desktop.Services;

internal sealed record CandidateSpan(long StartMs, long EndMs)
{
    [JsonIgnore] public double StartSeconds => StartMs / 1000d;
    [JsonIgnore] public double EndSeconds => EndMs / 1000d;
}

internal sealed record SuggestionRequest(long DurationMs, int TargetPercent, CandidateSpan[] Speech, CandidateSpan[] Quiet, CandidateSpan[] Locked);
internal sealed record SuggestionReply(CandidateSpan[] Keep, long EffectiveMs, long TargetMs, long ActualMs, long ProtectedMs, long SourceMs, int TargetPercent, string Reason);

internal static class SuggestionClient
{
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);

    internal static async Task<SuggestionReply> PreviewAsync(string cli, SuggestionRequest request, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        var path = Path.Combine(Path.GetTempPath(), $"smartcut-candidate-{Guid.NewGuid():N}.json");
        try
        {
            await using (var file = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                             64 * 1024, FileOptions.Asynchronous | FileOptions.SequentialScan))
                await JsonSerializer.SerializeAsync(file, request, Json, token).ConfigureAwait(false);
            var reply = await new CliClient(cli).RunAsync(["suggest-plan", "--request", path, "--json"], null, null, token).ConfigureAwait(false);
            token.ThrowIfCancellationRequested();
            var line = reply.LastJsonLine;
            if (line is null || line.Length > 32 * 1024 * 1024) throw new InvalidDataException("候选结果为空或超过大小限制。");
            using var doc = JsonDocument.Parse(line);
            var root = doc.RootElement;
            if (reply.ExitCode != 0 || !root.TryGetProperty("ok", out var ok) || ok.ValueKind != JsonValueKind.True)
                throw new InvalidDataException(root.TryGetProperty("error", out var err) && err.TryGetProperty("message", out var msg)
                    ? msg.GetString() : "无法生成候选。");
            var result = root.GetProperty("suggestion").Deserialize<SuggestionReply>(Json);
            if (result?.Keep is not { Length: > 0 and <= 200_000 } || result.SourceMs != request.DurationMs ||
                result.TargetPercent != request.TargetPercent || result.EffectiveMs < 0 || result.EffectiveMs > result.SourceMs ||
                result.TargetMs < 0 || result.TargetMs > result.SourceMs || result.ProtectedMs < 0 || result.ProtectedMs > result.ActualMs ||
                string.IsNullOrWhiteSpace(result.Reason)) throw new InvalidDataException("候选摘要与请求不一致。");
            long previous = 0, actual = 0;
            foreach (var span in result.Keep)
            {
                token.ThrowIfCancellationRequested();
                if (span is null || span.StartMs < previous || span.EndMs <= span.StartMs || span.EndMs > request.DurationMs)
                    throw new InvalidDataException("候选保留区间越界或重叠。");
                actual += span.EndMs - span.StartMs;
                previous = span.EndMs;
            }
            if (actual != result.ActualMs) throw new InvalidDataException("候选时长与保留区间不一致。");
            return result;
        }
        finally { File.Delete(path); }
    }
}
