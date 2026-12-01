namespace SmartCut.Desktop.Models;

public sealed record TimedWord(long StartMs, long EndMs, string Text);

public sealed record TranscriptSegmentDraft(
    double StartSeconds,
    double EndSeconds,
    string Text,
    int WordCount,
    TimedWord[]? Words = null);
