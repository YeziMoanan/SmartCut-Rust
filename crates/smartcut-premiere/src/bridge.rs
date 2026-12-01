use super::*;
use serde::Deserialize;
use smartcut_core::{EditPlan, SubtitleCue, TimeBase, TimeRange};

const TPS: i64 = 254_016_000_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    schema: u32,
    project_path: String,
    ticks_per_frame: String,
    width: u64,
    height: u64,
    video: Vec<Clip>,
    audio: Vec<Clip>,
    issues: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Clip {
    path: String,
    start: String,
    end: String,
    source_in: String,
    source_out: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    schema_version: u32,
    source_path: String,
    duration_seconds: f64,
    keep: Vec<Range>,
    #[serde(default)]
    locked: Vec<Range>,
    #[serde(default)]
    subtitles: Vec<Cue>,
    output_audio_stream_indices: Option<Vec<u32>>,
    #[serde(default)]
    continuous_audio: Option<smartcut_core::ContinuousAudio>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Range {
    start_seconds: f64,
    end_seconds: f64,
}
#[derive(Deserialize)]
struct Cue {
    #[serde(flatten)]
    range: Range,
    text: String,
    #[serde(default)]
    words: Vec<smartcut_core::CaptionWord>,
}

fn millis(seconds: f64) -> Result<i64> {
    TimeBase::MILLISECONDS
        .seconds_to_ticks(seconds)
        .context("时间值无效")
}

fn edit_plan(plan: &Plan) -> Result<EditPlan> {
    ensure!(
        plan.continuous_audio.is_none(),
        "Premiere 可编辑硬切尚不支持独立背景轨时钟，请使用成片和分轨 WAV 交付"
    );
    let keep = plan
        .keep
        .iter()
        .map(|r| {
            Ok(TimeRange::new(
                millis(r.start_seconds)?,
                millis(r.end_seconds)?,
            ))
        })
        .collect::<Result<_>>()?;
    let subtitles = plan
        .subtitles
        .iter()
        .map(|c| {
            Ok(SubtitleCue {
                start: millis(c.range.start_seconds)?,
                end: millis(c.range.end_seconds)?,
                text: c.text.clone(),
                words: c.words.clone(),
            })
        })
        .collect::<Result<_>>()?;
    let locked = plan
        .locked
        .iter()
        .map(|r| {
            Ok(TimeRange::new(
                millis(r.start_seconds)?,
                millis(r.end_seconds)?,
            ))
        })
        .collect::<Result<_>>()?;
    let core = EditPlan {
        schema_version: plan.schema_version,
        job_id: "premiere".into(),
        source_path: plan.source_path.clone(),
        time_base: TimeBase::MILLISECONDS,
        source_duration_ticks: millis(plan.duration_seconds)?,
        cut_review: None,
        revision: 1,
        keep,
        locked,
        output_audio_stream_indices: plan.output_audio_stream_indices.clone(),
        analysis_audio_stream_index: None,
        continuous_audio: None,
        subtitles,
        output_path: None,
        srt_path: None,
    };
    core.validate()?;
    ensure!(!core.keep.is_empty(), "计划中没有保留段");
    Ok(core)
}

#[derive(Clone, Copy)]
struct Rate {
    base: i64,
    ntsc: bool,
    tpf: i64,
}
impl Rate {
    fn parse(tpf: &str) -> Result<Self> {
        let tpf: i64 = tpf.parse()?;
        for base in [24, 25, 30, 48, 50, 60] {
            for ntsc in [false, true] {
                let scale = if ntsc { 1001 } else { 1000 };
                if TPS * scale / (1000 * base) == tpf {
                    return Ok(Self { base, ntsc, tpf });
                }
            }
        }
        bail!("不支持的序列帧率")
    }
    fn millis_frame(self, ms: i64) -> Result<i64> {
        let ticks = i128::from(ms) * i128::from(TPS / 1000);
        let frame = (ticks + i128::from(self.tpf / 2)) / i128::from(self.tpf);
        // The desktop rounds frame boundaries to milliseconds. Allow exactly that precision.
        ensure!(
            (ticks - frame * i128::from(self.tpf)).abs() <= i128::from(TPS / 2000),
            "保留段边界 {ms} ms 不在视频帧线上，请先吸附到帧"
        );
        Ok(frame.try_into()?)
    }
    fn xml(self) -> String {
        format!(
            "<rate><timebase>{}</timebase><ntsc>{}</ntsc></rate>",
            self.base,
            if self.ntsc { "TRUE" } else { "FALSE" }
        )
    }
}

#[derive(Clone, PartialEq, Debug)]
struct Window {
    source_in: i64,
    source_out: i64,
    sequence_start: i64,
}
impl Window {
    fn parse(clip: &Clip, rate: Rate, source: &Path) -> Result<Self> {
        ensure!(
            canonical(Path::new(&clip.path))? == source,
            "存在不同源素材"
        );
        let frames = |v: &str| -> Result<i64> {
            let t: i64 = v.parse()?;
            ensure!(t >= 0 && t % rate.tpf == 0, "宿主片段未对齐帧");
            Ok(t / rate.tpf)
        };
        let window = Self {
            source_in: frames(&clip.source_in)?,
            source_out: frames(&clip.source_out)?,
            sequence_start: frames(&clip.start)?,
        };
        let end = frames(&clip.end)?;
        ensure!(
            window.source_out > window.source_in
                && end - window.sequence_start == window.source_out - window.source_in,
            "检测到变速或非法入出点"
        );
        Ok(window)
    }
}
struct Media {
    width: u64,
    height: u64,
    channels: Option<u64>,
    sample_rate: u64,
    frames: i64,
}
impl Media {
    fn from_probe(probe: &Value, plan: &EditPlan, rate: Rate, source: &Path) -> Result<Self> {
        let m = &probe["media"];
        ensure!(
            probe["ok"] == true
                && canonical(Path::new(m["path"].as_str().context("缺少探测素材")?))? == source,
            "探测结果与计划素材不匹配"
        );
        let video = m["video"].as_array().context("缺少视频轨")?;
        let audio = m["audio"].as_array().context("缺少音频轨")?;
        ensure!(
            video.len() == 1 && audio.len() <= 1,
            "仅支持单视频流及至多一个音频流"
        );
        let v = &video[0];
        ensure!(
            (v["avgFrameRate"].as_f64().context("缺少源帧率")? - TPS as f64 / rate.tpf as f64)
                .abs()
                < 0.00001,
            "源帧率与序列帧率不匹配"
        );
        let ms = millis(m["durationSeconds"].as_f64().context("缺少素材时长")?)?;
        ensure!(
            (v["rFrameRate"].as_f64().context("缺少源标称帧率")? - TPS as f64 / rate.tpf as f64)
                .abs()
                < 0.00001,
            "检测到可变帧率或不同的标称帧率，请先生成恒定帧率素材"
        );
        ensure!(
            ms.abs_diff(plan.source_duration_ticks) <= 1,
            "计划和探测时长不匹配"
        );
        let selected = match (&plan.output_audio_stream_indices, audio.first()) {
            (None, a) => a,
            (Some(indices), _) if indices.is_empty() => None,
            (Some(indices), Some(a))
                if indices.len() == 1 && a["index"].as_u64() == Some(u64::from(indices[0])) =>
            {
                Some(a)
            }
            _ => bail!("交付音轨不属于素材"),
        };
        let channels = selected
            .map(|a| a["channels"].as_u64().context("缺少声道数"))
            .transpose()?;
        ensure!(
            channels.is_none_or(|c| [1, 2].contains(&c)),
            "仅支持单声道或立体声"
        );
        let sample_rate = selected
            .map(|a| {
                a["sampleRate"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .context("缺少采样率")
            })
            .transpose()?
            .unwrap_or(48000);
        Ok(Self {
            width: v["width"].as_u64().filter(|v| *v > 0).context("缺少宽度")?,
            height: v["height"]
                .as_u64()
                .filter(|v| *v > 0)
                .context("缺少高度")?,
            channels,
            sample_rate,
            frames: ((i128::from(ms) * i128::from(TPS / 1000) + i128::from(rate.tpf / 2))
                / i128::from(rate.tpf))
            .try_into()?,
        })
    }
}

fn escaped(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn media_url(s: &str) -> Result<String> {
    let p = s.replace('\\', "/");
    ensure!(
        p.as_bytes().get(1) == Some(&b':') && p.as_bytes().get(2) == Some(&b'/')
            || (p.starts_with('/') && !p.starts_with("//")),
        "仅支持本机绝对素材路径"
    );
    let mut uri = String::from(if p.starts_with('/') {
        "file://localhost"
    } else {
        "file://localhost/"
    });
    for byte in p.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            uri.push(char::from(byte))
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}")?
        }
    }
    Ok(uri)
}

