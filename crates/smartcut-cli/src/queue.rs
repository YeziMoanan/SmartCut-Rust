use crate::{
    PlanFile, SecondsRange, database_path, from_core_plan, media, new_job_id, option,
    parse_plan_file, store, to_core_plan,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use smartcut_core::EditPlan;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, UNIX_EPOCH},
};

type Options = BTreeMap<String, String>;

fn fingerprint(path: &Path) -> Result<String> {
    let mut file = File::open(path).context("无法打开队列中的源素材")?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "请选择单个媒体文件");
    let mut digest = Sha256::new();
    digest.update(metadata.len().to_le_bytes());
    digest.update(
        metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes(),
    );
    let mut buffer = [0u8; 8192];
    for offset in [
        0,
        metadata.len() / 2,
        metadata.len().saturating_sub(buffer.len() as u64),
    ] {
        file.seek(SeekFrom::Start(offset))?;
        let size = file.read(&mut buffer)?;
        digest.update(&buffer[..size]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn full_plan(options: &Options) -> Result<EditPlan> {
    let source = PathBuf::from(option(options, "input")?);
    let out = PathBuf::from(option(options, "output")?);
    let ffprobe = media::require_tool(options, "ffprobe", "ffprobe_path")?;
    let (_, duration) = media::probe_file(&source, &ffprobe)?;
    let request = PlanFile {
        cut_review: None,
        schema_version: crate::SCHEMA_VERSION,
        job_id: Some(new_job_id()),
        source_path: source,
        duration_seconds: duration,
        srt_path: Some(out.with_extension("srt")),
        output_path: Some(out),
        keep: vec![SecondsRange {
            start_seconds: 0.0,
            end_seconds: duration,
        }],
        subtitles: vec![],
        locked: vec![],
        output_audio_stream_indices: None,
        analysis_audio_stream_index: None,
        continuous_audio: None,
    };
    to_core_plan(&request)
}

fn enqueue(mut plan: EditPlan) -> Result<()> {
    // Each export owns its job and frozen copy, independently from later edits to the draft.
    plan.job_id = format!("queue-{}", new_job_id());
    plan.cut_review = None;
    ensure!(!plan.keep.is_empty(), "请至少选择一个区间");
    let source = Path::new(&plan.source_path);
    ensure!(source.is_absolute(), "队列需要绝对素材路径");
    for (destination, ext) in [(&plan.output_path, "mp4"), (&plan.srt_path, "srt")] {
        let path = Path::new(destination.as_deref().context("缺少输出路径")?);
        ensure!(
            path.is_absolute()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext)),
            "队列需要绝对的 .{ext} 输出路径"
        );
        ensure!(
            !path.exists(),
            "输出已存在，请更换文件名：{}",
            path.display()
        );
    }
    let signature = fingerprint(source)?;
    store()?.enqueue(&plan, &signature)?;
    println!("{}", json!({"ok":true,"id":plan.job_id}));
    Ok(())
}

fn run_one(options: &Options, plan: EditPlan, signature: &str) -> Result<()> {
    ensure!(
        fingerprint(Path::new(&plan.source_path))? == signature,
        "排队后素材发生变化，请重新导入并核对切点"
    );
    let request = serde_json::from_value(serde_json::to_value(from_core_plan(&plan, None, None))?)?;
    let observer = store()?;
    let id = plan.job_id.clone();
    let (cancel_tx, cancel_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    thread::scope(|scope| {
        scope.spawn(move || {
            loop {
                if observer.queue_cancel_requested(&id).unwrap_or(true) {
                    let _ = cancel_tx.send(());
                    break;
                }
                if stop_rx.recv_timeout(Duration::from_millis(150))
                    != Err(mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        });
        let result = media::export_parsed(options, request, plan, store, &cancel_rx);
        drop(stop_tx);
        result
    })
}

fn run(options: &Options) -> Result<()> {
    let mut db = store()?;
    let mut lock_path = database_path()?.into_os_string();
    lock_path.push(".queue-runner.lock");
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    guard
        .try_lock()
        .context("另一个队列正在运行或工作目录无法加锁")?;
    db.recover_queue()?;
    let mut processed = 0;
    let mut failed = 0;
    while let Some((plan, signature)) = db.claim_next()? {
        let id = plan.job_id.clone();
        println!("{}", json!({"event":"queueStarted","id":id}));
        let result = run_one(options, plan, &signature);
        let error = result.err().map(|e| format!("{e:#}"));
        if error.is_some() {
            failed += 1;
        }
        db.finish_queued(&id, error.as_deref())?;
        processed += 1;
        println!(
            "{}",
            json!({"event":"queueFinished","id":id,"detail":error})
        );
    }
    println!(
        "{}",
        json!({"ok":true,"processed":processed,"unsuccessful":failed})
    );
    Ok(())
}

pub(crate) fn command(options: &Options) -> Result<()> {
    match option(options, "action")? {
        "list" => println!("{}", json!({"ok":true,"items":store()?.queue_rows()?})),
        "add" => return enqueue(parse_plan_file(Path::new(option(options, "plan")?))?.1),
        "add-source" => return enqueue(full_plan(options)?),
        "run" => return run(options),
        action @ ("cancel" | "retry" | "up" | "down") => {
            store()?.adjust_queue(option(options, "id")?, action)?;
            println!("{}", json!({"ok":true}));
        }
        _ => bail!("不支持的队列操作"),
    }
    Ok(())
}
