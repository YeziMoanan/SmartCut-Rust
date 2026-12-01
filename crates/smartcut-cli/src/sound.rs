//! Track-level amplitude evidence. No speech classification or edit-plan mutation.
use crate::{media::require_tool, option};
use anyhow::{Context, Result, anyhow, ensure};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const MAX_INTERVALS: usize = 200_000;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Interval {
    start_ms: u64,
    end_ms: u64,
    kind: &'static str,
}

fn push(rows: &mut Vec<Interval>, start_ms: u64, end_ms: u64, kind: &'static str) -> Result<()> {
    if start_ms == end_ms {
        return Ok(());
    }
    ensure!(start_ms < end_ms, "声音区间次序错误");
    if let Some(last) = rows.last_mut()
        && last.kind == kind
        && last.end_ms == start_ms
    {
        last.end_ms = end_ms;
        return Ok(());
    }
    ensure!(
        rows.len() < MAX_INTERVALS,
        "声音区间过多，可增大最短持续时间后重试"
    );
    rows.push(Interval {
        start_ms,
        end_ms,
        kind,
    });
    Ok(())
}

fn boundaries(input: impl Read, duration_ms: u64) -> Result<Vec<Interval>> {
    let mut reader = BufReader::new(input);
    let (mut decoded, mut cursor, mut quiet) = (false, 0, None);
    let mut rows = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let length = reader.by_ref().take(4097).read_until(b'\n', &mut line)?;
        if length == 0 {
            break;
        }
        ensure!(length <= 4096, "FFmpeg 声音检测元数据行过长");
        let line = std::str::from_utf8(&line)?.trim_end();
        if line == "smartcut.decoded=1" {
            decoded = true;
            continue;
        }
        let (value, start) = if let Some(value) = line.strip_prefix("lavfi.silence_start=") {
            (value, true)
        } else if let Some(value) = line.strip_prefix("lavfi.silence_end=") {
            (value, false)
        } else {
            continue;
        };
        let seconds: f64 = value.parse().context("FFmpeg 声音检测时间格式无效")?;
        ensure!(
            seconds.is_finite() && seconds >= 0.0,
            "FFmpeg 声音区间时间无效"
        );
        let time = ((seconds * 1000.0).round() as u64).min(duration_ms);
        if start {
            ensure!(quiet.is_none() && time >= cursor, "低音量起点次序错误");
            push(&mut rows, cursor, time, "activity")?;
            quiet = Some(time);
        } else {
            let begin = quiet.take().context("收到没有起点的低音量结束标记")?;
            push(&mut rows, begin, time, "silence")?;
            cursor = time;
        }
    }
    ensure!(decoded, "所选音轨没有可解码的音频帧");
    match quiet {
        Some(begin) => push(&mut rows, begin, duration_ms, "silence")?,
        None => push(&mut rows, cursor, duration_ms, "activity")?,
    }
    Ok(rows)
}

fn check_cancel(flag: &AtomicBool) -> Result<()> {
    ensure!(!flag.load(Ordering::Acquire), "任务已取消");
    Ok(())
}

fn stderr_tail(mut stream: impl Read) -> io::Result<String> {
    let mut tail = Vec::new();
    let mut buf = [0; 2048];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > 8192 {
            tail.drain(..tail.len() - 8192);
        }
    }
    Ok(String::from_utf8_lossy(&tail).trim().to_owned())
}

// Media may take minutes to yield even the first boundary; cancellation never waits on a pipe read.
pub(crate) fn run<T: Send + 'static>(
    cmd: &mut Command,
    flag: &AtomicBool,
    consume: impl FnOnce(ChildStdout) -> Result<T> + Send + 'static,
) -> Result<T> {
    check_cancel(flag)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动 {}", cmd.get_program().to_string_lossy()))?;
    let stdout = child.stdout.take().expect("stdout configured as pipe");
    let stderr = child.stderr.take().expect("stderr configured as pipe");
    let mut reading = Some(thread::spawn(move || consume(stdout)));
    let errors = thread::spawn(move || stderr_tail(stderr));
    let mut parsed = None;
    let status = (|| -> Result<_> {
        loop {
            check_cancel(flag)?;
            if reading.as_ref().is_some_and(|reader| reader.is_finished()) {
                parsed = Some(
                    reading
                        .take()
                        .unwrap()
                        .join()
                        .map_err(|_| anyhow!("分析输出读取失败"))??,
                );
            }
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(25));
        }
    })();
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let tail = errors.join().map_err(|_| anyhow!("诊断读取失败"))??;
    let rest = reading.map(|handle| {
        handle
            .join()
            .map_err(|_| anyhow!("分析输出读取失败"))
            .and_then(|r| r)
    });
    let status = status?;
    ensure!(status.success(), "媒体工具退出 {status}：{tail}");
    check_cancel(flag)?;
    parsed.map(Ok).or(rest).context("缺少媒体工具结果")?
}

