namespace SmartCut.Desktop.Models;

public sealed record TranscriptSegmentDraft(
    double StartSeconds,
    double EndSeconds,
    string Text,
    int WordCount);
