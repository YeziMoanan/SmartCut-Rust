use crate::{ai, option};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::Command;
#[path = "model_service.rs"]
pub(crate) mod model_service;
#[path = "preference.rs"]
mod preference;
#[path = "scenes.rs"]
mod scenes;
#[path = "terms.rs"]
mod terms;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ranking {
    provider: String,
    #[serde(default)]
    model_dir: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    consent: bool,
    segments: Vec<Utterance>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Utterance {
    id: usize,
    text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ranked {
    model: String,
    ranked_ids: Vec<usize>,
    reasons: Vec<Reason>,
}
#[derive(Deserialize, Serialize)]
struct Reason {
    id: usize,
    reason: String,
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path).context("无法读取口播建议文件")?;
    ensure!(file.metadata()?.len() <= limit, "口播建议文件超过大小限制");
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "口播建议文件超过大小限制");
    Ok(bytes)
}

fn rank(input: Ranking, count: usize, python: &str) -> Result<Ranked> {
    ensure!(
        input.segments.len() == count
            && count <= 5000
            && input.segments.iter().enumerate().all(|(i, s)| s.id == i),
        "排序句段必须与转写逐条对应"
    );
    if input.provider == "preference" {
        return preference::rank(&input.segments);
    }
    if input.provider != "local" {
        return model_service::rank(input);
    }
    let mut files = ai::TemporaryFiles::new(vec![]);
    let request = files.reserve("smartcut-ranking", "json")?;
    let worker = files.reserve("smartcut-ranking", "py")?;
    let result = files.reserve("smartcut-ranked", "json")?;
    fs::write(&worker, include_bytes!("../../../ai-worker/rank.py"))?;
    fs::write(&request, serde_json::to_vec(&input)?)?;
    let mut process = Command::new(python);
    process.env_remove("SMARTCUT_RANK_API_KEY");
    process
        .args(["-I", "-X", "utf8"])
        .arg(worker)
        .arg("--input")
        .arg(request)
        .arg("--output")
        .arg(&result);
    let (status, error) = ai::run_cancellable(
        &mut process,
        &ai::cancellation_receiver(),
        "语义排序 worker",
    )?;
    ensure!(
        status.success(),
        "语义排序失败：{}",
        error.trim().chars().take(500).collect::<String>()
    );
    let ranked: Ranked = serde_json::from_slice(&read_bounded(&result, 4 * 1024 * 1024)?)?;
    ensure!(
        !ranked.model.trim().is_empty()
            && ranked.model.len() <= 1024
            && ranked.reasons.len() == count
            && ranked
                .reasons
                .iter()
                .zip(&ranked.ranked_ids)
                .all(|(r, id)| r.id == *id && !r.reason.is_empty() && r.reason.len() <= 512),
        "排序结果缺少有效模型或复核依据"
    );
    Ok(ranked)
}

pub(crate) fn propose(options: &BTreeMap<String, String>) -> Result<()> {
    if options.contains_key("preference") {
        return preference::command(options);
    }
    if let Some(path) = options.get("review") {
        let (_, plan) = crate::parse_plan_file(Path::new(path))?;
        let mut cursor = 0;
        let ranges: Vec<_> = plan.keep.iter().map(|r| {
            let offset = cursor;
            cursor += r.duration();
            serde_json::json!({"sourceStart":r.start,"sourceEnd":r.end, "outputStart":offset,"outputEnd":cursor})
        }).collect();
        println!(
            "{}",
            serde_json::json!({"ok":true,"ranges":ranges,"durationMs":cursor})
        );
        return Ok(());
    }
    if let Some(path) = options.get("proofread") {
        return terms::command(&read_bounded(Path::new(path), 16 * 1024 * 1024)?);
    }
    if options.contains_key("scene-input") {
        return scenes::command(options);
    }
    const LIMIT: u64 = 32 * 1024 * 1024;
    let bytes = read_bounded(Path::new(option(options, "request")?), LIMIT)?;
    let mut value: serde_json::Value =
        serde_json::from_slice(&bytes).context("无效的口播建议请求")?;
    let ranking = value
        .as_object_mut()
        .context("请求必须是对象")?
        .remove("ranking");
    let reused = value
        .as_object_mut()
        .and_then(|object| object.remove("cachedRanking"));
    let request: smartcut_core::suggestion::Request = serde_json::from_value(value)?;
    let ranking = ranking.filter(|v| !v.is_null());
    let reused = reused.filter(|v| !v.is_null());
    ensure!(
        ranking.is_none() || reused.is_none(),
        "不能同时请求模型推理和已有排序"
    );
    let ranked = match ranking {
        Some(value) => Some(rank(
            serde_json::from_value(value)?,
            request.speech.len(),
            options
                .get("python")
                .map(String::as_str)
                .unwrap_or("python"),
        )?),
        None => reused.map(serde_json::from_value).transpose()?,
    };
    let suggestion = smartcut_core::suggestion::suggest_ranked(
        request,
        ranked.as_ref().map(|r| r.ranked_ids.as_slice()),
    )
    .map_err(anyhow::Error::msg)?;
    println!(
        "{}",
        serde_json::json!({"ok":true,"suggestion":suggestion,"ranking":ranked})
    );
    Ok(())
}
