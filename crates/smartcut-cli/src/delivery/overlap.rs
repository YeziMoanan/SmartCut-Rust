use crate::media;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use smartcut_core::{EditPlan, format_srt_timestamp};
use std::{
    fmt::Write,
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::Command,
    sync::mpsc::Receiver,
};

struct Shot {
    start: u64,
    end: u64,
    // Incoming transition length, in frames.
    overlap: u64,
    removed: u64,
}

/// xfade requires one picture at every position on a CFR grid. Verify packet PTS
/// instead of inferring this from the two average rates, which can agree for VFR.
fn verify_grid(
    probe: &Path,
    input: &Path,
    dir: &Path,
    fps: f64,
    frames: u64,
    cancel: &Receiver<()>,
) -> Result<()> {
    let dump = dir.join("overlap-pts.txt");
    let mut probe_cmd = Command::new(probe);
    probe_cmd
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_packets",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
        ])
        .arg(input)
        .arg("-o")
        .arg(&dump);
    let (status, detail) = media::run_quiet_media_process(&mut probe_cmd, cancel, probe)?;
    ensure!(status.success(), "无法验证成片的帧时间：{detail}");
    let mut seen = vec![false; usize::try_from(frames)?];
    for line in BufReader::new(fs::File::open(&dump)?).lines() {
        let pts: f64 = line?
            .trim()
            .split(',')
            .next()
            .unwrap_or("")
            .parse()
            .context("成片帧时间缺失")?;
        let n = pts * fps;
        let frame = n.round();
        ensure!(
            n.is_finite()
                && (n - frame).abs() < 0.002
                && frame >= 0.0
                && frame < frames as f64
                && !seen[frame as usize],
            "镜头叠化需要恒定帧率，成片包含偏离时间网格的画面"
        );
        seen[frame as usize] = true;
    }
    ensure!(
        seen.iter().all(|present| *present),
        "镜头叠化需要连续的画面时间戳"
    );
    fs::remove_file(dump)?;
    Ok(())
}

fn shots(plan: &EditPlan, fps: f64, ms: u32) -> Result<Vec<Shot>> {
    let mut ranges: Vec<smartcut_core::TimeRange> = Vec::new();
    for range in &plan.keep {
        if let Some(last) = ranges.last_mut().filter(|r| r.end == range.start) {
            last.end = range.end;
        } else {
            ranges.push(*range);
        }
    }
    ensure!(
        (2..=16).contains(&ranges.len()),
        "镜头叠化一次支持 2 至 16 个非相邻镜头"
    );
    let requested = (f64::from(ms) * fps / 1000.0).round() as u64;
    let mut previous = 0;
    let mut removed = 0;
    let mut start = 0;
    let mut shots = Vec::new();
    for (i, range) in ranges.into_iter().enumerate() {
        let exact = plan.time_base.ticks_to_seconds(range.duration()) * fps;
        let length = exact.round() as u64;
        ensure!(
            (exact - length as f64).abs() < 0.002 && length > 0,
            "镜头 {} 的时长未落在成片帧网格上，请使用整帧切点",
            i + 1
        );
        let overlap = requested.min(previous / 2).min(length / 2);
        ensure!(
            i == 0 || overlap >= 2,
            "镜头 {} 太短，叠化至少需要两帧",
            i + 1
        );
        removed += overlap;
        shots.push(Shot {
            start,
            end: start + length,
            overlap,
            removed,
        });
        start += length;
        previous = length;
    }
    Ok(shots)
}

fn captions(plan: &EditPlan, shots: &[Shot], fps: f64) -> Result<String> {
    let mut srt = String::new();
    let mut previous_end = 0.0;
    for (index, (_, cue)) in plan.caption_timeline().rows.into_iter().enumerate() {
        let a = plan.time_base.ticks_to_seconds(cue.start);
        let b = plan.time_base.ticks_to_seconds(cue.end);
        let shot = shots
            .iter()
            .find(|s| a * fps >= s.start as f64 - 0.002 && b * fps <= s.end as f64 + 0.002)
            .context("有字幕横跨两个镜头，请先复核字幕后再叠化")?;
        let shift = shot.removed as f64 / fps;
        let start = a - shift;
        let end = b - shift;
        ensure!(
            start >= previous_end - 0.000001,
            "叠化后第 {} 条字幕与前一条重叠。请缩短转场或调整字幕",
            index + 1
        );
        previous_end = end;
        writeln!(
            srt,
            "{}\n{} --> {}\n{}\n",
            index + 1,
            format_srt_timestamp(start),
            format_srt_timestamp(end),
            cue.text.trim()
        )?;
    }
    Ok(srt)
}

pub(super) struct Input<'a> {
    pub ffmpeg: &'a Path,
    pub ffprobe: &'a Path,
    pub video: &'a Path,
    pub work: &'a Path,
    pub metadata: &'a Value,
    pub plan: &'a EditPlan,
    pub cancel: &'a Receiver<()>,
}

