using System.IO;
using System.Text.Json;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop.Services;

internal sealed record TranscriptEvidence(string Language, TranscriptSegmentDraft[] Rows);

internal static class TranscriptReader
{
    // Keep word evidence for caption review; discard the parsed JSON after loading.
    private const long MaxResultBytes = 64L * 1024 * 1024;
    private const int MaxSegments = 200_000;

    internal static Task<TranscriptEvidence> ReadAsync(string path, CancellationToken token) => Task.Run(async () =>
    {
        await using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read,
            bufferSize: 65_536, FileOptions.Asynchronous | FileOptions.SequentialScan);
        if (stream.Length is 0 or > MaxResultBytes) throw new InvalidDataException("转写文件为空或超过 64 MiB。");
        using var document = await JsonDocument.ParseAsync(stream, cancellationToken: token).ConfigureAwait(false);
        var root = document.RootElement;
        if (root.GetProperty("schemaVersion").GetInt32() != 1 || root.GetProperty("protocolVersion").GetInt32() != 1)
            throw new InvalidDataException("转写文件版本不兼容。");
        var segments = root.GetProperty("segments");
        var count = segments.GetArrayLength();
        if (count > MaxSegments) throw new InvalidDataException("转写片段数超过限制。");
        var rows = new TranscriptSegmentDraft[count];
        var index = 0;
        foreach (var segment in segments.EnumerateArray())
        {
            token.ThrowIfCancellationRequested();
            var start = segment.GetProperty("startMs").GetInt64();
            var end = segment.GetProperty("endMs").GetInt64();
            var text = segment.GetProperty("text").GetString();
            if (start < 0 || end <= start || string.IsNullOrWhiteSpace(text))
                throw new InvalidDataException($"第 {index + 1} 段转写缺少有效时间或文字。");
            var words = ReadWords(segment, out var wordCount);
            rows[index++] = new TranscriptSegmentDraft(start / 1000d, end / 1000d, text, wordCount, words);
        }
        return new TranscriptEvidence(root.GetProperty("language").GetString() ?? "语言未知", rows);
    }, token);

    private static TimedWord[]? ReadWords(JsonElement segment, out int count)
    {
        count = 0;
        if (!segment.TryGetProperty("words", out var list) || list.ValueKind != JsonValueKind.Array) return null;
        count = list.GetArrayLength();
        var words = new TimedWord[count];
        var index = 0;
        foreach (var entry in list.EnumerateArray())
        {
            if (entry.ValueKind != JsonValueKind.Object
                || !entry.TryGetProperty("startMs", out var start) || start.ValueKind != JsonValueKind.Number || !start.TryGetInt64(out var startMs)
                || !entry.TryGetProperty("endMs", out var end) || end.ValueKind != JsonValueKind.Number || !end.TryGetInt64(out var endMs)
                || !entry.TryGetProperty("text", out var text) || text.ValueKind != JsonValueKind.String)
                return null;
            words[index++] = new TimedWord(startMs, endMs, text.GetString()!);
        }
        return words;
    }
}