fn make_xml(
    plan: &EditPlan,
    window: &Window,
    rate: Rate,
    media: &Media,
) -> Result<(String, Vec<Value>, i64)> {
    let name = escaped(
        Path::new(&plan.source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .context("无效素材文件名")?,
    );
    let url = media_url(&plan.source_path)?;
    let mut video = String::new();
    let mut audio = String::new();
    let mut out = 0;
    let mut rows = Vec::new();
    let rate_xml = rate.xml();
    let size = format!(
        "<samplecharacteristics>{rate_xml}<width>{}</width><height>{}</height><anamorphic>FALSE</anamorphic><pixelaspectratio>square</pixelaspectratio><fielddominance>none</fielddominance></samplecharacteristics>",
        media.width, media.height
    );
    let audiospec = format!(
        "<samplecharacteristics><depth>16</depth><samplerate>{}</samplerate></samplecharacteristics>",
        media.sample_rate
    );
    let audio_file = media
        .channels
        .map(|c| format!("<audio>{audiospec}<channelcount>{c}</channelcount></audio>"))
        .unwrap_or_default();
    let file = format!(
        "<file id=\"file-1\"><name>{name}</name><pathurl>{url}</pathurl>{rate_xml}<duration>{}</duration><media><video>{size}</video>{audio_file}</media></file>",
        media.frames
    );
    for (i, r) in plan.keep.iter().enumerate() {
        let start = rate.millis_frame(r.start)?;
        let end = rate.millis_frame(r.end)?;
        ensure!(
            start >= window.source_in
                && end <= window.source_out
                && end > start
                && end <= media.frames,
            "区间 {} 超出当前宿主片段的源入出点",
            i + 1
        );
        let finish = out + end - start;
        rows.push(json!({"sourceFrames":[start,end],"sequenceFrames":[window.sequence_start+start-window.source_in,window.sequence_start+end-window.source_in],"outputFrames":[out,finish]}));
        let body = format!(
            "<name>{name}</name><enabled>TRUE</enabled><duration>{}</duration>{rate_xml}<start>{out}</start><end>{finish}</end><in>{start}</in><out>{end}</out>",
            media.frames
        );
        let links = if media.channels.is_some() {
            format!(
                "<link><linkclipref>v{i}</linkclipref><mediatype>video</mediatype><trackindex>1</trackindex><clipindex>{n}</clipindex></link><link><linkclipref>a{i}</linkclipref><mediatype>audio</mediatype><trackindex>1</trackindex><clipindex>{n}</clipindex></link>",
                n = i + 1
            )
        } else {
            String::new()
        };
        let resource = if i == 0 {
            file.as_str()
        } else {
            "<file id=\"file-1\"/>"
        };
        video.push_str(&format!(
            "<clipitem id=\"v{i}\">{body}{resource}{links}</clipitem>"
        ));
        if media.channels.is_some() {
            audio.push_str(&format!("<clipitem id=\"a{i}\">{body}<file id=\"file-1\"/><sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>{links}</clipitem>"));
        }
        out = finish;
    }
    let audio=media.channels.map(|c|format!("<audio><format>{audiospec}</format><track currentExplodedTrackIndex=\"0\" totalExplodedTrackCount=\"1\" premiereTrackType=\"{}\">{audio}</track><numOutputChannels>{c}</numOutputChannels></audio>",if c==1 {"Mono"} else {"Stereo"})).unwrap_or_default();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"5\"><sequence id=\"smartcut-sequence\"><name>SmartCut Edit</name><duration>{out}</duration>{rate_xml}<media><video><format>{size}</format><track>{video}</track></video>{audio}</media></sequence></xmeml>\n"
    );
    Ok((xml, rows, out))
}