pub(super) fn render(input: Input<'_>, ms: u32, burn: bool) -> Result<(Value, f64)> {
    let Input {
        ffmpeg,
        ffprobe,
        video,
        work,
        metadata,
        plan,
        cancel,
    } = input;
    ensure!((1..=2000).contains(&ms), "镜头叠化范围为 1–2000 毫秒");
    let v = &metadata["video"][0];
    let fps = v["avgFrameRate"].as_f64().context("成片缺少帧率")?;
    let nominal = v["rFrameRate"].as_f64().context("成片缺少标称帧率")?;
    ensure!(
        fps > 0.0 && (fps - nominal).abs() < 0.001,
        "镜头叠化需要恒定帧率"
    );
    let shots = shots(plan, fps, ms)?;
    let last = shots.last().unwrap();
    ensure!(
        v["frameCount"].as_u64() == Some(last.end),
        "冻结计划与成片帧数不符，无法叠化"
    );
    verify_grid(ffprobe, video, work, fps, last.end, cancel)?;
    let srt = captions(plan, &shots, fps)?;
    ensure!(!burn || !srt.is_empty(), "成片字幕为空，请先添加字幕");
    fs::write(work.join("delivery.srt"), srt)?;
    let tracks = metadata["audio"]
        .as_array()
        .context("无法读取成片音轨")?
        .len();
    let continuous = plan
        .continuous_audio
        .map(|clock| {
            if tracks == 1 {
                return Ok(0);
            }
            plan.output_audio_stream_indices
                .as_ref()
                .and_then(|indices| indices.iter().position(|i| *i == clock.stream_index))
                .context("请在计划中明确列出交付轨顺序，再为含连续背景轨的多轨成片叠化")
        })
        .transpose()?;
    let mut c = Command::new(ffmpeg);
    c.current_dir(work).args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-n",
        "-filter_complex_threads",
        "1",
    ]);
    let mut graph = Vec::new();
    let mut seams = Vec::new();
    let secs = |frames: u64| frames as f64 / fps;
    let frames = last.end - last.removed;
    let duration = secs(frames);
    for (i, s) in shots.iter().enumerate() {
        let len = s.end - s.start;
        c.args([
            "-threads",
            "1",
            "-ss",
            &format!("{:.9}", secs(s.start)),
            "-t",
            &format!("{:.9}", secs(len)),
            "-i",
        ])
        .arg(video);
        graph.push(format!(
            "[{i}:v:0]trim=end_frame={len},setpts=PTS-STARTPTS,settb=AVTB[v{i}]"
        ));
        for a in (0..tracks).filter(|a| Some(*a) != continuous) {
            graph.push(format!("[{i}:a:{a}]aresample=async=1:first_pts=0,apad,atrim=duration={:.9},asetpts=PTS-STARTPTS[a{i}_{a}]",secs(len)));
        }
        if i > 0 {
            let previous = if i == 1 {
                "v0".into()
            } else {
                format!("x{}", i - 1)
            };
            let offset = secs(s.start - s.removed);
            let overlap = secs(s.overlap);
            graph.push(format!("[{previous}][v{i}]xfade=transition=fade:duration={overlap:.9}:offset={offset:.9}[x{i}]"));
            for a in (0..tracks).filter(|a| Some(*a) != continuous) {
                let previous = if i == 1 {
                    format!("a0_{a}")
                } else {
                    format!("ax{}_{a}", i - 1)
                };
                graph.push(format!(
                    "[{previous}][a{i}_{a}]acrossfade=d={overlap:.9}:c1=tri:c2=tri[ax{i}_{a}]"
                ));
            }
            seams.push(json!({"originalSeamSeconds":secs(s.start),"outputStartSeconds":offset,"overlapFrames":s.overlap}));
        }
    }
    let n = shots.len() - 1;
    let mut video_output = format!("[x{n}]");
    if burn {
        graph.push(format!(
            "{video_output}subtitles=filename=delivery.srt[burned]"
        ));
        video_output = "[burned]".into();
    }
    if let Some(a) = continuous {
        let index = shots.len();
        c.args(["-t", &format!("{duration:.9}"), "-i"]).arg(video);
        graph.push(format!("[{index}:a:{a}]aresample=async=1:first_pts=0,apad,atrim=duration={duration:.9},asetpts=PTS-STARTPTS[continuous]"));
    }
    fs::write(work.join("overlap.ffgraph"), graph.join(";"))?;
    c.args([
        "-filter_complex_script",
        "overlap.ffgraph",
        "-map",
        &video_output,
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "20",
        "-pix_fmt",
        "yuv420p",
        "-fps_mode",
        "vfr",
    ]);
    for a in 0..tracks {
        c.args([
            "-map",
            &if Some(a) == continuous {
                "[continuous]".into()
            } else {
                format!("[ax{n}_{a}]")
            },
        ]);
    }
    c.args([
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-t",
        &format!("{duration:.9}"),
        "overlap.mp4",
    ]);
    let (status, message) = media::run_quiet_media_process(&mut c, cancel, ffmpeg)?;
    ensure!(status.success(), "镜头叠化失败：{message}");
    let path = work.join("overlap.mp4");
    let (metadata, actual) = media::probe_file(&path, ffprobe)?;
    ensure!(
        metadata["video"][0]["frameCount"].as_u64() == Some(frames)
            && metadata["audio"].as_array().map(Vec::len) == Some(tracks)
            && (actual - duration).abs() <= 0.05,
        "叠化后帧数、音轨或时长与计划不符"
    );
    verify_grid(ffprobe, &path, work, fps, frames, cancel)?;
    fs::remove_file(work.join("overlap.ffgraph"))?;
    Ok((
        json!({"requestedMs":ms,"frames":frames,"seams":seams}),
        duration,
    ))
}
