use crate::{option, store};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use smartcut_store::{TranscriptRecord, TranscriptStatus};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const WORKER_SOURCE: &[u8] = include_bytes!("../../../ai-worker/transcribe.py");
const PREPROCESS_VERSION: &str = "pcm16k-mono-source-clock-v2";
const WORKER_PROTOCOL_VERSION: u32 = 1;
const MAX_RESULT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SEGMENTS: usize = 200_000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptFile {
    schema_version: u32,
    protocol_version: u32,
    provider: String,
    provider_version: String,
    model_path: String,
    language: Option<String>,
    language_probability: Option<f64>,
    duration_ms: u64,
    segments: Vec<TranscriptSegment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptSegment {
    start_ms: u64,
    end_ms: u64,
    text: String,
    #[serde(default)]
    words: Vec<TranscriptWord>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptWord {
    start_ms: u64,
    end_ms: u64,
    text: String,
    probability: Option<f64>,
}

pub(crate) struct TemporaryFiles(Vec<PathBuf>);

impl TemporaryFiles {
    pub(crate) fn new(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }
    pub(crate) fn reserve(&mut self, stem: &str, extension: &str) -> Result<PathBuf> {
        let path = unique_path(&std::env::temp_dir(), stem, extension)?;
        self.0.push(path.clone());
        Ok(path)
    }
}

impl Drop for TemporaryFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[derive(Debug)]
struct TaskCancelled;

impl std::fmt::Display for TaskCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("任务已取消")
    }
}

impl std::error::Error for TaskCancelled {}

pub(crate) fn cancellation_receiver() -> Receiver<()> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::stdin().lock()) {
            match line {
                Ok(line) if line.trim().eq_ignore_ascii_case("cancel") => {
                    let _ = sender.send(());
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    receiver
}

fn check_cancelled(cancel: &Receiver<()>) -> Result<()> {
    if matches!(cancel.try_recv(), Ok(())) {
        Err(TaskCancelled.into())
    } else {
        Ok(())
    }
}

fn cancellation_tick(cancel: &Receiver<()>) -> bool {
    let interval = Duration::from_millis(50);
    match cancel.recv_timeout(interval) {
        Ok(()) => true,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            std::thread::sleep(interval);
            false
        }
        Err(mpsc::RecvTimeoutError::Timeout) => false,
    }
}

pub(crate) fn cache_root() -> Result<PathBuf> {
    let database = crate::database_path()?;
    let state_root = database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .context("SQLite 数据库没有有效的状态目录")?;
    Ok(state_root.join("cache").join("transcripts"))
}

fn model_fingerprint(model_dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    let mut pending = vec![model_dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)
            .with_context(|| format!("无法读取模型目录 {}", directory.display()))?
        {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
                continue;
            }
            if !kind.is_file() && !kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                files.push(path);
            }
            if files.len() > 100_000 {
                bail!("模型目录文件数超过 100000，拒绝计算模型指纹");
            }
        }
    }
    files.sort();
    if files.is_empty() {
        bail!("本地模型目录为空");
    }

    let mut digest = Sha256::new();
    hash_field(&mut digest, model_dir.to_string_lossy().as_bytes());
    for path in files {
        let relative = path
            .strip_prefix(model_dir)
            .context("模型目录中包含无法规范化的路径")?;
        let metadata = fs::metadata(&path)?;
        let modified = metadata
            .modified()
            .unwrap_or(SystemTime::UNIX_EPOCH)
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos().to_string())
            .unwrap_or_else(|error| format!("-{}", error.duration().as_nanos()));
        hash_field(&mut digest, relative.to_string_lossy().as_bytes());
        hash_field(&mut digest, metadata.len().to_string().as_bytes());
        hash_field(&mut digest, modified.as_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn source_fingerprint(source: &Path) -> Result<(String, u64, String)> {
    let canonical =
        fs::canonicalize(source).with_context(|| format!("无法定位素材 {}", source.display()))?;
    let metadata = fs::metadata(&canonical)
        .with_context(|| format!("无法读取素材信息 {}", canonical.display()))?;
    let modified = metadata
        .modified()
        .unwrap_or(SystemTime::UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().to_string())
        .unwrap_or_else(|error| format!("-{}", error.duration().as_nanos()));
    let canonical_text = canonical.to_string_lossy().into_owned();
    let mut digest = Sha256::new();
    hash_field(&mut digest, canonical_text.as_bytes());
    hash_field(&mut digest, metadata.len().to_string().as_bytes());
    hash_field(&mut digest, modified.as_bytes());
    let mut file = fs::File::open(&canonical)?;
    let mut sample = [0_u8; 8192];
    for offset in [
        0,
        metadata.len() / 2,
        metadata.len().saturating_sub(sample.len() as u64),
    ] {
        file.seek(SeekFrom::Start(offset))?;
        let size = file.read(&mut sample)?;
        hash_field(&mut digest, &sample[..size]);
    }
    Ok((
        canonical_text,
        metadata.len(),
        format!("{:x}", digest.finalize()),
    ))
}

fn cache_key(
    source_fingerprint: &str,
    stream_index: u32,
    model_fingerprint: &str,
    language: &str,
    ffmpeg: &str,
) -> String {
    let mut digest = Sha256::new();
    let stream_index = stream_index.to_string();
    for field in [
        source_fingerprint.as_bytes(),
        stream_index.as_bytes(),
        model_fingerprint.as_bytes(),
        language.as_bytes(),
        ffmpeg.as_bytes(),
        PREPROCESS_VERSION.as_bytes(),
        b"faster-whisper-1.1.1-ctranslate2-4.5.0",
        WORKER_SOURCE,
    ] {
        hash_field(&mut digest, field);
    }
    format!("{:x}", digest.finalize())
}

fn hash_field(digest: &mut Sha256, value: &[u8]) {
    digest.update((value.len() as u64).to_le_bytes());
    digest.update(value);
}

fn unique_path(directory: &Path, stem: &str, extension: &str) -> Result<PathBuf> {
    for attempt in 0..16_u32 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = directory.join(format!(
            ".{stem}-{}-{nonce}-{attempt}.{extension}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("无法创建临时文件 {}", path.display()));
            }
        }
    }
    bail!("无法生成唯一的 ASR 临时文件名")
}