fn cue_times(s: &str) -> Result<Vec<String>> {
    let text = s.replace("\r\n", "\n");
    text.trim()
        .split("\n\n")
        .enumerate()
        .map(|(i, c)| {
            let mut lines = c.lines();
            ensure!(
                lines.next().and_then(|n| n.trim().parse::<usize>().ok()) == Some(i + 1),
                "字幕编号无效"
            );
            let time = lines
                .next()
                .filter(|s| s.contains(" --> "))
                .context("缺少字幕时间")?;
            ensure!(lines.any(|s| !s.trim().is_empty()), "缺少字幕正文");
            Ok(time.trim().to_owned())
        })
        .collect()
}

pub fn prepare(
    snapshot_path: &Path,
    plan_path: &Path,
    probe_path: &Path,
    dir: &Path,
    traditional: Option<&Path>,
) -> Result<()> {
    let plan = text_file(plan_path)?;
    let probe = json_file(probe_path)?;
    let traditional = traditional.map(text_file).transpose()?;
    prepare_reviewed(
        snapshot_path,
        &plan,
        &probe,
        dir,
        None,
        traditional.as_deref(),
    )
}

/// Consume one frozen plan and optional matching subtitle translations.
pub fn prepare_reviewed(
    snapshot_path: &Path,
    plan_text: &str,
    probe: &Value,
    dir: &Path,
    simplified_translation: Option<&str>,
    traditional: Option<&str>,
) -> Result<()> {
    let snapshot_value = json_file(snapshot_path)?;
    let snap: Snapshot = serde_json::from_value(snapshot_value.clone())?;
    ensure!(
        snap.schema == 1 && snap.issues.is_empty(),
        "宿主不支持此布局：{}",
        snap.issues.join("；")
    );
    ensure!(
        snap.video.len() == 1 && snap.audio.len() <= 1,
        "仅支持一段视频和至多一段同步音频"
    );
    let raw_plan: Value = serde_json::from_str(plan_text)?;
    let params: Plan = serde_json::from_value(raw_plan.get("plan").unwrap_or(&raw_plan).clone())?;
    let plan = edit_plan(&params)?;
    let project = Path::new(&snap.project_path);
    ensure!(
        project.is_file()
            && project
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("prproj")),
        "请先保存本地 Premiere 工程"
    );
    let source = canonical(Path::new(&plan.source_path))?;
    let rate = Rate::parse(&snap.ticks_per_frame)?;
    let media = Media::from_probe(probe, &plan, rate, &source)?;
    ensure!(
        snap.width == media.width && snap.height == media.height,
        "源与序列尺寸不同，请先确认缩放策略"
    );
    let window = Window::parse(&snap.video[0], rate, &source)?;
    if let Some(audio) = snap.audio.first() {
        ensure!(
            Window::parse(audio, rate, &source)? == window,
            "音视频入出点不同步"
        );
    }
    ensure!(
        media.channels.is_none() || !snap.audio.is_empty(),
        "交付音频未出现在序列快照中"
    );
    let (xml, rows, frames) = make_xml(&plan, &window, rate, &media)?;
    let timeline = plan.caption_timeline();
    let source_srt = timeline.srt(plan.time_base);
    let simplified = simplified_translation.unwrap_or(&source_srt);
    for srt in [simplified_translation, traditional].into_iter().flatten() {
        ensure!(
            !source_srt.is_empty() && cue_times(srt)? == cue_times(&source_srt)?,
            "简繁字幕需要与计划逐条对齐"
        );
    }
    let original_hash = hash_file(project)?;
    fs::create_dir(dir).context("请选择新的空闲目录，父目录必须存在")?;
    let backup_path = dir.join("original-backup.prproj");
    let mut backup = create(&backup_path)?;
    std::io::copy(&mut File::open(project)?, &mut backup)?;
    backup.sync_all()?;
    ensure!(
        hash_file(&backup_path)? == original_hash,
        "原工程在备份时发生变化，请重新准备"
    );
    write_new(&dir.join("sequence.xml"), xml.as_bytes())?;
    if !simplified.is_empty() {
        write_new(&dir.join("simplified.srt"), simplified.as_bytes())?;
    }
    if let Some(srt) = traditional {
        write_new(&dir.join("traditional.srt"), srt.as_bytes())?;
    }

    let manifest = json!({
        "schema":1, "snapshot":snapshot_value, "originalSha256":original_hash,
        "planTextSha256":format!("{:x}", Sha256::digest(plan_text.as_bytes())),
        "planRevision":raw_plan.get("plan").unwrap_or(&raw_plan).get("revision"),
        "segments":rows, "outputFrames":frames, "ticksPerFrame":rate.tpf.to_string(),
        "audio":media.channels.is_some(), "simplified":!simplified.is_empty(),
        "traditional":traditional.is_some(), "omittedSubtitles":timeline.outside.len()+timeline.needs_review.len(), "remappedSubtitles":timeline.remapped.len(), "outputCues":timeline.rows.len()
    });
    write_new(
        &dir.join("handoff.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    println!(
        "{}",
        json!({"ok":true,"directory":dir,"outputFrames":frames,"status":"prepared"})
    );
    Ok(())
}
