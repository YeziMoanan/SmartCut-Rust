//! Evidence frozen when the editor applies a candidate cut.
use crate::{EditPlan, PlanError};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CutReview {
    pub job_id: String,
    pub source_path: String,
    pub source_ms: i64,
    pub analysis_track: Option<u32>,
    pub provider: String,
    pub game_mode: bool,
    pub target_percent: u8,
    pub target_ms: i64,
    pub actual_ms: i64,
    pub effective_ms: i64,
    pub protected_ms: i64,
    pub note: String,
    pub rows: Vec<EvidenceRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceRow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub kept: bool,
    pub kind: String,
    pub reason: String,
}

impl CutReview {
    pub fn validate_for(&self, plan: &EditPlan) -> Result<(), PlanError> {
        if self.job_id != plan.job_id
            || self.source_path != plan.source_path
            || self.source_ms != plan.source_duration_ticks
            || self.analysis_track != plan.analysis_audio_stream_index
            || (plan.time_base.numerator, plan.time_base.denominator) != (1, 1000)
            || !matches!(
                self.provider.as_str(),
                "rule"
                    | "preference"
                    | "local"
                    | "openai"
                    | "responses"
                    | "deepseek"
                    | "glm"
                    | "compatible"
                    | "ollama"
                    | "lmstudio"
                    | "gemini"
                    | "claude"
            )
            || !(15..=100).contains(&self.target_percent)
            || self.target_ms
                != ((i128::from(self.effective_ms) * i128::from(self.target_percent) + 50) / 100)
                    as i64
            || !(0..=self.source_ms).contains(&self.effective_ms)
            || !(0..=self.actual_ms).contains(&self.protected_ms)
            || self.actual_ms > self.effective_ms
            || self.actual_ms != plan.keep.iter().map(|span| span.duration()).sum::<i64>()
            || self.note.chars().count() > 1000
            || self.rows.is_empty()
            || self.rows.len() > 1_200_000
        {
            return Err(PlanError::InvalidCutReview);
        }
        let mut cursor = 0;
        for row in &self.rows {
            if row.start_ms < 0
                || row.end_ms <= row.start_ms
                || row.end_ms > self.source_ms
                || !matches!(row.kind.as_str(), "range" | "sentence" | "scene" | "lock")
                || row.reason.trim().is_empty()
                || row.reason.chars().count() > 1024
            {
                return Err(PlanError::InvalidCutReview);
            }
            let next = plan.keep.partition_point(|span| span.end <= row.start_ms);
            if let Some(span) = plan.keep.get(next) {
                if row.kept && (span.start > row.start_ms || span.end < row.end_ms)
                    || !row.kept && span.start < row.end_ms
                {
                    return Err(PlanError::InvalidCutReview);
                }
            } else if row.kept {
                return Err(PlanError::InvalidCutReview);
            }
            if row.kind == "range" {
                if row.start_ms != cursor {
                    return Err(PlanError::InvalidCutReview);
                }
                cursor = row.end_ms;
            }
        }
        if cursor != self.source_ms {
            return Err(PlanError::InvalidCutReview);
        }
        Ok(())
    }
}