fn validate_audio_stream(media: &serde_json::Value, stream_index: u32) -> Result<()> {
    let audio_streams = media
        .get("audio")
        .and_then(serde_json::Value::as_array)
        .context("ffprobe 没有返回音轨列表")?;
    if audio_streams.iter().any(|stream| {
        stream.get("index").and_then(serde_json::Value::as_u64) == Some(u64::from(stream_index))
    }) {
        Ok(())
    } else {
        bail!("所选全局流索引 {stream_index} 不指向有效音轨，请重新探测素材并选择分析轨")
    }
}

fn validate_result(
    path: &Path,
    expected_model_path: &Path,
    source_duration_ms: u64,
) -> Result<TranscriptFile> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("AI worker 没有生成转写文件 {}", path.display()))?;
    if metadata.len() == 0 || metadata.len() > MAX_RESULT_BYTES {
        bail!("转写结果大小无效（{} 字节）", metadata.len());
    }
    let result: TranscriptFile = serde_json::from_slice(
        &fs::read(path).with_context(|| format!("无法读取转写结果 {}", path.display()))?,
    )
    .context("AI worker 返回了无效的转写 JSON")?;
    if result.schema_version != 1 || result.protocol_version != WORKER_PROTOCOL_VERSION {
        bail!("不支持的 AI worker 结果协议或 schema 版本");
    }
    if result.provider != "faster-whisper"
        || result.provider_version != "1.1.1"
        || Path::new(&result.model_path) != expected_model_path
    {
        bail!("AI worker 结果中的模型或引擎身份与请求不符");
    }
    if result.duration_ms == 0 || result.duration_ms > source_duration_ms.saturating_add(1_000) {
        bail!("转写结果时长与源素材不匹配");
    }
    if result.segments.len() > MAX_SEGMENTS {
        bail!("转写结果段数超过安全上限");
    }
    if result
        .language_probability
        .is_some_and(|probability| !probability.is_finite() || !(0.0..=1.0).contains(&probability))
    {
        bail!("AI worker 返回了无效的语言置信度");
    }
    let mut previous_start = 0;
    for (index, segment) in result.segments.iter().enumerate() {
        if segment.start_ms >= segment.end_ms
            || segment.end_ms > result.duration_ms.saturating_add(500)
            || segment.text.trim().is_empty()
            || (index > 0 && segment.start_ms < previous_start)
        {
            bail!("转写结果第 {} 段的时间或文本无效", index + 1);
        }
        previous_start = segment.start_ms;
        if segment.words.len() > 10_000 {
            bail!("转写结果第 {} 段包含过多词级记录", index + 1);
        }
        for word in &segment.words {
            if word.start_ms >= word.end_ms
                || word.end_ms > result.duration_ms.saturating_add(500)
                || word.text.is_empty()
                || word
                    .probability
                    .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
            {
                bail!("转写结果第 {} 段包含无效词级记录", index + 1);
            }
        }
    }
    Ok(result)
}

