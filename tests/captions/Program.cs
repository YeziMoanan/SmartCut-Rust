using System.Text.Json;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

static void Require(bool ok, string message)
{
    if (!ok) throw new InvalidOperationException(message);
}

var pieces = new[] { " 我们", "今天", "按照", "原来的", "计划", "一起", "乘坐", "G", "12", "3", "次", "列车，",
    "明天", "她", "们", "会在", "上海", "站台", "带着", "3", ".", "14", "元", "车票", "等候。" };
var words = pieces.Select((text,i) => new TimedWord(100 * i, 100 * i + 90, text)).ToArray();
var row = new TranscriptSegmentDraft(0,2.55,string.Concat(pieces).Trim(),words.Length,words);
var captions = CaptionBreaker.Split(row, []).ToArray();
Require(captions.Length >= 2 && captions.All(c => c.Text.Length <= 20), "long Chinese sentence should break near 15 characters");
Require(string.Concat(captions.Select(c=>c.Text)) == row.Text, "raw text changed");
foreach (var noun in new[] {"G123", "她们", "3.14元"}) Require(captions.Any(c=>c.Text.Contains(noun)), $"split {noun}");
Require(captions.All(c => c.Words is {Length: > 0} && string.Concat(c.Words.Select(w => w.Text)).Trim() == c.Text.Trim()), "caption word evidence lost");
Require(captions[0].StartSeconds == row.StartSeconds && captions[^1].EndSeconds == row.EndSeconds, "segment edges changed");
foreach (var c in captions.Skip(1)) Require(words.Any(w=>w.StartMs / 1000.0 == c.StartSeconds), "invented start time");
foreach (var c in captions.SkipLast(1)) Require(words.Any(w=>w.EndMs / 1000.0 == c.EndSeconds), "invented end time");
var locked = CaptionBreaker.Split(row,[1195]).ToArray();
Require(locked.Any(c=>c.EndSeconds == 1.19) && locked.Any(c=>c.StartSeconds == 1.2), "missing lock boundary");
foreach (var fallback in new[] {row with { Words = null }, row with { Text = "校对后的人称" }, row with { Words = [..words.Take(1), words[1] with { StartMs=10 }, ..words.Skip(2)] }})
    Require(CaptionBreaker.Split(fallback, []).Single().Text == fallback.Text, "fallback lost original sentence");
Require(CaptionBreaker.Split(row,[115]).Single().Text == row.Text, "lock inside a word should keep original row");
var path = Path.GetTempFileName();
try
{
    var incomplete = new {schemaVersion=1,protocolVersion=1,language="zh",segments=new object[] {
        new {startMs=0,endMs=600,text="旧缓存"},
        new {startMs=600,endMs=850,text="无时间",words=new[]{new {text="无时间"}}}
    }};
    await File.WriteAllTextAsync(path,JsonSerializer.Serialize(incomplete));
    var evidence = await TranscriptReader.ReadAsync(path,CancellationToken.None);
    Require(evidence.Rows.Length == 2 && evidence.Rows.All(r=>CaptionBreaker.Split(r,[]).Single().Text == r.Text),"legacy cache did not load");
    if (args.Length > 0)
    {
        var real = await TranscriptReader.ReadAsync(args[0],CancellationToken.None);
        foreach (var segment in real.Rows)
            Require(string.Concat(CaptionBreaker.Split(segment,[]).Select(c=>c.Text)) == segment.Text,"real transcript mismatch");
        Console.WriteLine($"Validated {real.Rows.Length} segments of local transcription evidence.");
    }
} finally { File.Delete(path); }
Console.WriteLine("Verified caption text, measured timestamps, numeric and pronoun boundaries, manual locks and older caches.");
