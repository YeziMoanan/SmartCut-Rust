//! Shared, deterministic edit-plan and timeline types.

pub mod suggestion;

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeBase {
    /// Seconds represented by one tick are `numerator / denominator`.
    pub numerator: u32,
    pub denominator: u32,
}

impl TimeBase {
    pub const MILLISECONDS: Self = Self {
        numerator: 1,
        denominator: 1_000,
    };

    pub const fn new(numerator: u32, denominator: u32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    pub fn is_valid(self) -> bool {
        self.numerator != 0 && self.denominator != 0
    }

    pub fn ticks_to_seconds(self, ticks: i64) -> f64 {
        ticks as f64 * f64::from(self.numerator) / f64::from(self.denominator)
    }

    /// Convert a time in seconds to the nearest representable tick.
    pub fn seconds_to_ticks(self, seconds: f64) -> Option<i64> {
        if !self.is_valid() || !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        let ticks = seconds * f64::from(self.denominator) / f64::from(self.numerator);
        if ticks > i64::MAX as f64 {
            return None;
        }
        Some(ticks.round() as i64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeRange {
    /// Inclusive starting tick.
    pub start: i64,
    /// Exclusive ending tick.
    pub end: i64,
}

impl TimeRange {
    pub const fn new(start: i64, end: i64) -> Self {
        Self { start, end }
    }

    pub const fn duration(self) -> i64 {
        self.end.saturating_sub(self.start)
    }

    pub const fn contains(self, tick: i64) -> bool {
        self.start <= tick && tick < self.end
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCue {
    /// Source-time start tick, inclusive.
    pub start: i64,
    /// Source-time end tick, exclusive.
    pub end: i64,
    pub text: String,
}

impl SubtitleCue {
    pub fn new(start: i64, end: i64, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditPlan {
    pub schema_version: u32,
    pub job_id: String,
    pub source_path: String,
    pub time_base: TimeBase,
    pub source_duration_ticks: i64,
    pub revision: u64,
    pub keep: Vec<TimeRange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked: Vec<TimeRange>,
    /// Global ffprobe stream indices to include in the rendered output.
    /// `None` preserves legacy behavior and includes every audio stream;
    /// `Some([])` intentionally exports no audio.
    #[serde(default)]
    pub output_audio_stream_indices: Option<Vec<u32>>,
    /// Global ffprobe stream index used for content analysis.
    #[serde(default)]
    pub analysis_audio_stream_index: Option<u32>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleCue>,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub srt_path: Option<String>,
}

impl EditPlan {
    /// Validate the source bounds and ordered, non-overlapping keep ranges.
    pub fn validate(&self) -> Result<(), PlanError> {
        if !matches!(self.schema_version, 1..=3) {
            return Err(PlanError::UnsupportedSchema(self.schema_version));
        }
        if self.job_id.trim().is_empty() {
            return Err(PlanError::EmptyJobId);
        }
        if self.source_path.trim().is_empty() {
            return Err(PlanError::EmptySourcePath);
        }
        if !self.time_base.is_valid() {
            return Err(PlanError::InvalidTimeBase);
        }
        if self.source_duration_ticks <= 0 {
            return Err(PlanError::InvalidSourceDuration);
        }

        let mut previous_end = 0;
        for (index, range) in self.keep.iter().enumerate() {
            if range.start < 0 || range.end <= range.start {
                return Err(PlanError::InvalidKeepRange(index));
            }
            if range.end > self.source_duration_ticks {
                return Err(PlanError::RangeBeyondSource(index));
            }
            if index > 0 && range.start < previous_end {
                return Err(PlanError::UnorderedOrOverlappingRanges(index));
            }
            previous_end = range.end;
        }
        let mut keep_index = 0;
        let mut lock_end = 0;
        for (index, lock) in self.locked.iter().enumerate() {
            if lock.start < lock_end || lock.end <= lock.start {
                return Err(PlanError::UncoveredLock(index));
            }
            while keep_index < self.keep.len() && self.keep[keep_index].end <= lock.start {
                keep_index += 1;
            }
            let mut covered = lock.start;
            for span in &self.keep[keep_index..] {
                if span.start > covered {
                    break;
                }
                covered = span.end;
                if covered >= lock.end {
                    break;
                }
            }
            if covered < lock.end {
                return Err(PlanError::UncoveredLock(index));
            }
            lock_end = lock.end;
        }

        let mut selected_audio = BTreeSet::new();
        if let Some(indices) = &self.output_audio_stream_indices {
            for stream_index in indices {
                if !selected_audio.insert(stream_index) {
                    return Err(PlanError::DuplicateAudioStreamIndex(*stream_index));
                }
            }
        }

        let mut previous_start = -1;
        for (index, cue) in self.subtitles.iter().enumerate() {
            if cue.start < 0 || cue.end <= cue.start || cue.end > self.source_duration_ticks {
                return Err(PlanError::InvalidSubtitle(index));
            }
            if cue.text.trim().is_empty() {
                return Err(PlanError::EmptySubtitle(index));
            }
            if cue.start < previous_start {
                return Err(PlanError::UnorderedSubtitles(index));
            }
            previous_start = cue.start;
        }
        Ok(())
    }

    pub fn total_output_ticks(&self) -> i64 {
        self.keep
            .iter()
            .fold(0_i64, |total, range| total.saturating_add(range.duration()))
    }

    /// Map a retained source tick to the corresponding output tick.
    /// The source end of each half-open interval maps to the next segment's
    /// output start when another retained segment follows.
    pub fn output_position(&self, source_tick: i64) -> Option<i64> {
        if source_tick < 0 {
            return None;
        }
        let mut output_start = 0_i64;
        for (index, range) in self.keep.iter().enumerate() {
            if range.contains(source_tick) {
                return Some(output_start + source_tick - range.start);
            }
            output_start += range.duration();
            if index + 1 < self.keep.len() && source_tick == range.end {
                return Some(output_start);
            }
        }
        None
    }

    /// Render cues that fit wholly inside a single retained interval.
    /// Cues crossing a cut are omitted because duplicating partial text can
    /// silently change meaning; callers should flag them for manual review.
    pub fn srt(&self) -> String {
        let mut output = String::new();
        let mut sequence = 1_usize;
        for cue in &self.subtitles {
            if self
                .keep
                .iter()
                .any(|range| range.start <= cue.start && cue.end <= range.end)
            {
                let output_start = self.output_position(cue.start).unwrap_or(0);
                let output_end = output_start + cue.end - cue.start;
                output.push_str(&sequence.to_string());
                output.push('\n');
                output.push_str(&format_srt_timestamp(
                    self.time_base.ticks_to_seconds(output_start),
                ));
                output.push_str(" --> ");
                output.push_str(&format_srt_timestamp(
                    self.time_base.ticks_to_seconds(output_end),
                ));
                output.push('\n');
                output.push_str(cue.text.trim());
                output.push_str("\n\n");
                sequence += 1;
            }
        }
        output
    }

    pub fn subtitles_crossing_cuts(&self) -> Vec<usize> {
        self.subtitles
            .iter()
            .enumerate()
            .filter_map(|(index, cue)| {
                let retained_overlap = self
                    .keep
                    .iter()
                    .any(|range| range.start < cue.end && cue.start < range.end);
                let fully_inside_one_range = self
                    .keep
                    .iter()
                    .any(|range| range.start <= cue.start && cue.end <= range.end);
                (retained_overlap && !fully_inside_one_range).then_some(index)
            })
            .collect()
    }
}

pub fn format_srt_timestamp(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1_000.0).round() as u64;
    let hours = millis / 3_600_000;
    let minutes = (millis / 60_000) % 60;
    let seconds = (millis / 1_000) % 60;
    let millis = millis % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("unsupported edit plan schema version {0}")]
    UnsupportedSchema(u32),
    #[error("job ID must not be empty")]
    EmptyJobId,
    #[error("source path must not be empty")]
    EmptySourcePath,
    #[error("time base numerator and denominator must be positive")]
    InvalidTimeBase,
    #[error("source duration must be positive")]
    InvalidSourceDuration,
    #[error("keep range {0} must have non-negative start and end > start")]
    InvalidKeepRange(usize),
    #[error("keep range {0} extends beyond the source duration")]
    RangeBeyondSource(usize),
    #[error("keep range {0} is out of order or overlaps the preceding range")]
    UnorderedOrOverlappingRanges(usize),
    #[error("人工锁定区间 {0} 已越界、重叠或从保留段中移除，请先解除锁定")]
    UncoveredLock(usize),
    #[error("audio stream index {0} is selected more than once")]
    DuplicateAudioStreamIndex(u32),
    #[error("subtitle cue {0} has invalid bounds")]
    InvalidSubtitle(usize),
    #[error("subtitle cue {0} has empty text")]
    EmptySubtitle(usize),
    #[error("subtitle cue {0} is out of order")]
    UnorderedSubtitles(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plan() -> EditPlan {
        EditPlan {
            schema_version: 1,
            job_id: "job-1".into(),
            source_path: "clip.mp4".into(),
            time_base: TimeBase::MILLISECONDS,
            source_duration_ticks: 12_000,
            revision: 0,
            keep: vec![TimeRange::new(1_000, 3_000), TimeRange::new(8_000, 10_000)],
            locked: vec![],
            output_audio_stream_indices: None,
            analysis_audio_stream_index: None,
            subtitles: vec![SubtitleCue::new(8_500, 9_500, "你好")],
            output_path: None,
            srt_path: None,
        }
    }

    #[test]
    fn half_open_ranges_map_to_concatenated_output() {
        let plan = sample_plan();
        plan.validate().unwrap();
        assert_eq!(plan.total_output_ticks(), 4_000);
        assert_eq!(plan.output_position(1_000), Some(0));
        assert_eq!(plan.output_position(2_999), Some(1_999));
        assert_eq!(plan.output_position(5_000), None);
        assert_eq!(plan.output_position(8_000), Some(2_000));
        assert_eq!(plan.output_position(9_000), Some(3_000));
        assert_eq!(plan.output_position(10_000), None);
    }

    #[test]
    fn a_lock_may_span_touching_keeps_but_never_a_removed_gap() {
        let mut plan = sample_plan();
        plan.keep = vec![TimeRange::new(0, 300), TimeRange::new(300, 500)];
        plan.locked = vec![TimeRange::new(250, 400)];
        plan.validate().unwrap();
        let restored: EditPlan =
            serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
        assert_eq!(restored.locked, plan.locked);
        plan.keep[1].start += 1;
        assert!(matches!(plan.validate(), Err(PlanError::UncoveredLock(0))));
    }

    #[test]
    fn serializes_camel_case_schema_for_desktop_contract() {
        let value = serde_json::to_value(sample_plan()).unwrap();
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["timeBase"]["numerator"], 1);
        assert_eq!(value["sourceDurationTicks"], 12_000);
    }

    #[test]
    fn accepts_current_schema_and_rejects_unknown_schema() {
        let mut plan = sample_plan();
        plan.schema_version = 2;
        plan.validate().unwrap();
        plan.schema_version = 4;
        assert_eq!(plan.validate(), Err(PlanError::UnsupportedSchema(4)));
    }

    #[test]
    fn audio_selection_keeps_missing_and_empty_distinct() {
        let mut legacy_value = serde_json::to_value(sample_plan()).unwrap();
        legacy_value
            .as_object_mut()
            .unwrap()
            .remove("outputAudioStreamIndices");
        let legacy: EditPlan = serde_json::from_value(legacy_value).unwrap();
        assert_eq!(legacy.output_audio_stream_indices, None);
        assert_eq!(legacy.analysis_audio_stream_index, None);
        let mut explicit_none = sample_plan();
        explicit_none.output_audio_stream_indices = Some(vec![]);
        explicit_none.analysis_audio_stream_index = Some(4);
        let value = serde_json::to_value(explicit_none).unwrap();
        assert_eq!(value["outputAudioStreamIndices"], serde_json::json!([]));
        assert_eq!(value["analysisAudioStreamIndex"], 4);
    }

    #[test]
    fn rejects_duplicate_audio_stream_indices() {
        let mut plan = sample_plan();
        plan.output_audio_stream_indices = Some(vec![4, 4]);
        assert_eq!(
            plan.validate(),
            Err(PlanError::DuplicateAudioStreamIndex(4))
        );
    }

    #[test]
    fn renders_subtitles_on_output_timeline() {
        let plan = sample_plan();
        assert!(plan.srt().contains("00:00:02,500 --> 00:00:03,500"));
        assert!(plan.srt().contains("你好"));
    }

    #[test]
    fn rejects_overlapping_ranges_and_reports_cross_cut_cues() {
        let mut plan = sample_plan();
        plan.keep = vec![TimeRange::new(1_000, 5_000), TimeRange::new(4_000, 7_000)];
        assert_eq!(
            plan.validate(),
            Err(PlanError::UnorderedOrOverlappingRanges(1))
        );
        plan.keep = vec![TimeRange::new(1_000, 3_000), TimeRange::new(8_000, 10_000)];
        plan.subtitles = vec![SubtitleCue::new(2_000, 9_000, "cut crossing")];
        assert_eq!(plan.subtitles_crossing_cuts(), vec![0]);
        assert_eq!(plan.srt(), "");
    }
}