fn read_cached_result(
    state_root: &Path,
    record: &TranscriptRecord,
    model_dir: &Path,
    duration_ms: u64,
) -> Result<Option<(PathBuf, TranscriptFile)>> {
    if record.status != TranscriptStatus::Completed {
        return Ok(None);
    }
    let Some(relative) = record.result_path.as_deref() else {
        return Ok(None);
    };
    let candidate = state_root.join(Path::new(relative));
    let canonical = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    let cache_root = fs::canonicalize(state_root.join("cache").join("transcripts"))?;
    if !canonical.starts_with(&cache_root) {
        bail!("SQLite 转写缓存路径越出了应用缓存目录");
    }
    Ok(validate_result(&canonical, model_dir, duration_ms)
        .ok()
        .map(|result| (canonical, result)))
}

pub(crate) fn run_cancellable(
    command: &mut Command,
    cancel: &Receiver<()>,
    description: &str,
) -> Result<(ExitStatus, String)> {
    check_cancelled(cancel)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("无法启动 {description}"))?;
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("无法读取 {description} 诊断流");
    };
    let stderr_thread = std::thread::spawn(move || read_stderr_tail(stderr));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let tail = stderr_thread
                    .join()
                    .unwrap_or_else(|_| "无法读取子进程诊断信息".to_owned());
                return Ok((status, tail));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(error).with_context(|| format!("检查 {description} 进程状态失败"));
            }
        }
        if cancellation_tick(cancel) {
            let _ = child.kill();
            child.wait().context("等待已取消子进程退出失败")?;
            let _ = stderr_thread.join();
            return Err(TaskCancelled.into());
        }
    }
}

fn run_python_worker(
    python: &str,
    worker: &Path,
    audio: &Path,
    model_dir: &Path,
    output: &Path,
    language: &str,
    cancel: &Receiver<()>,
) -> Result<()> {
    check_cancelled(cancel)?;
    let mut command = Command::new(python);
    command
        .arg(worker)
        .arg("--audio")
        .arg(audio)
        .arg("--model-dir")
        .arg(model_dir)
        .arg("--output")
        .arg(output)
        .arg("--language")
        .arg(language)
        .env("HF_HUB_OFFLINE", "1")
        .env("HF_HUB_DISABLE_TELEMETRY", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("无法启动 Python AI worker: {python}。请安装 Python 3.12 并配置 faster-whisper 依赖，或在 AI 设置中选择 Python 解释器"))?;
    let stdout = child.stdout.take().context("无法读取 AI worker 输出流")?;
    let stderr = child.stderr.take().context("无法读取 AI worker 错误流")?;
    let output_thread = std::thread::spawn(move || read_worker_events(BufReader::new(stdout)));
    let error_thread = std::thread::spawn(move || read_stderr_tail(stderr));
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Err(error) => {
                break Err(anyhow::Error::from(error).context("检查 AI worker 进程状态失败"));
            }
            Ok(None) => {}
        }
        if cancellation_tick(cancel) {
            break Err(TaskCancelled.into());
        }
    };
    if outcome.is_err() {
        let _ = child.kill();
        child.wait().context("等待 AI worker 退出失败")?;
    }
    let events = output_thread.join();
    let stderr = error_thread.join().unwrap_or_default();
    let status = outcome?;
    let complete = events.map_err(|_| anyhow::anyhow!("读取 AI worker 输出失败"))??;
    if !status.success() {
        bail!(
            "AI worker 转写失败（退出码 {:?}）：{}",
            status.code(),
            stderr
        );
    }
    if !complete {
        bail!("AI worker 未发送完整结束事件");
    }
    Ok(())
}

