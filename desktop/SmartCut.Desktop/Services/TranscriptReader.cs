using System.IO;
using System.Text.Json;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop.Services;

internal sealed record TranscriptEvidence(string Language, TranscriptSegmentDraft[] Rows);

internal static class TranscriptReader
{
    // Mirror the Rust evidence limits. Only the four columns displayed by the desktop outlive parsing.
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
            rows[index++] = new TranscriptSegmentDraft(start / 1000d, end / 1000d, text, segment.GetProperty("words").GetArrayLength());
        }
        return new TranscriptEvidence(root.GetProperty("language").GetString() ?? "语言未知", rows);
    }, token);
}