fn duration(path: &Path, ffprobe: &Path, indices: &[u32], cancel: &AtomicBool) -> Result<u64> {
    let doc: serde_json::Value = run(
        Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=index,codec_type",
                "-of",
                "json",
            ])
            .arg(path),
        cancel,
        |s| {
            let mut bytes = Vec::new();
            s.take((1 << 20) + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 1 << 20, "媒体轨道清单过大");
            Ok(serde_json::from_slice(&bytes)?)
        },
    )?;
    let streams = doc["streams"].as_array().context("素材缺少轨道信息")?;
    for &index in indices {
        ensure!(
            streams
                .iter()
                .any(|s| s["index"].as_u64() == Some(index.into())
                    && s["codec_type"].as_str() == Some("audio")),
            "所选全局流索引 {index} 不属于音轨"
        );
    }
    let secs = doc["format"]["duration"]
        .as_str()
        .context("素材缺少时长")?
        .parse::<f64>()?;
    ensure!(
        secs.is_finite() && (0.0005..=(i64::MAX as f64 / 1_000_000.0)).contains(&secs),
        "素材时长无效"
    );
    Ok((secs * 1000.0).round() as u64)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuxiliaryActivity<'a> {
    stream_index: u32,
    role: &'a str,
    minimum_quiet_ms: u64,
    protected: Vec<smartcut_core::suggestion::Span>,
}

// Both decoders use the same source clock and produce disjoint sorted intervals.
fn intersect_activity(
    voice: &[Interval],
    auxiliary: &[Interval],
) -> Result<Vec<smartcut_core::suggestion::Span>> {
    let mut protected = Vec::new();
    let mut quiet = voice.iter().filter(|row| row.kind == "silence").peekable();
    let mut active = auxiliary
        .iter()
        .filter(|row| row.kind == "activity")
        .peekable();
    while let (Some(v), Some(a)) = (quiet.peek(), active.peek()) {
        let (voice_end, aux_end) = (v.end_ms, a.end_ms);
        let start_ms = v.start_ms.max(a.start_ms);
        let end_ms = voice_end.min(aux_end);
        if start_ms < end_ms {
            ensure!(protected.len() < MAX_INTERVALS, "辅助轨保护区间过多");
            protected.push(smartcut_core::suggestion::Span { start_ms, end_ms });
        }
        if voice_end <= aux_end {
            quiet.next();
        }
        if aux_end <= voice_end {
            active.next();
        }
    }
    Ok(protected)
}

fn detect(
    path: &Path,
    ffmpeg: &Path,
    stream_index: u32,
    threshold_db: f64,
    minimum_ms: u64,
    duration_ms: u64,
    cancel: &AtomicBool,
) -> Result<Vec<Interval>> {
    // Frame metadata, not diagnostic log text. No downmix or changes to channel count.
    // first_pts aligns decoded samples with source time zero, including a delayed first packet.
    let output = r"file='pipe\:1':direct=1";
    let filter = format!(
        "ametadata=add:key=smartcut.decoded:value=1:enable='eq(n,0)',ametadata=print:key=smartcut.decoded:{output},\
         aresample=async=1:min_hard_comp=0.001:first_pts=0,apad=whole_dur={duration_ms}ms,atrim=end={duration_ms}ms,\
         silencedetect=noise={threshold_db}dB:d={minimum_ms}ms,ametadata=print:key=lavfi.silence_start:{output},\
         ametadata=print:key=lavfi.silence_end:{output}"
    );
    run(
        Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-xerror",
                "-copyts",
                "-start_at_zero",
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                &format!("0:{stream_index}"),
                "-vn",
                "-sn",
                "-dn",
                "-af",
                &filter,
                "-c:a",
                "pcm_f32le",
                "-f",
                "null",
                "-",
            ]),
        cancel,
        move |s| boundaries(s, duration_ms),
    )
}

