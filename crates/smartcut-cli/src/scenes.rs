use crate::{media, option, sound};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{collections::BTreeMap, fs, io::Read, path::Path, process::Command};

const FRAME_BYTES: usize = 32 * 18;
const SAMPLE_MS: u64 = 250;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SceneEvent {
    time_ms: u64,
    start_ms: u64,
    end_ms: u64,
    change_percent: u64,
}

fn events(mut frames: impl Read, duration_ms: u64) -> Result<Vec<SceneEvent>> {
    let (mut previous, mut frame) = ([0_u8; FRAME_BYTES], [0_u8; FRAME_BYTES]);
    let mut samples = 0_u64;
    let mut result = Vec::new();
    loop {
        if frames.read(&mut frame[..1])? == 0 {
            break;
        }
        frames
            .read_exact(&mut frame[1..])
            .context("视频采样帧不完整")?;
        let time = samples * SAMPLE_MS;
        if samples > 0 && time < duration_ms {
            let total: u64 = frame
                .iter()
                .zip(previous)
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum();
            let change = total * 100 / (FRAME_BYTES as u64 * 255);
            if change >= 18 {
                let start = time.saturating_sub(1000);
                let end = (time + 1000).min(duration_ms);
                if let Some(last) = result
                    .last_mut()
                    .filter(|last: &&mut SceneEvent| last.end_ms >= start)
                {
                    last.end_ms = end;
                    if last.change_percent < change {
                        last.change_percent = change;
                        last.time_ms = time;
                    }
                } else {
                    ensure!(result.len() < 100_000, "镜头证据超过数量限制");
                    result.push(SceneEvent {
                        time_ms: time,
                        start_ms: start,
                        end_ms: end,
                        change_percent: change,
                    });
                }
            }
        }
        std::mem::swap(&mut frame, &mut previous);
        samples += 1;
    }
    ensure!(samples > 0, "素材没有可解码的视频帧");
    Ok(result)
}

pub(super) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let source = Path::new(option(options, "scene-input")?).canonicalize()?;
    let ffmpeg = media::require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffprobe = media::require_tool(options, "ffprobe", "ffprobe_path")?;
    let metadata = fs::metadata(&source)?;
    let (_, duration) = media::probe_file(&source, &ffprobe)?;
    ensure!(duration.is_finite() && duration > 0., "无法定位源时长");
    let duration_ms = (duration * 1000.0).round() as u64;
    let cancel = sound::cancel_flag();
    let result = sound::run(
        Command::new(ffmpeg)
            .args(["-nostdin", "-v", "error", "-copyts", "-start_at_zero", "-i"])
            .arg(&source)
            .args([
                "-map",
                "0:V:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                "fps=fps=4:start_time=0,scale=32:18:flags=area,format=gray",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ]),
        &cancel,
        move |input| events(input, duration_ms),
    )?;
    let after = fs::metadata(&source)?;
    ensure!(
        metadata.len() == after.len() && metadata.modified()? == after.modified()?,
        "扫描期间素材已变化，请重新导入"
    );
    println!(
        "{}",
        serde_json::json!({"ok":true,"durationMs":duration_ms,"events":result})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protects_nearby_hard_cuts_in_one_window_and_rejects_partial_frames() {
        let data: Vec<_> = [
            vec![0; 8 * FRAME_BYTES],
            vec![255; 4 * FRAME_BYTES],
            vec![0; 8 * FRAME_BYTES],
        ]
        .concat();
        let hits = events(data.as_slice(), 5000).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].start_ms, hits[0].end_ms), (1000, 4000));
        assert!(events(&data[..data.len() - 1], 5000).is_err());
    }
}
