use crate::{media, option, store};
mod overlap;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use smartcut_store::ArtifactRecord;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::Receiver,
};

fn selected(options: &BTreeMap<String, String>, key: &str) -> Result<bool> {
    options
        .get(key)
        .map(|s| s.parse::<bool>())
        .transpose()
        .with_context(|| format!("--{key} 需要 true 或 false"))
        .map(|v| v.unwrap_or(false))
}

fn verified_file(record: &ArtifactRecord, cancel: &Receiver<()>) -> Result<PathBuf> {
    let path = fs::canonicalize(&record.path).context("无法读取上次交付文件")?;
    ensure!(
        record.verified && record.size_bytes == fs::metadata(&path)?.len(),
        "上次交付文件校验失败，请重新导出"
    );
    let hash = media::sha256_file(&path, cancel, 0, 0)?;
    ensure!(
        record.sha256.as_ref() == Some(&hash),
        "上次交付文件内容已改变，请重新导出"
    );
    Ok(path)
}

fn check_audio(ffprobe: &Path, file: &Path, duration: f64) -> Result<()> {
    let probe = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,sample_rate:format=duration",
            "-of",
            "json",
        ])
        .arg(file)
        .output()?;
    ensure!(probe.status.success(), "无法读取音频输出");
    let metadata: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
    let actual: f64 = metadata["format"]["duration"]
        .as_str()
        .context("音轨缺少时长")?
        .parse()?;
    let streams = metadata["streams"].as_array().context("音轨文件无流")?;
    ensure!(
        streams.len() == 1
            && streams[0]["codec_type"] == "audio"
            && (actual - duration).abs() <= 0.1,
        "分轨导出时长或布局不符"
    );
    Ok(())
}