pub(crate) fn analyze(options: &BTreeMap<String, String>) -> Result<()> {
    let source = Path::new(option(options, "input")?)
        .canonicalize()
        .context("无法定位素材文件")?;
    ensure!(source.is_file(), "素材不是文件");
    let index = option(options, "stream-index")?
        .parse::<u32>()
        .context("音轨索引必须为非负整数")?;
    let threshold = options
        .get("threshold-db")
        .map_or("-45", String::as_str)
        .parse::<f64>()?;
    let minimum = options
        .get("minimum-ms")
        .map_or("500", String::as_str)
        .parse::<u64>()?;
    ensure!((-100.0..=0.0).contains(&threshold), "阈值应为 -100 到 0 dB");
    ensure!(
        (1..=60_000).contains(&minimum),
        "最短低音量区间应为 1 至 60000 毫秒"
    );
    let cancel = cancel_flag();
    let ffprobe = require_tool(options, "ffprobe", "ffprobe_path")?;
    let ffmpeg = require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let auxiliary = match (options.get("aux-stream-index"), options.get("aux-role")) {
        (None, None) => None,
        (Some(idx), Some(role)) => {
            let idx: u32 = idx.parse().context("辅助轨索引必须为非负整数")?;
            ensure!(index != idx, "请选择与人声分析轨不同的辅助音轨");
            ensure!(
                matches!(role.as_str(), "game" | "music" | "action"),
                "辅助轨角色应为 game、music 或 action"
            );
            Some((idx, role.as_str()))
        }
        _ => anyhow::bail!("请选择辅助音轨及其角色"),
    };
    let indices: Vec<_> = std::iter::once(index)
        .chain(auxiliary.map(|(i, _)| i))
        .collect();
    let duration_ms = duration(&source, &ffprobe, &indices, &cancel)?;
    let intervals = detect(
        &source,
        &ffmpeg,
        index,
        threshold,
        minimum,
        duration_ms,
        &cancel,
    )?;
    let auxiliary = if let Some((stream_index, role)) = auxiliary {
        let minimum_quiet_ms = minimum.min(50);
        let activity = detect(
            &source,
            &ffmpeg,
            stream_index,
            threshold,
            minimum_quiet_ms,
            duration_ms,
            &cancel,
        )?;
        Some(AuxiliaryActivity {
            stream_index,
            role,
            minimum_quiet_ms,
            protected: intersect_activity(&intervals, &activity)?,
        })
    } else {
        None
    };
    check_cancel(&cancel)?;
    emit_analysis(index, duration_ms, threshold, minimum, intervals, auxiliary)
}

pub(crate) fn cancel_flag() -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancel);
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            match input.by_ref().take(512).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_)
                    if String::from_utf8_lossy(&line)
                        .trim()
                        .eq_ignore_ascii_case("cancel") =>
                {
                    signal.store(true, Ordering::Release);
                    return;
                }
                _ => {}
            }
        }
    });
    cancel
}

