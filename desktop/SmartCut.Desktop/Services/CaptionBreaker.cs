using System.Globalization;
using SmartCut.Desktop.Models;

namespace SmartCut.Desktop.Services;

internal readonly record struct CaptionSpan(double StartSeconds, double EndSeconds, string Text, TimedWord[]? Words = null);

internal static class CaptionBreaker
{
    private const int Target = 15;
    private const string EndPunctuation = "，、。：；！？,.!?;:";

    internal static IEnumerable<CaptionSpan> Split(TranscriptSegmentDraft row, long[] sortedEdges)
    {
        var whole = new CaptionSpan(row.StartSeconds, row.EndSeconds, row.Text, row.Words);
        var words = row.Words;
        if (words is not { Length: > 1 }) return [whole];
        var original = string.Concat(words.Select(w => w.Text));
        // The worker trims segment text but preserves word text, including English spaces.
        var trimLeft = original.Length - original.TrimStart().Length;
        if (!string.Equals(original.Trim(), row.Text, StringComparison.Ordinal)) return [whole];
        var start = (long)Math.Round(row.StartSeconds * 1000);
        var end = (long)Math.Round(row.EndSeconds * 1000);
        long previous = start;
        var offsets = new int[words.Length + 1];
        var boundaries = new int[words.Length + 1];
        var textOffset = 0;
        var cursor = Array.BinarySearch(sortedEdges, start);
        cursor = cursor >= 0 ? cursor + 1 : ~cursor;
        if (cursor < sortedEdges.Length && sortedEdges[cursor] < words[0].StartMs) return [whole];
        for (var i = 0; i < words.Length; i++)
        {
            var w = words[i];
            if (w.StartMs < previous || w.EndMs <= w.StartMs || w.EndMs > end || string.IsNullOrWhiteSpace(w.Text)) return [whole];
            if (cursor < sortedEdges.Length && sortedEdges[cursor] < end && sortedEdges[cursor] < w.EndMs)
            {
                if (i == 0 || sortedEdges[cursor] > w.StartMs) return [whole]; // Boundary cuts a word.
                boundaries[i] = 1;
                while (cursor < sortedEdges.Length && sortedEdges[cursor] <= w.StartMs) cursor++;
                if (cursor < sortedEdges.Length && sortedEdges[cursor] < w.EndMs) return [whole];
            }
            previous = w.EndMs;
            textOffset += w.Text.Length;
            offsets[i + 1] = Math.Clamp(textOffset - trimLeft, 0, row.Text.Length);
        }
        if (cursor < sortedEdges.Length && sortedEdges[cursor] < end) return [whole];
        var result = new List<CaptionSpan>();
        var limit = 0;
        for (var first = 0; first < words.Length;)
        {
            if (first == limit)
            {
                limit++;
                while (limit < words.Length && boundaries[limit] == 0) limit++;
            }
            var last = ChooseEnd(row.Text, offsets, first, limit);
            if (last == limit && limit < words.Length && !CanBreak(row.Text, offsets[last])) return [whole];
            var text = row.Text[offsets[first]..offsets[last]];
            var a = first == 0 ? row.StartSeconds : words[first].StartMs / 1000d;
            var b = last == words.Length ? row.EndSeconds : words[last - 1].EndMs / 1000d;
            result.Add(new CaptionSpan(a, b, text, words[first..last]));
            first = last;
        }
        return result;
    }

    private static int ChooseEnd(string text, int[] offsets, int first, int limit)
    {
        int best = limit, score = int.MaxValue;
        int length = 0;
        for (int i = first + 1; i <= limit; i++)
        {
            var value = text.AsSpan(offsets[i-1], offsets[i] - offsets[i-1]);
            foreach (var _ in value.EnumerateRunes()) length++;
            if (i == limit && length <= Target + 3) return limit;
            if (i != limit && !CanBreak(text, offsets[i])) continue;
            var punctuation = value.Length > 0 && EndPunctuation.Contains(value[^1]);
            var cost = Math.Abs(length - Target) - (punctuation ? 4 : 0);
            if (cost < score) { score = cost; best = i; }
            if (length > Target + 5) break;
        }
        return best;
    }

    private static bool CanBreak(string text, int offset)
    {
        if (offset <= 0 || offset >= text.Length) return true;
        var left = text[offset - 1];
        var right = text[offset];
        if (char.IsLowSurrogate(right) || CharUnicodeInfo.GetUnicodeCategory(text, offset) is
            UnicodeCategory.NonSpacingMark or UnicodeCategory.SpacingCombiningMark || EndPunctuation.Contains(right)) return false;
        if (char.IsAsciiLetterOrDigit(left) && char.IsAsciiLetterOrDigit(right)) return false;
        if (char.IsDigit(left) && "%％年月日时点分秒万亿元".Contains(right)) return false;
        if (".,:，．".Contains(left) && offset >= 2 && char.IsDigit(text[offset - 2]) && char.IsDigit(right)) return false;
        return right != '们' || !"你我他她它咱".Contains(left);
    }
}