fn read_worker_events(mut reader: impl BufRead) -> Result<bool> {
    let mut total = 0;
    let mut complete = false;
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = (&mut reader).take(128 * 1024 + 1).read_line(&mut line)?;
        if bytes == 0 {
            return Ok(complete);
        }
        total += bytes;
        if bytes > 128 * 1024 || total > 4 * 1024 * 1024 {
            bail!("AI worker 输出超过上限");
        }
        let event: serde_json::Value =
            serde_json::from_str(line.trim()).context("AI worker 输出了无效的 JSONL 协议消息")?;
        if event["protocolVersion"].as_u64() != Some(u64::from(WORKER_PROTOCOL_VERSION)) {
            bail!("AI worker 协议版本不兼容");
        }
        if complete {
            bail!("AI worker 在完成后发送了额外事件");
        }
        match event["event"].as_str() {
            Some("progress") => {
                println!("{}", event);
                std::io::Write::flush(&mut std::io::stdout())?;
            }
            Some("complete") => complete = true,
            Some("error") => bail!(
                "AI worker 返回错误：{}",
                event["message"].as_str().unwrap_or("未提供原因")
            ),
            _ => bail!("AI worker 返回了未知事件类型"),
        }
    }
}

fn read_stderr_tail(mut stderr: impl Read) -> String {
    const LIMIT: usize = 16 * 1024;
    let mut buffer = [0; 4096];
    let mut tail = Vec::with_capacity(LIMIT);
    while let Ok(n) = stderr.read(&mut buffer) {
        if n == 0 {
            break;
        }
        let excess = (tail.len() + n).saturating_sub(LIMIT);
        tail.drain(..excess);
        tail.extend_from_slice(&buffer[..n]);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

fn emit_progress(stage: &str, progress: f64, message: &str) {
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "event": "progress",
            "stage": stage,
            "progress": progress,
            "message": message
        })
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

fn save_record(store: &mut smartcut_store::Store, record: &TranscriptRecord) -> Result<()> {
    store
        .upsert_transcript(record)
        .context("无法保存转写任务状态到 SQLite")?;
    Ok(())
}

pub(crate) fn configure_asr(options: &BTreeMap<String, String>) -> Result<()> {
    let mut store = store()?;
    if options.contains_key("default") {
        store.set_setting("asr_model_directory", "")?;
        store.set_setting("asr_python_path", "")?;
    } else {
        let python = option(options, "python")?.trim();
        if !python.is_empty() && Path::new(python).is_absolute() && !Path::new(python).is_file() {
            bail!("Python 解释器不存在: {python}");
        }
        if let Some(model) = options.get("model-dir") {
            let model = model.trim();
            if !model.is_empty() && !Path::new(model).is_dir() {
                bail!("本地模型目录不存在: {model}");
            }
            store.set_setting("asr_model_directory", model)?;
        }
        store.set_setting("asr_python_path", python)?;
    }
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "asrConfig": {
                "modelDirectory": store.get_setting("asr_model_directory")?.filter(|value| !value.is_empty()),
                "pythonPath": store.get_setting("asr_python_path")?.filter(|value| !value.is_empty())
            }
        })
    );
    Ok(())
}

pub(crate) fn get_asr_config() -> Result<()> {
    let database = store()?;
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "asrConfig": {
                "modelDirectory": database.get_setting("asr_model_directory")?.filter(|value| !value.is_empty()),
                "pythonPath": database.get_setting("asr_python_path")?.filter(|value| !value.is_empty())
            }
        })
    );
    Ok(())
}

pub(crate) fn configure_rank_python(options: &BTreeMap<String, String>) -> Result<()> {
    let path = option(options, "python")?.trim();
    if !Path::new(path).is_absolute() || !Path::new(path).is_file() {
        bail!("本地排序解释器不存在: {path}");
    }
    store()?.set_setting("rank_python_path", path)?;
    println!("{}", serde_json::json!({"ok":true}));
    Ok(())
}