fn emit_analysis(
    index: u32,
    duration_ms: u64,
    threshold: f64,
    minimum: u64,
    intervals: Vec<Interval>,
    auxiliary: Option<AuxiliaryActivity<'_>>,
) -> Result<()> {
    // Serialize rows directly instead of duplicating the full evidence array as a serde_json::Value.
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Analysis<'a> {
        stream_index: u32,
        duration_ms: u64,
        threshold_db: f64,
        minimum_ms: u64,
        intervals: Vec<Interval>,
        #[serde(skip_serializing_if = "Option::is_none")]
        auxiliary: Option<AuxiliaryActivity<'a>>,
    }
    #[derive(Serialize)]
    struct Response<'a> {
        ok: bool,
        analysis: Analysis<'a>,
    }
    let result = Response {
        ok: true,
        analysis: Analysis {
            stream_index: index,
            duration_ms,
            threshold_db: threshold,
            minimum_ms: minimum,
            intervals,
            auxiliary,
        },
    };
    use std::io::Write;
    let mut output = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires user-installed FFmpeg and ffprobe on PATH"]
    fn real_multitrack_pcm_source_clock_and_cancellation() {
        let root = std::env::temp_dir().join(format!(
            "smartcut-声音证据 test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("双轨 截断.mkv");
        struct Fixture<'a>(&'a Path, &'a Path);
        impl Drop for Fixture<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0);
                let _ = std::fs::remove_dir(self.1);
            }
        }
        let _fixture = Fixture(&path, &root);
        let ffmpeg = Path::new("ffmpeg");
        let ffprobe = Path::new("ffprobe");
        let encoded = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:r=5:d=5",
                "-f",
                "lavfi",
                "-i",
                r"aevalsrc=if(between(t\,2\,3)\,0\,0.2*sin(2*PI*330*t)):s=48000:d=5",
                "-itsoffset",
                "1",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.2*sin(2*PI*440*t)|-0.2*sin(2*PI*440*t):s=48000:d=2",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "ffv1",
                "-c:a",
                "pcm_s16le",
                "-n",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            encoded.status.success(),
            "{}",
            String::from_utf8_lossy(&encoded.stderr)
        );
        let flag = AtomicBool::new(false);
        let total = duration(&path, ffprobe, &[1, 2], &flag).unwrap();
        assert_eq!(total, 5000);
        assert!(duration(&path, ffprobe, &[0], &flag).is_err());
        for (index, expected) in [
            (
                1,
                [
                    (0, 2000, "activity"),
                    (2000, 3000, "silence"),
                    (3000, 5000, "activity"),
                ],
            ),
            (
                2,
                [
                    (0, 1000, "silence"),
                    (1000, 3000, "activity"),
                    (3000, 5000, "silence"),
                ],
            ),
        ] {
            let rows = detect(&path, ffmpeg, index, -45., 500, total, &flag).unwrap();
            assert_eq!(rows.len(), 3, "A{index} {rows:?}");
            for (row, (start, end, kind)) in rows.iter().zip(expected) {
                assert_eq!(row.kind, kind, "A{index} {rows:?}");
                assert!(
                    row.start_ms.abs_diff(start) <= 3 && row.end_ms.abs_diff(end) <= 3,
                    "A{index} {rows:?}"
                );
            }
        }

        thread::scope(|s| {
            s.spawn(|| {
                thread::sleep(Duration::from_millis(300));
                flag.store(true, Ordering::Release);
            });
            let now = std::time::Instant::now();
            let error = run(
                Command::new(ffmpeg).args([
                    "-v", "error", "-nostdin", "-re", "-f", "lavfi", "-i", "anullsrc", "-t", "10",
                    "-f", "null", "-",
                ]),
                &flag,
                |mut stream| Ok(io::copy(&mut stream, &mut io::sink())?),
            )
            .unwrap_err();
            assert!(error.to_string().contains("任务已取消"), "{error:#}");
            assert!(now.elapsed() < Duration::from_secs(5));
        });
    }
    #[test]
    fn reports_delayed_start_and_closes_a_quiet_tail_on_eof() {
        let rows = boundaries(b"smartcut.decoded=1\nlavfi.silence_start=0\nlavfi.silence_end=1\nlavfi.silence_start=2\n".as_slice(), 3000).unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.start_ms, r.end_ms, r.kind))
                .collect::<Vec<_>>(),
            [
                (0, 1000, "silence"),
                (1000, 2000, "activity"),
                (2000, 3000, "silence")
            ]
        );
    }
    #[test]
    fn empty_or_inconsistent_media_cannot_be_reported_as_activity() {
        assert!(boundaries(&[][..], 500).is_err());
        assert!(
            boundaries(
                b"smartcut.decoded=1\nlavfi.silence_end=0.4\n".as_slice(),
                500
            )
            .is_err()
        );
        assert!(
            boundaries(
                b"smartcut.decoded=1\nlavfi.silence_start=nan\n".as_slice(),
                500
            )
            .is_err()
        );
    }
}
