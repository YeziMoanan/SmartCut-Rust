use crate::{captions, from_core_plan, media, option, store};
use anyhow::{Context, Result};
use serde_json::json;
use std::{collections::BTreeMap, path::Path};

pub(crate) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let id = option(options, "id")?;
    let revision = option(options, "revision")?.parse()?;
    let plan = store()?
        .plan_revision(id, revision)?
        .context("找不到保存的计划修订，请重新打开任务")?;
    let probe = media::require_tool(options, "ffprobe", "ffprobe_path")?;
    let (media, _) = media::probe_file(Path::new(&plan.source_path), &probe)?;
    let plan_text = serde_json::to_string(&from_core_plan(&plan, None, None))?;
    let srt = plan.srt();
    let (simplified, traditional) = if srt.is_empty() {
        (None, None)
    } else {
        (
            Some(captions::convert(&srt, false)?),
            Some(captions::convert(&srt, true)?),
        )
    };
    smartcut_premiere::prepare_reviewed(
        Path::new(option(options, "snapshot")?),
        &plan_text,
        &json!({"ok":true,"media":media}),
        Path::new(option(options, "directory")?),
        simplified.as_deref(),
        traditional.as_deref(),
    )
}