fn read_asr_configuration(options: &BTreeMap<String, String>) -> Result<(PathBuf, String)> {
    let database = store()?;
    let model_value = options
        .get("model-dir")
        .cloned()
        .or(database.get_setting("asr_model_directory")?)
        .filter(|value| !value.trim().is_empty())
        .context("尚未配置本地语音模型目录，请先在 AI 设置中选择模型目录")?;
    let model_dir = fs::canonicalize(&model_value)
        .with_context(|| format!("无法定位本地模型目录: {model_value}"))?;
    if !model_dir.is_dir() {
        bail!("本地模型路径不是文件夹: {}", model_dir.display());
    }
    let python = options
        .get("python")
        .cloned()
        .or(database.get_setting("asr_python_path")?)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "python".to_owned());
    Ok((model_dir, python))
}

pub(crate) fn transcribe_command(options: &BTreeMap<String, String>) -> Result<()> {
    let input = PathBuf::from(option(options, "input")?);
    let stream_index = option(options, "stream-index")?
        .parse::<u32>()
        .context("参数 --stream-index 必须是非负整数")?;
    let cancel = cancellation_receiver();
    let language = options
        .get("language")
        .map(String::as_str)
        .unwrap_or("zh")
        .trim()
        .to_ascii_lowercase();
    if language != "auto"
        && (!(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_lowercase()))
    {
        bail!("参数 --language 必须是有效语言代码或 auto");
    }
    let source = fs::canonicalize(&input)
        .with_context(|| format!("素材不存在或无法定位: {}", input.display()))?;
    let (model_dir, python) = read_asr_configuration(options)?;
    let ffmpeg = crate::media::require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffprobe = crate::media::require_tool(options, "ffprobe", "ffprobe_path")?;
    let (media, source_duration) = crate::media::probe_file(&source, &ffprobe)?;
    validate_audio_stream(&media, stream_index)?;
    let source_duration_ms = (source_duration * 1_000.0).ceil() as u64;
    let (source_path, _source_bytes, source_sig) = source_fingerprint(&source)?;
    let model_sig = model_fingerprint(&model_dir)?;
    let decoder = crate::media::version(&ffmpeg).context("无法读取 FFmpeg 版本")?;
    let cache_key = cache_key(&source_sig, stream_index, &model_sig, &language, &decoder);
    let database = crate::database_path()?;
    let state_root = database
        .parent()
        .context("SQLite 数据库没有有效的状态目录")?
        .to_path_buf();
    let cache_directory = cache_root()?;
    fs::create_dir_all(&cache_directory)
        .with_context(|| format!("无法创建转写缓存目录 {}", cache_directory.display()))?;
    let relative_result = format!("cache/transcripts/{cache_key}.json");
    let result_path = state_root.join(&relative_result);
    let job_id = options
        .get("job-id")
        .cloned()
        .filter(|value| !value.trim().is_empty());
    check_cancelled(&cancel)?;
    let cache_only = options.contains_key("cache-only");
    // A kernel lock dies with the CLI, so a crashed writer cannot block a retry.
    // Keep the small lock file: deleting it could give concurrent writers different locks.
    let _lease = if cache_only {
        None
    } else {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cache_directory.join(format!("{cache_key}.lock")))?;
        lock.try_lock()
            .context("同一素材的转写任务正在运行或缓存无法锁定，请稍后重试")?;
        Some(lock)
    };
    let mut database = store()?;
    if let Some(existing) = database.get_transcript(&cache_key)?
        && let Some((cached_path, result)) =
            read_cached_result(&state_root, &existing, &model_dir, source_duration_ms)?
    {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "cached": true,
                "sourceDecodes": 0,
                "cacheKey": cache_key,
                "transcriptPath": cached_path,
                "segmentCount": result.segments.len(),
                "durationMs": result.duration_ms,
                "language": result.language,
                "modelPath": model_dir
            })
        );
        return Ok(());
    }

    if cache_only {
        println!(
            "{}",
            serde_json::json!({"ok":true,"cached":false,"cacheKey":cache_key})
        );
        return Ok(());
    }

    let mut record = TranscriptRecord {
        cache_key: cache_key.clone(),
        job_id,
        source_path: source_path.clone(),
        model_fingerprint: model_sig,
        model_path: model_dir.to_string_lossy().into_owned(),
        stream_index,
        result_path: None,
        status: TranscriptStatus::Running,
        error_message: None,
        updated_at: 0,
    };
    save_record(&mut database, &record)?;

    let mut pcm_reused = false;
    let work = (|| -> Result<TranscriptFile> {
        let mut temporary = TemporaryFiles::new(Vec::new());
        let mut reserve = |stem, ext| -> Result<PathBuf> {
            let path = unique_path(&cache_directory, stem, ext)?;
            temporary.0.push(path.clone());
            Ok(path)
        };
        let worker_result_path = reserve("smartcut-asr-result", "json")?;
        let worker = reserve("smartcut-asr-worker", "py")?;
        temporary
            .0
            .push(worker_result_path.with_extension("json.tmp"));
        fs::write(&worker, WORKER_SOURCE)?;
        check_cancelled(&cancel)?;
        let pcm_root = crate::cache::pcm_root()?;
        fs::create_dir_all(&pcm_root)?;
        let mut pcm_digest = Sha256::new();
        for field in [
            source_sig.as_bytes(),
            &stream_index.to_be_bytes(),
            decoder.as_bytes(),
            PREPROCESS_VERSION.as_bytes(),
        ] {
            hash_field(&mut pcm_digest, field);
        }
        let audio_path = pcm_root.join(format!("{:x}.wav", pcm_digest.finalize()));
        let _pcm_lease = crate::cache::lease(&audio_path)?;
        pcm_reused = valid_pcm(&audio_path)?;
        if !pcm_reused {
            let stage = unique_path(&pcm_root, "smartcut-pcm", "wav")?;
            temporary.0.push(stage.clone());
            emit_progress("preparing_audio", 0.01, "正在提取所选分析音轨");
            let stream = format!("0:{stream_index}");
            let mut ffmpeg_command = Command::new(&ffmpeg);
            ffmpeg_command
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .arg("-i")
                .arg(&source)
                .args([
                    "-map",
                    &stream,
                    "-vn",
                    "-sn",
                    "-dn",
                    "-af",
                    "aresample=16000:async=1:first_pts=0",
                    "-ac",
                    "1",
                    "-ar",
                    "16000",
                    "-c:a",
                    "pcm_s16le",
                    "-f",
                    "wav",
                ])
                .arg(&stage);
            let (status, stderr) =
                run_cancellable(&mut ffmpeg_command, &cancel, "FFmpeg 音轨预处理")?;
            if !status.success() {
                bail!(
                    "FFmpeg 提取分析音轨失败（退出码 {:?}）：{}",
                    status.code(),
                    stderr
                );
            }
            if !valid_pcm(&stage)? {
                bail!("FFmpeg 没有生成有效的 16 kHz PCM 音频");
            }
            fs::rename(&stage, &audio_path).context("无法发布 PCM 缓存")?;
        } else {
            emit_progress("preparing_audio", 0.01, "已复用缓存的分析音轨");
        }
        check_cancelled(&cancel)?;

        emit_progress("loading_model", 0.03, "正在启动本地 CPU int8 模型");
        run_python_worker(
            &python,
            &worker,
            &audio_path,
            &model_dir,
            &worker_result_path,
            &language,
            &cancel,
        )?;
        let result = validate_result(&worker_result_path, &model_dir, source_duration_ms)?;
        check_cancelled(&cancel)?;
        fs::rename(&worker_result_path, &result_path)
            .with_context(|| format!("无法发布转写缓存 {}", result_path.display()))?;
        record.result_path = Some(relative_result);
        record.status = TranscriptStatus::Completed;
        save_record(&mut database, &record)?;
        Ok(result)
    })();

    match work {
        Ok(result) => {
            let maintenance =
                crate::cache::quota().and_then(|budget| crate::cache::maintain(budget, true));
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "cached": false,
                    "pcmReused": pcm_reused,
                    "sourceDecodes": u32::from(!pcm_reused),
                    "cacheMaintenanceError": maintenance.err().map(|e| format!("{e:#}")),
                    "cacheKey": cache_key,
                    "transcriptPath": result_path,
                    "segmentCount": result.segments.len(),
                    "durationMs": result.duration_ms,
                    "language": result.language,
                    "modelPath": model_dir
                })
            );
            Ok(())
        }
        Err(error) => {
            record.status = if error.is::<TaskCancelled>() {
                TranscriptStatus::Cancelled
            } else {
                TranscriptStatus::Failed
            };
            record.error_message = Some(format!("{error:#}"));
            record.result_path = None;
            let save_error = save_record(&mut database, &record).err();
            if let Some(save_error) = save_error {
                return Err(error).context(format!("同时无法保存 ASR 终态：{save_error:#}"));
            }
            Err(error)
        }
    }
}

