use super::*;

/// Accept only the documented v1 immutable plan envelope produced by the upstream writer.
/// A current SmartCut probe supplies duration and identity; evidence isn't guessed.
pub fn import(legacy_path: &Path, probe_path: &Path, output: &Path) -> Result<()> {
    let envelope = json_file(legacy_path)?;
    let legacy = envelope.get("plan").unwrap_or(&envelope);
    ensure!(
        legacy["schema"] == "smartcut.edit-plan" && legacy["schema_version"] == 1,
        "仅支持 smartcut.edit-plan v1"
    );
    let probe = json_file(probe_path)?;
    let media = &probe["media"];
    let source_path = Path::new(media["path"].as_str().context("缺少探测路径")?);
    ensure!(
        probe["ok"] == true && !media["video"].as_array().context("缺少视频轨")?.is_empty(),
        "请提供 SmartCut 视频 probe 结果"
    );
    ensure!(
        canonical(source_path)?
            == canonical(Path::new(
                legacy["source"]["path"]
                    .as_str()
                    .context("缺少旧素材路径")?
            ))?,
        "素材路径不匹配"
    );
    let source_hash = legacy["source"]["sha256"]
        .as_str()
        .context("旧计划缺少素材 SHA-256，请重新核对素材")?;
    ensure!(
        fs::metadata(source_path)?.len()
            == legacy["source"]["size"]
                .as_u64()
                .context("旧计划缺少素材大小")?,
        "素材大小已改变"
    );
    ensure!(
        hash_file(source_path)?.eq_ignore_ascii_case(source_hash),
        "素材内容已改变"
    );
    let duration = media["durationSeconds"].as_f64().context("素材时长缺失")?;
    let mut keep = Vec::new();
    let mut previous = 0.0;
    for span in legacy["final_render_spans"]
        .as_array()
        .context("缺少 final_render_spans")?
    {
        let pair = span
            .as_array()
            .filter(|v| v.len() == 2)
            .context("旧区间无效")?;
        let (start, end) = (
            pair[0].as_f64().context("无效入点")?,
            pair[1].as_f64().context("无效出点")?,
        );
        ensure!(
            previous <= start
                && start < end
                && end <= duration
                && (start * 1000.).round() < (end * 1000.).round(),
            "旧区间重叠、越界或小于任务时间单位"
        );
        keep.push(json!({"startSeconds":start,"endSeconds":end}));
        previous = end;
    }
    ensure!(!keep.is_empty(), "缺少最终保留段，请在旧软件中先冻结计划");
    let plan = json!({"schemaVersion":3,"jobId":null,"sourcePath":source_path,"durationSeconds":duration,"keep":keep,"subtitles":[],"outputAudioStreamIndices":null,"analysisAudioStreamIndex":null});
    write_new(output, &serde_json::to_vec_pretty(&plan)?)?;
    println!(
        "{}",
        json!({"ok":true,"planPath":output,"sourceSha256":source_hash,"keptIntervals":keep.len(),"imported":["source.path","final_render_spans"],"regenerate":["analysis audio selection","output audio selection","word timings","subtitles","model evidence"],"ignored":["config","director_modifications","training","plan_sha256"]})
    );
    Ok(())
}
