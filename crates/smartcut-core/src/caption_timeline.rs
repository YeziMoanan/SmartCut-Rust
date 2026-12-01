use crate::{EditPlan, SubtitleCue, TimeBase, TimeRange, format_srt_timestamp};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionWord {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct CaptionTimeline {
    /// Fragments in output time, with the source subtitle's zero-based index.
    pub rows: Vec<(usize, SubtitleCue)>,
    pub needs_review: Vec<usize>,
    pub outside: Vec<usize>,
    pub remapped: Vec<usize>,
}

impl CaptionTimeline {
    pub fn srt(&self, base: TimeBase) -> String {
        let mut srt = String::new();
        for (i, (_, row)) in self.rows.iter().enumerate() {
            writeln!(
                srt,
                "{}\n{} --> {}\n{}\n",
                i + 1,
                format_srt_timestamp(base.ticks_to_seconds(row.start)),
                format_srt_timestamp(base.ticks_to_seconds(row.end)),
                row.text.trim()
            )
            .unwrap();
        }
        srt
    }
}

#[derive(Clone, Copy)]
struct Span {
    source: TimeRange,
    output: i64,
}

impl Span {
    fn project(self, time: i64) -> i64 {
        self.output + (time - self.source.start)
    }
}

impl EditPlan {
    /// Project the frozen source evidence onto actual retained audio. A clipped
    /// word or stale transcription cannot safely be represented as printed text.
    pub fn caption_timeline(&self) -> CaptionTimeline {
        let mut spans: Vec<Span> = Vec::with_capacity(self.keep.len());
        let mut output = 0;
        for range in &self.keep {
            if let Some(last) = spans
                .last_mut()
                .filter(|last| last.source.end == range.start)
            {
                last.source.end = range.end;
            } else {
                spans.push(Span {
                    source: *range,
                    output,
                });
            }
            output += range.duration();
        }
        let mut timeline = CaptionTimeline::default();
        for (index, cue) in self.subtitles.iter().enumerate() {
            let i = spans.partition_point(|span| span.source.end <= cue.start);
            let Some(first) = spans.get(i).filter(|span| span.source.start < cue.end) else {
                timeline.outside.push(index);
                continue;
            };
            if first.source.start <= cue.start && cue.end <= first.source.end {
                timeline.rows.push((
                    index,
                    SubtitleCue::new(first.project(cue.start), first.project(cue.end), &cue.text),
                ));
                continue;
            }
            match project_words(cue, &spans[i..], self.time_base) {
                Some(parts) if !parts.is_empty() => {
                    timeline.remapped.push(index);
                    timeline
                        .rows
                        .extend(parts.into_iter().map(|part| (index, part)));
                }
                Some(_) => timeline.outside.push(index),
                None => timeline.needs_review.push(index),
            }
        }
        timeline
            .rows
            .sort_by_key(|(index, row)| (row.start, *index));
        timeline
    }
}

fn project_words(cue: &SubtitleCue, spans: &[Span], base: TimeBase) -> Option<Vec<SubtitleCue>> {
    let mut text = String::new();
    let mut previous = cue.start;
    let mut fragments = Vec::new();
    let mut run: Option<(usize, i64, i64, String)> = None;
    let mut i = 0;
    let finish = |run: &mut Option<(usize, i64, i64, String)>, fragments: &mut Vec<SubtitleCue>| {
        if let Some((_, a, b, text)) = run.take() {
            fragments.push(SubtitleCue::new(a, b, text.trim()));
        }
    };
    for word in &cue.words {
        let a = base.seconds_to_ticks(word.start_ms as f64 / 1000.0)?;
        let b = base.seconds_to_ticks(word.end_ms as f64 / 1000.0)?;
        if a < previous || b <= a || b > cue.end || word.text.trim().is_empty() {
            return None;
        }
        previous = b;
        text.push_str(&word.text);
        while i < spans.len() && spans[i].source.end <= a {
            i += 1;
        }
        let Some(span) = spans.get(i).filter(|span| span.source.start < b) else {
            finish(&mut run, &mut fragments);
            continue;
        };
        if a < span.source.start || b > span.source.end {
            return None;
        }
        if let Some((group, _, end, content)) = &mut run
            && *group == i
        {
            *end = span.project(b);
            content.push_str(&word.text);
        } else {
            finish(&mut run, &mut fragments);
            run = Some((i, span.project(a), span.project(b), word.text.clone()));
        }
    }
    if text.trim() != cue.text.trim() {
        return None;
    }
    finish(&mut run, &mut fragments);
    Some(fragments)
}