fn valid_pcm(path: &Path) -> Result<bool> {
    let mut f = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let length = f.metadata()?.len();
    let mut header = [0u8; 12];
    if length < 44
        || f.read_exact(&mut header).is_err()
        || &header[..4] != b"RIFF"
        || &header[8..] != b"WAVE"
        || u64::from(u32::from_le_bytes(header[4..8].try_into()?)) + 8 != length
    {
        return Ok(false);
    }
    let mut valid_format = false;
    while f.stream_position()?.saturating_add(8) <= length {
        let mut chunk = [0u8; 8];
        f.read_exact(&mut chunk)?;
        let size = u32::from_le_bytes(chunk[4..].try_into()?);
        let start = f.stream_position()?;
        if start + u64::from(size) > length {
            return Ok(false);
        }
        match &chunk[..4] {
            b"fmt " if size >= 16 => {
                let mut format = [0u8; 16];
                f.read_exact(&mut format)?;
                valid_format =
                    format[..8] == [1, 0, 1, 0, 128, 62, 0, 0] && format[14..16] == [16, 0];
            }
            b"data" => return Ok(valid_format && size >= 2 && size % 2 == 0),
            _ => {}
        }
        f.seek(SeekFrom::Start(
            start + u64::from(size) + u64::from(size % 2),
        ))?;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "smartcut-asr-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn transcript_cache_key_changes_with_audio_stream_model_and_preprocessor() {
        let base = cache_key("source", 1, "model-a", "zh", "ffmpeg 1");
        assert_eq!(base, cache_key("source", 1, "model-a", "zh", "ffmpeg 1"));
        assert_ne!(base, cache_key("source", 2, "model-a", "zh", "ffmpeg 1"));
        assert_ne!(base, cache_key("source", 1, "model-b", "zh", "ffmpeg 1"));
        assert_ne!(base, cache_key("source", 1, "model-a", "auto", "ffmpeg 1"));
        assert_ne!(base, cache_key("source", 1, "model-a", "zh", "ffmpeg 2"));
        assert_eq!(base.len(), 64);
    }

    #[test]
    fn selected_analysis_stream_must_be_an_audio_stream() {
        let media = serde_json::json!({ "audio": [{"index": 1}, {"index": 4}] });
        assert!(validate_audio_stream(&media, 4).is_ok());
        assert!(validate_audio_stream(&media, 0).is_err());
    }

    #[test]
    fn validates_worker_result_times_identity_and_word_records() {
        let directory = test_directory("result-validation");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("result.json");
        let model = directory.join("model");
        let valid = serde_json::json!({
            "schemaVersion": 1,
            "protocolVersion": 1,
            "provider": "faster-whisper",
            "providerVersion": "1.1.1",
            "modelPath": model,
            "language": "zh",
            "languageProbability": 0.98,
            "durationMs": 1500,
            "segments": [{
                "startMs": 100,
                "endMs": 900,
                "text": "测试",
                "words": [{"startMs": 120, "endMs": 800, "text": "测试", "probability": 0.9}]
            }]
        });
        fs::write(&path, serde_json::to_vec(&valid).unwrap()).unwrap();
        let result = validate_result(&path, &model, 2_000).unwrap();
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].words[0].text, "测试");

        let mut invalid = valid;
        invalid["segments"][0]["words"][0]["endMs"] = serde_json::json!(2_200);
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(validate_result(&path, &model, 2_000).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn model_fingerprint_uses_model_files_and_metadata() {
        let directory = test_directory("model-fingerprint");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("config.json"), b"model config").unwrap();
        let first = model_fingerprint(&directory).unwrap();
        fs::write(directory.join("config.json"), b"changed config").unwrap();
        let second = model_fingerprint(&directory).unwrap();
        assert_ne!(first, second);
        fs::remove_dir_all(directory).unwrap();
    }
}