struct WorkDir(PathBuf);
impl Drop for WorkDir {
    fn drop(&mut self) {
        // This is the unique directory created by this invocation under the output parent.
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let job = option(options, "id")?;
    let output = PathBuf::from(option(options, "directory")?);
    let stems = selected(options, "stems")?;
    let burn = selected(options, "burn")?;
    let normalize = selected(options, "normalize")?;
    let fade = selected(options, "fade")?;
    let overlap = options
        .get("overlap-ms")
        .map(|s| s.parse::<u32>())
        .transpose()?;
    ensure!(
        !(fade && overlap.is_some()),
        "请选择淡黑或镜头叠化中的一种转场"
    );
    let bgm = options
        .get("bgm")
        .map(fs::canonicalize)
        .transpose()
        .context("找不到所选配乐")?;
    let gain: f64 = options
        .get("bgm-db")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(-18.0);
    ensure!(
        gain.is_finite() && (-60.0..=0.0).contains(&gain),
        "配乐音量范围为 −60 至 0 dB"
    );
    ensure!(
        stems || burn || normalize || fade || bgm.is_some() || overlap.is_some(),
        "请至少选择一个交付选项"
    );
    ensure!(!output.exists(), "目标目录已存在，请选择新的目录");
    let ffmpeg = media::require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffmpeg = fs::canonicalize(ffmpeg)?;
    let ffprobe = media::require_tool(options, "ffprobe", "ffprobe_path")?;
    let database = store()?;
    let records = database.list_artifacts(job)?;
    let index = records
        .iter()
        .rposition(|r| r.kind == "video" && r.verified)
        .context("这个任务还没有已交付的视频")?;
    let cancel = media::cancellation_receiver();
    let source = verified_file(&records[index], &cancel)?;
    let (input, duration) = media::probe_file(&source, &ffprobe)?;
    let frozen = database.artifact_plan(records[index].id)?;
    let mut transition_filters = Vec::new();
    let mut seam_times = Vec::new();
    if fade {
        let plan = frozen
            .as_ref()
            .context("这个成片没有冻结的切点记录。请重新导出 MP4 后设置转场。")?;
        let mut clock = 0.0;
        for pair in plan.keep.windows(2) {
            let left = plan.time_base.ticks_to_seconds(pair[0].duration());
            let right = plan.time_base.ticks_to_seconds(pair[1].duration());
            clock += left;
            if pair[0].end == pair[1].start {
                continue;
            }
            let half = 0.2_f64.min(left / 2.0).min(right / 2.0);
            let start = clock - half;
            let end = clock + half;
            transition_filters.push(format!("fade=t=out:st={start:.6}:d={half:.6}:enable='between(t,{start:.6},{clock:.6})',fade=t=in:st={clock:.6}:d={half:.6}:enable='between(t,{clock:.6},{end:.6})'"));
            seam_times.push(clock);
        }
        ensure!(!seam_times.is_empty(), "当前成片没有可应用转场的剪切点");
    }
    let tracks = input["audio"].as_array().context("无法读取成片音轨")?.len();
    ensure!(!stems || tracks > 0, "成片没有可导出的音轨");
    let mix = bgm.is_some() || normalize;
    ensure!(
        !mix || tracks > 0 || bgm.is_some(),
        "静音视频需要先选择配乐"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).context("请选择存在的父目录")?;
    let staging = parent.join(format!(
        ".smartcut-delivery-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&staging)?;
    let work = WorkDir(staging);
    let mut files = Vec::new();
    let ff = |command: &mut Command| -> Result<()> {
        let (status, detail) = media::run_quiet_media_process(command, &cancel, &ffmpeg)?;
        ensure!(status.success(), "FFmpeg 未能生成交付文件：{detail}");
        Ok(())
    };
    let mut overlap_report = None;
    let (source, duration) = if let Some(ms) = overlap {
        let plan = frozen
            .as_ref()
            .context("此成片缺少冻结修订，请重新导出后使用镜头叠化")?;
        let (report, seconds) = overlap::render(
            overlap::Input {
                ffmpeg: &ffmpeg,
                ffprobe: &ffprobe,
                video: &source,
                work: &work.0,
                metadata: &input,
                plan,
                cancel: &cancel,
            },
            ms,
            burn,
        )?;
        overlap_report = Some(report);
        files.push("delivery.srt".into());
        (work.0.join("overlap.mp4"), seconds)
    } else {
        (source, duration)
    };
    let new_command = || {
        let mut c = Command::new(&ffmpeg);
        c.current_dir(&work.0)
            .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-n", "-i"])
            .arg(&source);
        c
    };
    if stems {
        for index in 0..tracks {
            let name = format!("A{}.wav", index + 1);
            let mut c = new_command();
            ff(c.args([
                "-map",
                &format!("0:a:{index}"),
                "-af",
                &format!("apad,atrim=duration={duration:.9}"),
                "-c:a",
                "pcm_s24le",
                "-rf64",
                "auto",
                &name,
            ]))?;
            check_audio(&ffprobe, &work.0.join(&name), duration)?;
            files.push(name);
        }
    }
    if mix || (burn && overlap.is_none()) || fade {
        let mut c = new_command();
        if let Some(path) = &bgm {
            c.args(["-stream_loop", "-1", "-i"]).arg(path);
        }
        if burn && overlap.is_none() {
            let srt = records
                .get(index + 1)
                .filter(|r| r.kind == "subtitle")
                .context("找不到与成片对应的字幕")?;
            ensure!(srt.size_bytes > 0, "成片字幕为空，请先添加字幕");
            fs::copy(verified_file(srt, &cancel)?, work.0.join("captions.srt"))?;
            transition_filters.push("subtitles=filename=captions.srt".into());
        }
        if !transition_filters.is_empty() {
            fs::write(
                work.0.join("delivery.ffgraph"),
                transition_filters.join(","),
            )?;
            c.args([
                "-map",
                "0:v:0",
                "-filter_script:v",
                "delivery.ffgraph",
                "-c:v",
                "libx264",
                "-crf",
                "20",
                "-preset",
                "veryfast",
                "-fps_mode",
                "vfr",
            ]);
        } else {
            c.args(["-map", "0:v:0", "-c:v", "copy"]);
        }
        if mix {
            let mut inputs = (0..tracks)
                .map(|i| format!("[0:a:{i}]"))
                .collect::<String>();
            let mut graph = String::new();
            if bgm.is_some() {
                graph.push_str(&format!(
                    "[1:a:0]volume={gain:.2}dB,atrim=duration={duration:.6}[music];"
                ));
                inputs.push_str("[music]");
            }
            let count = tracks + usize::from(bgm.is_some());
            // Fixed gain on original tracks avoids clipping from adding several full-scale tracks.
            let voice_gain = if tracks > 0 { 1.0 / tracks as f64 } else { 1.0 };
            let mut weights = vec![format!("{voice_gain:.6}"); tracks];
            if bgm.is_some() {
                weights.push("1".into());
            }
            graph.push_str(&format!(
                "{inputs}amix=inputs={count}:duration=longest:weights='{}':normalize=0",
                weights.join(" ")
            ));
            if normalize {
                graph.push_str(",loudnorm=I=-16:TP=-1.5:LRA=11");
            } else {
                graph.push_str(",alimiter=limit=0.95:level=0:latency=1");
            }
            graph.push_str(",aresample=48000[mix]");
            c.args([
                "-filter_complex",
                &graph,
                "-map",
                "[mix]",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
            ]);
        } else {
            c.args(["-map", "0:a?", "-c:a", "copy"]);
        }
        let filename = "delivery.mp4";
        ff(c.args([
            "-t",
            &format!("{duration:.6}"),
            "-movflags",
            "+faststart",
            filename,
        ]))?;
        let (media, actual) = media::probe_file(&work.0.join(filename), &ffprobe)?;
        ensure!(
            (duration - actual).abs() <= 0.1
                && media["audio"].as_array().map(Vec::len) == Some(if mix { 1 } else { tracks }),
            "交付版时长或音轨数量不符"
        );
        files.push(filename.to_string());
        if burn && overlap.is_none() {
            fs::remove_file(work.0.join("captions.srt"))?;
        }
        if !transition_filters.is_empty() {
            fs::remove_file(work.0.join("delivery.ffgraph"))?;
        }
    }
    if overlap.is_some() {
        if mix {
            fs::remove_file(&source)?;
        } else {
            fs::rename(&source, work.0.join("delivery.mp4"))?;
            files.push("delivery.mp4".into());
        }
    }
    let manifest = json!({"schemaVersion":1,"jobId":job,"sourceSha256":records[index].sha256,"planRevision":frozen.as_ref().map(|p|p.revision),"continuousAudio":frozen.as_ref().and_then(|p|p.continuous_audio),"durationSeconds":duration,"sourceAudioTracks":tracks,"bgm":bgm.is_some(),"bgmDb":gain,"normalized":normalize,"burnedSubtitles":burn,"fadeSeamsSeconds":seam_times,"overlap":overlap_report,"files":files});
    fs::write(
        work.0.join("delivery.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    ensure!(!output.exists(), "目标目录已存在，请重试");
    fs::rename(&work.0, &output).context("无法发布交付目录")?;
    println!(
        "{}",
        json!({"ok":true,"directory":output,"delivery":manifest})
    );
    Ok(())
}
