use super::*;
use crate::media;
use smartcut_core::{EditPlan, SubtitleCue, TimeBase, TimeRange};
use std::{
    collections::BTreeSet,
    io::{Seek, SeekFrom},
    time::UNIX_EPOCH,
};

pub(super) fn process(
    opts: &BTreeMap<String, String>,
    data: &Value,
    digest: &str,
    apply: bool,
) -> Result<Value> {
    ensure!(
        data["schema"]["name"] == "smartcut.material-index" && data["schema"]["version"] == 2,
        "仅支持 material-index v2，请用旧版重新生成带素材身份的索引"
    );
    let selected = Path::new(option(opts, "source")?);
    let identity = &data["source_identity"];
    check_source(selected, identity)?;
    let old_path = data["source"].as_str().context("索引缺少源文件路径")?;
    let probe = media::require_tool(opts, "ffprobe", "ffprobe_path")?;
    let (media, duration) = media::probe_file(selected, &probe)?;
    let time = TimeBase::MILLISECONDS;
    let duration_ms = time.seconds_to_ticks(duration).context("素材时长无效")?;
    let saved_duration = data["duration_exact"]
        .as_f64()
        .context("旧索引缺少精确时长")?;
    ensure!(
        (saved_duration - duration).abs() <= 0.002,
        "素材时长与索引不同"
    );
    let audio = media["audio"].as_array().context("无法读取音轨")?;
    let (track, track_note) = map_track(data, audio);
    let mut subtitles = Vec::new();
    for (i, row) in data["segments"]
        .as_array()
        .context("索引缺少逐句 segments")?
        .iter()
        .enumerate()
    {
        let row = row
            .as_array()
            .filter(|r| r.len() == 3)
            .with_context(|| format!("旧字幕第 {} 条格式无效", i + 1))?;
        let seconds = |v: &Value| {
            v.as_f64()
                .and_then(|n| time.seconds_to_ticks(n))
                .context("旧字幕时间无效")
        };
        let start = seconds(&row[0])?;
        let mut end = seconds(&row[1])?;
        // Upstream rounds sentence bounds to hundredths on disk.
        if end > duration_ms && end <= duration_ms + 5 {
            end = duration_ms;
        }
        let text = row[2].as_str().context("旧字幕缺少正文")?.trim();
        ensure!(
            start >= 0 && start < end && end <= duration_ms && !text.is_empty(),
            "旧字幕第 {} 条超出素材或为空",
            i + 1
        );
        subtitles.push(SubtitleCue::new(start, end, text));
    }
    subtitles.sort_by_key(|s| (s.start, s.end));
    let id = format!("legacy-index-{digest}");
    let plan = EditPlan {
        schema_version: crate::SCHEMA_VERSION,
        job_id: id.clone(),
        source_path: selected.to_string_lossy().into_owned(),
        time_base: time,
        source_duration_ticks: duration_ms,
        cut_review: None,
        revision: 0,
        keep: vec![TimeRange::new(0, duration_ms)],
        locked: vec![],
        output_audio_stream_indices: None,
        analysis_audio_stream_index: track,
        continuous_audio: None,
        subtitles,
        output_path: None,
        srt_path: None,
    };
    plan.validate()?;
    if apply {
        check_source(selected, identity)?;
        store()?
            .save_revision(&plan, Some(0))
            .context("此索引已经导入或草稿保存失败")?;
    }
    let notes = vec![
        track_note,
        "旧索引没有最终保留段，已为新草稿保留整段素材。",
        "字幕采用旧索引的逐句原文。逐词时间、模型评分、训练记忆和缩略图需重新生成。",
    ];
    Ok(
        json!({"jobId":id,"source":selected,"originalSource":old_path,"durationSeconds":duration,"subtitles":plan.subtitles.len(),
        "cardsReported":data["cards"].as_array().map_or(0,Vec::len),"analysisAudioStreamIndex":track,"notes":notes,
        "identity":"sampled-sha256-v1 + size + mtime_ns"}),
    )
}

fn map_track(data: &Value, streams: &[Value]) -> (Option<u32>, &'static str) {
    let Some(ordinal) = data["audio_stream_used"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
    else {
        return (None, "原分析使用自动或多轨模式，请重新选择一条人声轨。");
    };
    let global = data["audio_streams"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|v| v["ordinal"].as_u64() == Some(ordinal as u64))
        })
        .and_then(|old| old["index"].as_u64())
        .and_then(|n| u32::try_from(n).ok());
    match global {
        Some(index)
            if streams.get(ordinal).and_then(|r| r["index"].as_u64()) == Some(u64::from(index)) =>
        {
            (
                Some(index),
                "已将旧音频序号与实际探测的全局人声轨编号对照。",
            )
        }
        _ => (None, "旧音轨序号与当前探测不一致，请重新选择人声轨。"),
    }
}

fn check_source(path: &Path, identity: &Value) -> Result<()> {
    ensure!(path.is_absolute(), "请选择素材的绝对路径");
    ensure!(
        identity["schema"] == "smartcut.media-identity"
            && identity["schema_version"] == 1
            && identity["fingerprint_mode"] == "sampled-sha256-v1",
        "旧索引缺少可验证的素材身份"
    );
    let sample = identity["fingerprint_bytes"]
        .as_u64()
        .context("指纹采样大小缺失")?;
    ensure!(
        (4096..=4 * 1024 * 1024).contains(&sample),
        "指纹采样大小不受支持"
    );
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let size = meta.len();
    let mtime = u64::try_from(meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos())?;
    ensure!(
        meta.is_file()
            && identity["source_size"].as_u64() == Some(size)
            && identity["source_mtime_ns"].as_u64() == Some(mtime),
        "所选素材大小或修改时间与旧索引不符"
    );
    let offsets: BTreeSet<_> = [
        0,
        (size / 2).saturating_sub(sample / 2),
        size.saturating_sub(sample),
    ]
    .into_iter()
    .collect();
    let mut hash = Sha256::new();
    hash.update(size.to_string());
    let mut buffer = vec![0; usize::try_from(sample.min(size))?];
    for offset in offsets {
        file.seek(SeekFrom::Start(offset))?;
        let n = usize::try_from(sample.min(size - offset))?;
        file.read_exact(&mut buffer[..n])?;
        hash.update(offset.to_string());
        hash.update([0]);
        hash.update(&buffer[..n]);
    }
    ensure!(
        identity["source_fingerprint"].as_str() == Some(&format!("{:x}", hash.finalize())),
        "素材采样指纹与旧索引不符"
    );
    Ok(())
}
