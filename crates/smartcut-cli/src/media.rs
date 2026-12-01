use crate::{PlanFile, option, store};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use smartcut_core::EditPlan;
use smartcut_store::ArtifactMetadata;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn executable_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

fn configured_tool(
    options: &BTreeMap<String, String>,
    key: &str,
    setting: &str,
) -> Option<PathBuf> {
    let supplied = options
        .get(key)
        .cloned()
        .or_else(|| store().ok()?.get_setting(setting).ok().flatten())?;
    let path = PathBuf::from(supplied);
    if path.is_dir() {
        Some(path.join(executable_name(key)))
    } else {
        Some(path)
    }
}

fn find_tool(path: Option<PathBuf>, stem: &str) -> Option<PathBuf> {
    if let Some(path) = path {
        return path.is_file().then_some(path);
    }
    let executable = executable_name(stem);
    env::split_paths(&env::var_os("PATH")?)
        .map(|directory| directory.join(&executable))
        .find(|path| path.is_file())
}

pub(crate) fn require_tool(
    options: &BTreeMap<String, String>,
    key: &str,
    setting: &str,
) -> Result<PathBuf> {
    find_tool(configured_tool(options, key, setting), key)
        .with_context(|| format!("找不到 {key}。请在设置中选择 FFmpeg 工具目录，或访问 https://ffmpeg.org/download.html 下载"))
}

pub(crate) fn version(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("-version").output().ok()?;
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .to_owned();
    (!line.is_empty()).then_some(line)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct OutputEncoderSupport {
    h264_libx264: bool,
    aac: bool,
}

impl OutputEncoderSupport {
    fn ready(self) -> bool {
        self.h264_libx264 && self.aac
    }
}

fn parse_encoder_listing(listing: &str) -> Result<OutputEncoderSupport> {
    if !listing.lines().any(|line| line.trim() == "Encoders:") {
        bail!("FFmpeg 未返回有效的编码器清单；请确认所选可执行文件是有效的 FFmpeg 构建");
    }
    let mut support = OutputEncoderSupport::default();
    for line in listing.lines() {
        let mut columns = line.split_whitespace();
        let Some(flags) = columns.next() else {
            continue;
        };
        let Some(name) = columns.next() else {
            continue;
        };
        let is_encoder_row = flags.len() == 6
            && matches!(flags.as_bytes()[0], b'V' | b'A' | b'S')
            && flags
                .bytes()
                .all(|flag| flag.is_ascii_uppercase() || flag == b'.');
        if !is_encoder_row {
            continue;
        }
        match name {
            "libx264" => support.h264_libx264 = true,
            "aac" => support.aac = true,
            _ => {}
        }
    }
    Ok(support)
}

fn output_encoder_support(path: &Path) -> Result<OutputEncoderSupport> {
    let output = Command::new(path)
        .args(["-hide_banner", "-encoders"])
        .output()
        .with_context(|| format!("无法启动 FFmpeg 编码器检查: {}", path.display()))?;
    if !output.status.success() {
        bail!(
            "无法读取 FFmpeg 编码器清单（退出码 {:?}）：{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let listing = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_encoder_listing(&listing)
}

fn ensure_output_encoders(path: &Path, require_aac: bool) -> Result<()> {
    validate_output_encoder_support(output_encoder_support(path)?, require_aac)
}

fn validate_output_encoder_support(support: OutputEncoderSupport, require_aac: bool) -> Result<()> {
    let mut missing = Vec::new();
    if !support.h264_libx264 {
        missing.push("libx264（H.264 视频编码器）");
    }
    if require_aac && !support.aac {
        missing.push("aac（AAC 音频编码器）");
    }
    if !missing.is_empty() {
        bail!(
            "当前 FFmpeg 缺少项目必需的输出编码器：{}。请安装包含上述编码器的 FFmpeg 构建版本。",
            missing.join("、")
        );
    }
    Ok(())
}

pub(crate) fn diagnostics(options: &BTreeMap<String, String>) -> Result<()> {
    let ffmpeg_configured = configured_tool(options, "ffmpeg", "ffmpeg_path");
    let ffprobe_configured = configured_tool(options, "ffprobe", "ffprobe_path");
    let ffmpeg = find_tool(ffmpeg_configured.clone(), "ffmpeg");
    let ffprobe = find_tool(ffprobe_configured.clone(), "ffprobe");
    let ffmpeg_version = ffmpeg.as_deref().and_then(version);
    let ffprobe_version = ffprobe.as_deref().and_then(version);
    let output_encoder_check = ffmpeg.as_deref().map(output_encoder_support);
    let (output_encoders, output_encoder_error) = match &output_encoder_check {
        Some(Ok(support)) => (*support, None),
        Some(Err(error)) => (OutputEncoderSupport::default(), Some(format!("{error:#}"))),
        None => (
            OutputEncoderSupport::default(),
            Some("未找到可用的 ffmpeg，无法检查编码器".to_owned()),
        ),
    };
    let (state_directory, database_path, storage_error) = match crate::database_path() {
        Ok(path) => (
            path.parent()
                .map(|directory| directory.display().to_string()),
            Some(path.display().to_string()),
            None,
        ),
        Err(error) => (None, None, Some(format!("{error:#}"))),
    };
    let (cache_directory, cache_bytes, cache_error) = match default_cache_directory() {
        Ok(directory) => {
            let (bytes, error) = cache_bytes_response(&directory);
            (Some(display_path(&directory)), bytes, error)
        }
        Err(error) => (
            None,
            None,
            Some(cache_error(
                "cache_directory_unavailable",
                format!("{error:#}"),
            )),
        ),
    };
    let asr_database = store();
    let (asr_config, asr_config_error) = match asr_database {
        Ok(database) => (
            serde_json::json!({
                "legacyEditPreferences": crate::migration::preferences_from_store(&database)?,
                "modelDirectory": database.get_setting("asr_model_directory")?.filter(|value| !value.is_empty()),
                "pythonPath": database.get_setting("asr_python_path")?.filter(|value| !value.is_empty()),
                "rankPythonPath": database.get_setting("rank_python_path")?.filter(|value| !value.is_empty()),
                "rankModelPath": database.get_setting("rank_model_path")?.filter(|value| !value.is_empty())
            }),
            None,
        ),
        Err(error) => (serde_json::json!({}), Some(format!("{error:#}"))),
    };
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "appVersion": env!("CARGO_PKG_VERSION"),
            "legacyEditPreferences": asr_config["legacyEditPreferences"],
            "capabilities": {
                "ffmpeg": { "available": ffmpeg.is_some(), "path": ffmpeg, "configuredPath": ffmpeg_configured, "version": ffmpeg_version },
                "ffprobe": { "available": ffprobe.is_some(), "path": ffprobe, "configuredPath": ffprobe_configured, "version": ffprobe_version },
                "outputEncoders": {
                    "checked": output_encoder_error.is_none(),
                    "error": output_encoder_error,
                    "h264Libx264": output_encoders.h264_libx264,
                    "aac": output_encoders.aac,
                    "ready": output_encoders.ready()
                },
                "manualEditing": true,
                "ai": {
                    "transcription": true,
                    "engine": "faster-whisper",
                    "device": "cpu",
                    "computeType": "int8",
                    "pythonWorker": true,
                    "modelDirectory": asr_config["modelDirectory"],
                    "pythonPath": asr_config["pythonPath"],
                    "rankPythonPath": asr_config["rankPythonPath"],
                    "rankModelPath": asr_config["rankModelPath"],
                    "automaticModelDownload": false,
                    "error": asr_config_error
                }
            },
            "storage": {
                "stateDirectory": state_directory,
                "databasePath": database_path,
                "cacheDirectory": cache_directory,
                "cacheBytes": cache_bytes,
                "cacheImplemented": true,
                "implementedKinds": ["thumbnail"],
                "transcriptCacheDirectory": display_path(&crate::ai::cache_root()?),
                "transcriptCacheBytes": directory_bytes(&crate::ai::cache_root()?).unwrap_or(0),
                "implementedEvidenceKinds": ["transcript"],
                "cacheError": cache_error,
                "error": storage_error
            }
        })
    );
    Ok(())
}

fn directory_bytes(directory: &Path) -> Result<u64> {
    if !directory.exists() {
        return Ok(0);
    }
    let mut total = 0_u64;
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current)
            .with_context(|| format!("无法读取缓存目录 {}", current.display()))?
        {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                total = total.saturating_add(entry.metadata()?.len());
            }
        }
    }
    Ok(total)
}

fn default_cache_directory() -> Result<PathBuf> {
    if let Some(directory) = store()?
        .get_setting("thumbnail_cache_directory")
        .context("无法读取缩略图缓存目录设置")?
        .filter(|directory| !directory.trim().is_empty())
    {
        return Ok(PathBuf::from(directory));
    }
    if let Some(base) = env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(base)
            .join("SmartCut-Rust")
            .join("cache")
            .join("thumbnails"));
    }
    Ok(env::current_dir()?
        .join("local-data")
        .join("cache")
        .join("thumbnails"))
}

fn display_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc_path) = value.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc_path}");
        }
        if let Some(drive_path) = value.strip_prefix(r"\\?\")
            && drive_path.as_bytes().get(1) == Some(&b':')
        {
            return drive_path.to_owned();
        }
    }
    value.into_owned()
}

fn cache_error(code: &str, message: String) -> serde_json::Value {
    serde_json::json!({ "code": code, "message": message })
}

fn cache_bytes_response(directory: &Path) -> (Option<u64>, Option<serde_json::Value>) {
    match fs::metadata(directory) {
        Ok(metadata) if !metadata.is_dir() => {
            return (
                None,
                Some(cache_error(
                    "cache_path_not_directory",
                    format!("缓存路径不是目录: {}", directory.display()),
                )),
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (
                Some(0),
                Some(cache_error(
                    "cache_directory_missing",
                    format!("缓存目录尚未创建: {}", directory.display()),
                )),
            );
        }
        Err(error) => {
            return (
                None,
                Some(cache_error(
                    "cache_io",
                    format!("无法读取缓存目录 {}: {error}", directory.display()),
                )),
            );
        }
        Ok(_) => {}
    }
    match cache_bytes(directory) {
        Ok(bytes) => (Some(bytes), None),
        Err(error) => (None, Some(cache_error("cache_io", format!("{error:#}")))),
    }
}

fn cache_bytes(directory: &Path) -> Result<u64> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取缓存目录 {}", directory.display()));
        }
    };
    let mut total = 0_u64;
    for entry in entries {
        let entry = entry.with_context(|| format!("无法读取缓存目录 {}", directory.display()))?;
        if !entry.file_type()?.is_file() || !is_cache_jpeg_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        if !is_stable_jpeg(&path).with_context(|| format!("无法校验缓存文件 {}", path.display()))?
        {
            continue;
        }
        total = total.saturating_add(entry.metadata()?.len());
    }
    Ok(total)
}

fn is_cache_jpeg_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(key) = name
        .strip_suffix(".jpg")
        .or_else(|| name.strip_suffix(".JPG"))
    else {
        return false;
    };
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_stable_jpeg(path: &Path) -> Result<bool> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取缓存文件 {}", path.display()));
        }
    };
    if file.metadata()?.len() < 4 {
        return Ok(false);
    }
    let mut signature = [0_u8; 2];
    file.read_exact(&mut signature)?;
    if signature != [0xff, 0xd8] {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-2))?;
    file.read_exact(&mut signature)?;
    Ok(signature == [0xff, 0xd9])
}

fn hash_thumbnail_key(
    canonical_path: &str,
    source_bytes: u64,
    modified_ns: &str,
    time_ms: u64,
    width: u32,
    height: u32,
    ffmpeg_version: &str,
) -> String {
    let mut digest = Sha256::new();
    for field in [
        canonical_path.as_bytes().to_vec(),
        source_bytes.to_string().into_bytes(),
        modified_ns.as_bytes().to_vec(),
        time_ms.to_string().into_bytes(),
        width.to_string().into_bytes(),
        height.to_string().into_bytes(),
        ffmpeg_version.as_bytes().to_vec(),
    ] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field);
    }
    format!("{:x}", digest.finalize())
}

fn thumbnail_cache_key(
    source: &Path,
    time_ms: u64,
    width: u32,
    height: u32,
    ffmpeg_version: &str,
) -> Result<String> {
    let canonical =
        fs::canonicalize(source).with_context(|| format!("无法定位素材 {}", source.display()))?;
    let metadata = fs::metadata(&canonical)
        .with_context(|| format!("无法读取素材信息 {}", canonical.display()))?;
    let modified = metadata
        .modified()
        .with_context(|| format!("无法读取素材修改时间 {}", canonical.display()))?;
    let modified_ns = match modified.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos().to_string(),
        Err(error) => format!("-{}", error.duration().as_nanos()),
    };
    Ok(hash_thumbnail_key(
        &canonical.to_string_lossy(),
        metadata.len(),
        &modified_ns,
        time_ms,
        width,
        height,
        ffmpeg_version,
    ))
}

fn thumbnail_temp_path(directory: &Path, key: &str) -> Result<PathBuf> {
    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = directory.join(format!(
        ".{key}.smartcut-{}-{nonce}-{sequence}.tmp.jpg",
        std::process::id()
    ));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("无法创建缩略图临时文件 {}", path.display()))?;
    Ok(path)
}

fn audio_preview_temp_path() -> Result<PathBuf> {
    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let directory = env::temp_dir().join("SmartCut-Rust").join("audio-preview");
    fs::create_dir_all(&directory)
        .with_context(|| format!("无法创建音轨试听临时目录 {}", directory.display()))?;
    remove_stale_audio_previews(&directory)?;

    for _ in 0..8 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "smartcut-audio-preview-{}-{nonce}-{sequence}.wav",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法创建音轨试听文件 {}", path.display()));
            }
        }
    }
    bail!("无法生成唯一的音轨试听临时文件名")
}

fn remove_stale_audio_previews(directory: &Path) -> Result<()> {
    let expiration = SystemTime::now()
        .checked_sub(Duration::from_secs(24 * 60 * 60))
        .unwrap_or(UNIX_EPOCH);
    for entry in fs::read_dir(directory)
        .with_context(|| format!("无法读取音轨试听目录 {}", directory.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        if !file_type.is_file()
            || !name
                .to_string_lossy()
                .starts_with("smartcut-audio-preview-")
            || entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "wav")
        {
            continue;
        }
        if entry
            .metadata()?
            .modified()
            .is_ok_and(|modified| modified < expiration)
        {
            fs::remove_file(entry.path())
                .with_context(|| format!("无法清理过期音轨试听文件 {}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn is_pcm_wav(path: &Path) -> Result<bool> {
    let metadata = fs::metadata(path)?;
    if !(44..=1_000_000).contains(&metadata.len()) {
        return Ok(false);
    }
    let mut header = [0_u8; 12];
    let mut file = fs::File::open(path)?;
    file.read_exact(&mut header)?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Ok(false);
    }
    let mut format = [0_u8; 24];
    file.read_exact(&mut format)?;
    Ok(u16::from_le_bytes([format[8], format[9]]) == 1
        && u16::from_le_bytes([format[10], format[11]]) == 2
        && u32::from_le_bytes([format[12], format[13], format[14], format[15]]) == 48_000
        && u16::from_le_bytes([format[22], format[23]]) == 16)
}

fn bounded_preview_duration_ms(
    start_ms: u64,
    requested_ms: u64,
    source_duration: f64,
) -> Result<u64> {
    if !(1..=5_000).contains(&requested_ms) {
        bail!("参数 --duration-ms 范围必须是 1 至 5000 毫秒");
    }
    let start_seconds = start_ms as f64 / 1_000.0;
    if !source_duration.is_finite() || start_seconds >= source_duration {
        bail!("试听起点超出素材时长");
    }
    let available_ms = ((source_duration - start_seconds) * 1_000.0).floor() as u64;
    let duration_ms = requested_ms.min(available_ms);
    if duration_ms == 0 {
        bail!("试听起点之后没有可播放的音频");
    }
    Ok(duration_ms)
}

pub(crate) fn audio_preview_command(options: &BTreeMap<String, String>) -> Result<()> {
    let input = PathBuf::from(option(options, "input")?);
    let stream_index = option(options, "stream-index")?
        .parse::<u32>()
        .context("参数 --stream-index 必须是非负整数")?;
    let start_ms = option(options, "start-ms")?
        .parse::<u64>()
        .context("参数 --start-ms 必须是非负整数毫秒")?;
    let requested_ms = options
        .get("duration-ms")
        .map(|value| {
            value
                .parse::<u64>()
                .context("参数 --duration-ms 必须是整数毫秒")
        })
        .transpose()?
        .unwrap_or(5_000);
    if !(1..=5_000).contains(&requested_ms) {
        bail!("参数 --duration-ms 范围必须是 1 至 5000 毫秒");
    }

    let source = fs::canonicalize(&input)
        .with_context(|| format!("素材不存在或无法定位: {}", input.display()))?;
    let ffmpeg = require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffprobe = require_tool(options, "ffprobe", "ffprobe_path")?;
    let (source_media, source_duration) = probe_file(&source, &ffprobe)?;
    resolve_audio_ordinals(&source_media, Some(&[stream_index]))?;
    let duration_ms = bounded_preview_duration_ms(start_ms, requested_ms, source_duration)?;
    let output_path = audio_preview_temp_path()?;
    let mut temporary_files = TemporaryFiles::new(vec![output_path.clone()]);

    let seek = format!("{:.3}", start_ms as f64 / 1_000.0);
    let duration = format!("{:.3}", duration_ms as f64 / 1_000.0);
    let stream = format!("0:{stream_index}");
    let mut command = Command::new(&ffmpeg);
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-ss",
            &seek,
            "-i",
        ])
        .arg(&source)
        .args(["-map", &stream, "-vn", "-sn", "-dn", "-t", &duration])
        .args([
            "-af",
            &format!("aresample=48000:async=1:first_pts=0,apad=whole_dur={duration_ms}ms"),
        ])
        .args(["-ac", "2", "-ar", "48000", "-c:a", "pcm_s16le", "-f", "wav"])
        .arg(&output_path);

    let cancel = cancellation_receiver();
    let (status, stderr_tail) = run_quiet_media_process(&mut command, &cancel, &ffmpeg)?;
    if !status.success() {
        bail!(
            "FFmpeg 生成音轨试听失败（退出码 {:?}）：{}",
            status.code(),
            stderr_tail
        );
    }
    if !is_pcm_wav(&output_path)? {
        bail!("FFmpeg 没有生成有效的试听 WAV 文件");
    }
    temporary_files.preserve();
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "preview": {
                "path": output_path,
                "streamIndex": stream_index,
                "startMs": start_ms,
                "durationMs": duration_ms
            }
        })
    );
    Ok(())
}

pub(crate) fn run_quiet_media_process(
    command: &mut Command,
    cancel: &Receiver<()>,
    ffmpeg: &Path,
) -> Result<(ExitStatus, String)> {
    check_cancelled(cancel)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("无法启动 FFmpeg: {}", ffmpeg.display()))?;
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("无法读取 FFmpeg 诊断流");
    };
    let stderr_thread = std::thread::spawn(move || read_stderr_tail(stderr));

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr_tail = stderr_thread
                    .join()
                    .unwrap_or_else(|_| "无法读取 FFmpeg 诊断信息".to_owned());
                return Ok((status, stderr_tail));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(error).context("检查 FFmpeg 进程状态失败");
            }
        }

        match cancel.recv_timeout(Duration::from_millis(50)) {
            Ok(()) => {
                let _ = child.kill();
                let wait_result = child.wait();
                let _ = stderr_thread.join();
                wait_result.context("取消后等待 FFmpeg 退出失败")?;
                return Err(ExportCancelled.into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(50))
            }
        }
    }
}

fn create_thumbnail(
    options: &BTreeMap<String, String>,
    input: &Path,
    time_ms: u64,
    width: u32,
    height: u32,
) -> Result<(PathBuf, bool, u64, PathBuf)> {
    let source = fs::canonicalize(input)
        .with_context(|| format!("素材不存在或无法定位: {}", input.display()))?;
    if !source.is_file() {
        bail!("素材不是文件: {}", source.display());
    }
    let ffmpeg = require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffmpeg_version = version(&ffmpeg).context("无法读取 FFmpeg 版本")?;
    let key = thumbnail_cache_key(&source, time_ms, width, height, &ffmpeg_version)?;
    let directory = default_cache_directory()?;
    fs::create_dir_all(&directory)
        .with_context(|| format!("无法创建缩略图缓存目录 {}", directory.display()))?;
    let destination = directory.join(format!("{key}.jpg"));
    if is_stable_jpeg(&destination)? {
        let size = fs::metadata(&destination)?.len();
        return Ok((destination, true, size, directory));
    }
    if destination.exists() {
        fs::remove_file(&destination)
            .with_context(|| format!("无法移除无效缩略图缓存 {}", destination.display()))?;
    }

    let temporary = thumbnail_temp_path(&directory, &key)?;
    let _temporary_files = TemporaryFiles::new(vec![temporary.clone()]);
    let timestamp = format!("{}.{:03}", time_ms / 1_000, time_ms % 1_000);
    let filter = format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black"
    );
    let mut command = Command::new(&ffmpeg);
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-ss",
            &timestamp,
            "-i",
        ])
        .arg(&source)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-an",
            "-sn",
            "-dn",
            "-vf",
        ])
        .arg(filter)
        .args(["-q:v", "4", "-f", "image2"])
        .arg(&temporary);
    let cancel = cancellation_receiver();
    let (status, stderr_tail) = run_quiet_media_process(&mut command, &cancel, &ffmpeg)?;
    if !status.success() {
        bail!(
            "FFmpeg 生成缩略图失败（退出码 {:?}）：{}",
            status.code(),
            stderr_tail
        );
    }
    if !is_stable_jpeg(&temporary)? {
        bail!("FFmpeg 没有生成有效 JPEG 缩略图");
    }
    if let Err(error) = fs::rename(&temporary, &destination) {
        if is_stable_jpeg(&destination).unwrap_or(false) {
            let _ = fs::remove_file(&temporary);
            let size = fs::metadata(&destination)?.len();
            return Ok((destination, true, size, directory));
        }
        return Err(error)
            .with_context(|| format!("无法发布缩略图缓存文件 {}", destination.display()));
    }
    let size = fs::metadata(&destination)?.len();
    Ok((destination, false, size, directory))
}

pub(crate) fn thumbnail_command(options: &BTreeMap<String, String>) -> Result<()> {
    let input = PathBuf::from(option(options, "input")?);
    let time_ms = option(options, "time-ms")?
        .parse::<u64>()
        .context("参数 --time-ms 必须是非负整数毫秒")?;
    let width = thumbnail_dimension(options, "width", 320)?;
    let height = thumbnail_dimension(options, "height", 180)?;
    let (path, cache_hit, size_bytes, directory) =
        create_thumbnail(options, &input, time_ms, width, height)?;
    let (cache_bytes, cache_error) = cache_bytes_response(&directory);
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "thumbnail": {
                "path": path,
                "cacheHit": cache_hit,
                "sizeBytes": size_bytes
            },
            "cacheDirectory": display_path(&directory),
            "cacheBytes": cache_bytes,
            "cacheError": cache_error
        })
    );
    Ok(())
}

fn clear_thumbnail_cache(directory: &Path) -> Result<(u64, u64)> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取缓存目录 {}", directory.display()));
        }
    };
    let mut deleted_files = 0_u64;
    let mut freed_bytes = 0_u64;
    for entry in entries {
        let entry = entry.with_context(|| format!("无法读取缓存目录 {}", directory.display()))?;
        if !entry.file_type()?.is_file() || !is_cache_jpeg_name(&entry.file_name()) {
            continue;
        }
        let size = entry.metadata()?.len();
        let path = entry.path();
        fs::remove_file(&path).with_context(|| format!("无法删除缩略图缓存 {}", path.display()))?;
        deleted_files = deleted_files.saturating_add(1);
        freed_bytes = freed_bytes.saturating_add(size);
    }
    Ok((deleted_files, freed_bytes))
}

pub(crate) fn clear_thumbnails_command() -> Result<()> {
    let directory = default_cache_directory()?;
    let (deleted_files, freed_bytes) = clear_thumbnail_cache(&directory)?;
    let (cache_bytes, cache_error) = cache_bytes_response(&directory);
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "cacheDirectory": display_path(&directory),
            "deletedFiles": deleted_files,
            "freedBytes": freed_bytes,
            "cacheBytes": cache_bytes,
            "cacheError": cache_error
        })
    );
    Ok(())
}

fn thumbnail_dimension(options: &BTreeMap<String, String>, key: &str, default: u32) -> Result<u32> {
    let Some(value) = options.get(key) else {
        return Ok(default);
    };
    let dimension = value
        .parse::<u32>()
        .with_context(|| format!("参数 --{key} 必须是偶数像素，范围为 2 至 4096"))?;
    if !(2..=4096).contains(&dimension) || dimension % 2 != 0 {
        bail!("参数 --{key} 必须是偶数像素，范围为 2 至 4096");
    }
    Ok(dimension)
}

#[derive(Deserialize)]
struct ProbeResponse {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    format: ProbeFormat,
}

#[derive(Default, Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
    format_name: Option<String>,
}

#[derive(Deserialize)]
struct ProbeStream {
    index: u32,
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    channels: Option<u32>,
    sample_rate: Option<String>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    nb_frames: Option<String>,
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

pub(crate) fn probe_file(path: &Path, ffprobe: &Path) -> Result<(serde_json::Value, f64)> {
    if !path.is_file() {
        bail!("素材不存在或不是文件: {}", path.display());
    }
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("无法启动 ffprobe: {}", ffprobe.display()))?;
    if !output.status.success() {
        bail!(
            "ffprobe 无法读取素材: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let parsed: ProbeResponse =
        serde_json::from_slice(&output.stdout).context("ffprobe 返回了无效 JSON")?;
    let duration = parsed
        .format
        .duration
        .as_deref()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .context("素材缺少有效时长")?;
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let mut streams = Vec::new();
    for stream in parsed.streams {
        streams.push(serde_json::json!({
            "index": stream.index,
            "codecType": stream.codec_type
        }));
        match stream.codec_type.as_deref() {
            Some("video") => video.push(serde_json::json!({
                "index": stream.index, "codec": stream.codec_name, "width": stream.width,
                "height": stream.height, "title": stream.tags.get("title"),
                "avgFrameRate": stream.avg_frame_rate.as_deref().and_then(parse_rate),
                "rFrameRate": stream.r_frame_rate.as_deref().and_then(parse_rate),
                "frameCount": stream.nb_frames.as_deref().and_then(|value| value.parse::<u64>().ok())
            })),
            Some("audio") => audio.push(serde_json::json!({
                "index": stream.index, "codec": stream.codec_name, "channels": stream.channels,
                "sampleRate": stream.sample_rate.and_then(|value| value.parse::<u32>().ok()),
                "title": stream.tags.get("title")
            })),
            _ => {}
        }
    }
    if video.is_empty() {
        bail!("素材中没有可剪辑的视频轨道");
    }
    Ok((
        serde_json::json!({
            "path": path,
            "durationSeconds": duration,
            "format": parsed.format.format_name,
            "streams": streams,
            "video": video,
            "audio": audio
        }),
        duration,
    ))
}

pub(crate) fn probe_command(options: &BTreeMap<String, String>) -> Result<()> {
    let input = PathBuf::from(crate::option(options, "input")?);
    let ffprobe = require_tool(options, "ffprobe", "ffprobe_path")?;
    let (media, _) = probe_file(&input, &ffprobe)?;
    println!("{}", serde_json::json!({ "ok": true, "media": media }));
    Ok(())
}

pub(crate) fn export(
    options: &BTreeMap<String, String>,
    parse: fn(&Path) -> Result<(PlanFile, EditPlan)>,
    open_store: fn() -> Result<smartcut_store::Store>,
) -> Result<()> {
    let plan_path = PathBuf::from(crate::option(options, "plan")?);
    let (request, plan) = parse(&plan_path)?;
    export_parsed(options, request, plan, open_store, &cancellation_receiver())
}

pub(crate) fn export_parsed(
    options: &BTreeMap<String, String>,
    request: PlanFile,
    mut plan: EditPlan,
    open_store: fn() -> Result<smartcut_store::Store>,
    cancel_receiver: &Receiver<()>,
) -> Result<()> {
    if plan.job_id.is_empty() {
        plan.job_id = format!(
            "job-{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
            std::process::id()
        );
    }
    let source = PathBuf::from(&plan.source_path);
    let output_path = request
        .output_path
        .clone()
        .context("剪辑计划缺少 outputPath")?;
    let srt_path = request.srt_path.clone().context("剪辑计划缺少 srtPath")?;
    let _guard = crate::recover::lock_job(&plan.job_id)?;
    let mut database = open_store()?;
    anyhow::ensure!(
        database.pending_publication(&plan.job_id)?.is_none(),
        "这项导出有待补登的文件，请先在最近任务中核对"
    );
    validate_destinations(&source, &output_path, &srt_path, &plan)?;
    plan = database
        .save_revision(
            &plan,
            options
                .get("expected-revision")
                .map(|v| v.parse::<u64>())
                .transpose()?,
        )
        .context("无法保存导出任务")?;
    database
        .set_job_status(&plan.job_id, plan.revision, "running")
        .context("无法标记任务为运行中")?;
    let result = export_inner(
        options,
        plan.clone(),
        source,
        output_path,
        srt_path,
        &mut database,
        cancel_receiver,
    );
    if let Err(error) = &result {
        let status = if error.downcast_ref::<ExportCancelled>().is_some() {
            "cancelled"
        } else {
            "failed"
        };
        if let Err(status_error) = database.set_job_status(&plan.job_id, plan.revision, status) {
            return Err(anyhow::anyhow!(
                "{error:#}; 同时无法更新任务状态：{status_error}"
            ));
        }
    }
    result
}

fn export_inner(
    options: &BTreeMap<String, String>,
    plan: EditPlan,
    source: PathBuf,
    output_path: PathBuf,
    srt_path: PathBuf,
    database: &mut smartcut_store::Store,
    cancel: &Receiver<()>,
) -> Result<()> {
    let ffmpeg = require_tool(options, "ffmpeg", "ffmpeg_path")?;
    let ffprobe = require_tool(options, "ffprobe", "ffprobe_path")?;
    check_cancelled(cancel)?;
    let (source_media, source_duration) = probe_file(&source, &ffprobe)?;
    if let Some(stream_index) = plan.analysis_audio_stream_index {
        resolve_audio_ordinals(&source_media, Some(&[stream_index]))?;
    }
    let source_tolerance = frame_tolerance(&source_media, 1);
    let planned_source_duration = plan.time_base.ticks_to_seconds(plan.source_duration_ticks);
    if (source_duration - planned_source_duration).abs() > source_tolerance {
        bail!(
            "素材时长与剪辑计划不一致：计划 {planned_source_duration:.3} 秒，实际 {source_duration:.3} 秒（容差 {source_tolerance:.3} 秒）"
        );
    }
    if let Some(last_range) = plan.keep.last() {
        let kept_end = plan.time_base.ticks_to_seconds(last_range.end);
        if kept_end > source_duration + source_tolerance {
            bail!("保留区间结束位置 {kept_end:.3} 秒超出素材时长 {source_duration:.3} 秒");
        }
    }
    let audio_ordinals =
        resolve_audio_ordinals(&source_media, plan.output_audio_stream_indices.as_deref())?;
    let audio_count = audio_ordinals.len();
    check_cancelled(cancel)?;
    ensure_output_encoders(&ffmpeg, audio_count > 0)?;
    let requested_duration = plan.time_base.ticks_to_seconds(plan.total_output_ticks());
    let temp_video = temp_path(&output_path)?;
    let temp_srt = temp_path(&srt_path)?;
    let graph_path = temp_video.with_extension("ffgraph");
    let mut temporary_files = TemporaryFiles::new(vec![temp_video.clone(), temp_srt.clone()]);
    let _graph_cleanup = TemporaryFiles::new(vec![graph_path.clone()]);
    ensure_parent(&output_path)?;
    ensure_parent(&srt_path)?;
    let timeline = plan.caption_timeline();
    let subtitle_data = timeline.srt(plan.time_base);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_srt)
        .and_then(|mut file| std::io::Write::write_all(&mut file, subtitle_data.as_bytes()))
        .with_context(|| format!("无法写入字幕临时文件 {}", temp_srt.display()))?;
    println!(
        "{}",
        serde_json::json!({"event":"progress","stage":"prepare","percent":0,"message":"正在准备导出"})
    );
    let continuous_track = plan
        .continuous_audio
        .map(|clock| -> Result<_> {
            let source_ordinal =
                resolve_audio_ordinals(&source_media, Some(&[clock.stream_index]))?[0];
            let track = audio_ordinals
                .iter()
                .position(|ordinal| *ordinal == source_ordinal)
                .context("连续背景轨未包含在交付音轨中")?;
            Ok((track, clock.source_start_ms))
        })
        .transpose()?;
    let filter = build_filter(&plan, &audio_ordinals, continuous_track)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&graph_path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, filter.as_bytes()))
        .context("无法写入导出滤镜文件")?;
    let mut command = Command::new(&ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(&source)
        .args(["-filter_complex_threads", "1", "-filter_complex_script"])
        .arg(&graph_path)
        .args(["-map", "[vout]"]);
    for output_index in 0..audio_count {
        command.args(["-map", &format!("[aout{output_index}]")]);
    }
    command
        .args([
            "-c:v",
            "libx264",
            "-fps_mode",
            "vfr",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
            "-progress",
            "pipe:1",
            "-nostats",
            "-n",
        ])
        .arg(&temp_video)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("无法启动 FFmpeg: {}", ffmpeg.display()))?;
    let stdout = child.stdout.take().context("无法读取 FFmpeg 进度流")?;
    let stderr = child.stderr.take().context("无法读取 FFmpeg 诊断流")?;
    let stderr_thread = std::thread::spawn(move || read_stderr_tail(stderr));
    let progress_thread = std::thread::spawn(move || read_progress(stdout, requested_duration));
    // Progress pipes can remain silent while FFmpeg seeks, opens a codec or drains a long GOP.
    let status = loop {
        if let Err(error) = check_cancelled(cancel) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_thread.join();
            let _ = progress_thread.join();
            return Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                let _ = progress_thread.join();
                return Err(error).context("等待 FFmpeg 完成失败");
            }
        }
    };
    let stderr_tail = stderr_thread
        .join()
        .unwrap_or_else(|_| "无法读取 FFmpeg 诊断信息".to_owned());
    if !status.success() {
        bail!(
            "FFmpeg 导出失败（退出码 {:?}）：{}",
            status.code(),
            stderr_tail
        );
    }
    progress_thread
        .join()
        .map_err(|_| anyhow::anyhow!("无法读取 FFmpeg 进度信息"))??;
    if !temp_video.is_file() || fs::metadata(&temp_video)?.len() == 0 {
        bail!("FFmpeg 没有生成有效视频文件");
    }
    println!(
        "{}",
        serde_json::json!({"event":"progress","stage":"verify","percent":92,"message":"正在复核音视频流"})
    );
    check_cancelled(cancel)?;
    let (output_media, output_duration) =
        probe_file(&temp_video, &ffprobe).context("导出视频复核失败")?;
    let output_audio = output_media["audio"].as_array().map_or(0, Vec::len);
    if output_audio != audio_count {
        bail!("导出音轨复核失败：选中 {audio_count} 条，输出 {output_audio} 条");
    }
    validate_audio_layout(&source_media, &output_media, &audio_ordinals)?;
    let cfr_expectation = expected_cfr_frames(&plan, &source_media);
    let expected_duration = cfr_expectation
        .map(|(_, duration)| duration)
        .unwrap_or(requested_duration);
    let tolerance_frames = if cfr_expectation.is_some() {
        2
    } else {
        u32::try_from(plan.keep.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1)
    };
    let output_tolerance = frame_tolerance(&output_media, tolerance_frames).max(0.05);
    if let Some((expected_frames, _)) = cfr_expectation
        && let Some(actual_frames) = output_media["video"]
            .as_array()
            .and_then(|tracks| tracks.first())
            .and_then(|track| track.get("frameCount"))
            .and_then(serde_json::Value::as_u64)
        && actual_frames != expected_frames
    {
        bail!("导出帧数复核失败：预期 {expected_frames} 帧，实际 {actual_frames} 帧");
    }
    if (output_duration - expected_duration).abs() > output_tolerance {
        bail!(
            "导出时长复核失败：计划 {expected_duration:.3} 秒，实际 {output_duration:.3} 秒（容差 {output_tolerance:.3} 秒）"
        );
    }
    let mut warnings = Vec::new();
    for index in &timeline.needs_review {
        let cue = &plan.subtitles[*index];
        warnings.push(serde_json::json!({"code":"subtitle_crosses_cut","cueIndex":index + 1,"startSeconds":plan.time_base.ticks_to_seconds(cue.start),"endSeconds":plan.time_base.ticks_to_seconds(cue.end),"message":"剪点经过词内，或原句与词时间无法对应。这条字幕已省略，请复听并调整。"}));
    }
    if !timeline.outside.is_empty() {
        warnings.push(serde_json::json!({"code":"subtitle_outside_kept_ranges","count":timeline.outside.len(),"message":"部分字幕的文字完全位于删除区间，已从 SRT 省略。"}));
    }
    check_cancelled(cancel)?;
    println!(
        "{}",
        serde_json::json!({"event":"progress","stage":"verify","percent":93,"message":"正在计算产物校验值"})
    );
    let video_path = std::path::absolute(&output_path)?
        .to_string_lossy()
        .into_owned();
    let subtitle_path = std::path::absolute(&srt_path)?
        .to_string_lossy()
        .into_owned();
    let video_size = fs::metadata(&temp_video)?.len();
    let subtitle_size = fs::metadata(&temp_srt)?.len();
    let video_hash = sha256_file(&temp_video, cancel, 93, 97)?;
    let subtitle_hash = sha256_file(&temp_srt, cancel, 97, 99)?;
    check_cancelled(cancel)?;
    println!(
        "{}",
        serde_json::json!({"event":"progress","stage":"publish","percent":99,"message":"正在发布 MP4 与 SRT"})
    );
    let status = if warnings.is_empty() {
        "completed"
    } else {
        "completed_with_warnings"
    };
    let metadata = [
        ArtifactMetadata {
            kind: "video".into(),
            path: video_path,
            size_bytes: video_size,
            sha256: Some(video_hash),
            verified: true,
        },
        ArtifactMetadata {
            kind: "subtitle".into(),
            path: subtitle_path,
            size_bytes: subtitle_size,
            sha256: Some(subtitle_hash),
            verified: true,
        },
    ];
    database.prepare_publication(
        &plan.job_id,
        &smartcut_store::publication::Publication {
            revision: plan.revision,
            staged: [
                std::path::absolute(&temp_video)?,
                std::path::absolute(&temp_srt)?,
            ],
            outputs: metadata.clone(),
            status: status.to_string(),
        },
    )?;
    temporary_files.preserve();
    crate::recover::publish(&temp_video, &output_path)?;
    crate::recover::publish(&temp_srt, &srt_path)?;
    database
        .complete_export(&plan, metadata, status)
        .context("请从最近任务核对已发布的文件并补登")?;
    println!(
        "{}",
        serde_json::json!({
            "ok":true,"jobId":plan.job_id,"outputPath":output_path,"srtPath":srt_path,
            "durationSeconds":output_duration,"videoStreams":output_media["video"],
            "audioStreams":output_media["audio"],"validated":true,"status":status,"warnings":warnings
        })
    );
    Ok(())
}

fn resolve_audio_ordinals(
    source_media: &serde_json::Value,
    requested_indices: Option<&[u32]>,
) -> Result<Vec<usize>> {
    let audio_tracks = source_media["audio"]
        .as_array()
        .context("无法读取源音轨清单")?;
    let Some(requested_indices) = requested_indices else {
        return Ok((0..audio_tracks.len()).collect());
    };

    let mut seen = BTreeSet::new();
    let mut ordinals = Vec::with_capacity(requested_indices.len());
    for stream_index in requested_indices {
        if !seen.insert(*stream_index) {
            bail!("剪辑计划重复选择音频流索引 {stream_index}");
        }
        if let Some(ordinal) = audio_tracks
            .iter()
            .position(|track| track["index"].as_u64() == Some(u64::from(*stream_index)))
        {
            ordinals.push(ordinal);
            continue;
        }
        if let Some(stream) = source_media["streams"].as_array().and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream["index"].as_u64() == Some(u64::from(*stream_index)))
        }) {
            let codec_type = stream["codecType"].as_str().unwrap_or("unknown");
            bail!("剪辑计划选择的流索引 {stream_index} 是 {codec_type} 流，不是音频流");
        }
        bail!("剪辑计划选择的音频流索引 {stream_index} 在素材中不存在");
    }
    Ok(ordinals)
}

fn validate_audio_layout(
    source: &serde_json::Value,
    output: &serde_json::Value,
    selected_audio_ordinals: &[usize],
) -> Result<()> {
    let source_tracks = source["audio"].as_array().context("无法读取源音轨清单")?;
    let output_tracks = output["audio"].as_array().context("无法读取输出音轨清单")?;
    if output_tracks.len() != selected_audio_ordinals.len() {
        bail!(
            "导出音轨复核失败：选中 {} 条，输出 {} 条",
            selected_audio_ordinals.len(),
            output_tracks.len()
        );
    }
    for (index, (source_ordinal, output_track)) in selected_audio_ordinals
        .iter()
        .zip(output_tracks)
        .enumerate()
    {
        let source_track = source_tracks
            .get(*source_ordinal)
            .context("剪辑计划引用了不存在的源音轨")?;
        for property in ["channels", "sampleRate"] {
            if let (Some(expected), Some(actual)) =
                (source_track.get(property), output_track.get(property))
                && expected != actual
            {
                bail!(
                    "第 {} 条音轨的 {property} 与源轨不一致：源 {expected}，输出 {actual}",
                    index + 1
                );
            }
        }
    }
    Ok(())
}

fn parse_rate(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator = numerator.parse::<f64>().ok()?;
    let denominator = denominator.parse::<f64>().ok()?;
    let rate = numerator / denominator;
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

fn frame_tolerance(media: &serde_json::Value, frames: u32) -> f64 {
    let rate = media["video"]
        .as_array()
        .and_then(|tracks| tracks.first())
        .and_then(|track| track.get("avgFrameRate"))
        .and_then(serde_json::Value::as_f64)
        .filter(|rate| *rate > 0.0)
        .unwrap_or(25.0);
    f64::from(frames) / rate
}

fn expected_cfr_frames(plan: &EditPlan, media: &serde_json::Value) -> Option<(u64, f64)> {
    let video = media["video"].as_array()?.first()?;
    let average_rate = video.get("avgFrameRate")?.as_f64()?;
    let nominal_rate = video.get("rFrameRate")?.as_f64()?;
    if average_rate <= 0.0 || (average_rate - nominal_rate).abs() > 0.001 {
        return None;
    }
    let frame_count = plan.keep.iter().fold(0_u64, |total, range| {
        let start = plan.time_base.ticks_to_seconds(range.start) * average_rate;
        let end = plan.time_base.ticks_to_seconds(range.end) * average_rate;
        let first = (start - 1e-7).ceil().max(0.0);
        let last = (end - 1e-7).ceil().max(first);
        total.saturating_add((last - first) as u64)
    });
    Some((frame_count, frame_count as f64 / average_rate))
}

#[derive(Debug)]
struct ExportCancelled;

impl std::fmt::Display for ExportCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("任务已取消")
    }
}

impl std::error::Error for ExportCancelled {}

pub(crate) fn cancellation_receiver() -> Receiver<()> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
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
        Err(ExportCancelled.into())
    } else {
        Ok(())
    }
}

struct TemporaryFiles(Vec<PathBuf>);

impl TemporaryFiles {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }

    fn preserve(&mut self) {
        self.0.clear();
    }
}

impl Drop for TemporaryFiles {
    fn drop(&mut self) {
        let paths = self.0.iter().map(PathBuf::as_path).collect::<Vec<_>>();
        cleanup(&paths);
    }
}

fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|value| !value.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建输出目录 {}", parent.display()))?;
    }
    Ok(())
}

fn validate_destinations(source: &Path, output: &Path, srt: &Path, plan: &EditPlan) -> Result<()> {
    if plan.keep.is_empty() {
        bail!("剪辑计划至少需要一个保留区间");
    }
    let source_abs =
        fs::canonicalize(source).with_context(|| format!("无法定位素材 {}", source.display()))?;
    for destination in [output, srt] {
        if destination.exists() {
            bail!(
                "输出文件已存在，为避免覆盖请另选路径: {}",
                destination.display()
            );
        }
        if let Some(parent) = destination.parent().filter(|p| p.exists()) {
            let target =
                fs::canonicalize(parent)?.join(destination.file_name().unwrap_or_default());
            if target == source_abs {
                bail!("输出路径指向源素材，已阻止覆盖原文件");
            }
        }
    }
    if output == srt {
        bail!("视频和字幕输出路径不能相同");
    }
    Ok(())
}

fn temp_path(destination: &Path) -> Result<PathBuf> {
    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let stem = destination
        .file_stem()
        .context("输出文件名无效")?
        .to_string_lossy();
    let ext = destination
        .extension()
        .unwrap_or_default()
        .to_string_lossy();
    let ext = if ext.is_empty() { "mp4" } else { ext.as_ref() };
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{stem}.smartcut-{}-{nonce}-{sequence}.part.{ext}",
        std::process::id()
    )))
}

fn build_filter(
    plan: &EditPlan,
    audio_ordinals: &[usize],
    continuous: Option<(usize, u64)>,
) -> Result<String> {
    let count = plan.keep.len();
    if count == 0 {
        bail!("剪辑计划至少需要一个保留区间");
    }
    let seconds = |ticks: i64| format!("{:.6}", plan.time_base.ticks_to_seconds(ticks));
    let mut graph = Vec::new();
    // Put each audio track on the common source clock before trimming. Removing its
    // own STARTPTS first would move a deliberately delayed microphone to time zero.
    let mut cut_tracks = Vec::new();
    for (track, source_ordinal) in audio_ordinals.iter().enumerate() {
        if let Some((continuous_track, start_ms)) = continuous
            && track == continuous_track
        {
            // first_pts fills a delayed source stream before taking a window from the common clock.
            // The finite trim after apad also covers a clock extending beyond the source.
            graph.push(format!("[0:a:{source_ordinal}]aresample=async=1:first_pts=0,apad,atrim=start={:.3}:duration={},asetpts=PTS-STARTPTS[aout{track}]",
                start_ms as f64 / 1000.0, seconds(plan.total_output_ticks())));
            continue;
        }
        cut_tracks.push(track);
        graph.push(format!(
            "[0:a:{source_ordinal}]aresample=async=1:first_pts=0,apad=whole_dur={}[aligned{track}]",
            seconds(plan.source_duration_ticks)
        ));
    }
    if count == 1 {
        let range = &plan.keep[0];
        graph.push(format!(
            "[0:v:0]trim=start={}:end={},setpts=PTS-STARTPTS[vout]",
            seconds(range.start),
            seconds(range.end)
        ));
        for &track in &cut_tracks {
            graph.push(format!(
                "[aligned{track}]atrim=start={}:end={},asetpts=PTS-STARTPTS[aout{track}]",
                seconds(range.start),
                seconds(range.end)
            ));
        }
        return Ok(graph.join(";"));
    }
    let mut branches = FilterBranches {
        plan,
        graph: &mut graph,
    };
    branches.split("0:v:0", "vsrc", false, 0, count);
    for &track in &cut_tracks {
        branches.split(
            &format!("aligned{track}"),
            &format!("asrc{track}_"),
            true,
            0,
            count,
        );
    }
    let mut concat_inputs = String::new();
    for (index, range) in plan.keep.iter().enumerate() {
        let (start, end) = (seconds(range.start), seconds(range.end));
        graph.push(format!(
            "[vsrc{index}]trim=start={start}:end={end},setpts=PTS-STARTPTS[v{index}]"
        ));
        concat_inputs.push_str(&format!("[v{index}]"));
        for &track in &cut_tracks {
            graph.push(format!("[asrc{track}_{index}]atrim=start={start}:end={end},asetpts=PTS-STARTPTS[a{track}_{index}]"));
            concat_inputs.push_str(&format!("[a{track}_{index}]"));
        }
    }
    graph.push(format!(
        "{concat_inputs}concat=n={count}:v=1:a={}[vout]{}",
        cut_tracks.len(),
        cut_tracks
            .iter()
            .map(|i| format!("[aout{i}]"))
            .collect::<String>()
    ));
    Ok(graph.join(";"))
}

struct FilterBranches<'a> {
    plan: &'a EditPlan,
    graph: &'a mut Vec<String>,
}

impl FilterBranches<'_> {
    // Trim each group to its source window before fanning frames out again. Every
    // split has at most eight outputs, even for plans containing hundreds of cuts.
    fn split(&mut self, input: &str, prefix: &str, audio: bool, first: usize, end: usize) {
        let count = end - first;
        let filter = if audio { "asplit" } else { "split" };
        if count <= 8 {
            let labels: String = (first..end).map(|i| format!("[{prefix}{i}]")).collect();
            self.graph
                .push(format!("[{input}]{filter}={count}{labels}"));
            return;
        }
        let group_size = count.div_ceil(8);
        let groups: Vec<_> = (first..end)
            .step_by(group_size)
            .map(|start| (start, end.min(start + group_size)))
            .collect();
        let labels: String = groups
            .iter()
            .map(|(start, _)| format!("[{prefix}g{first}_{end}_{start}]"))
            .collect();
        self.graph
            .push(format!("[{input}]{filter}={}{labels}", groups.len()));
        let trim = if audio { "atrim" } else { "trim" };
        for (start, stop) in groups {
            let from = self
                .plan
                .time_base
                .ticks_to_seconds(self.plan.keep[start].start);
            let to = self
                .plan
                .time_base
                .ticks_to_seconds(self.plan.keep[stop - 1].end);
            let label = if stop == start + 1 {
                format!("{prefix}{start}")
            } else {
                format!("{prefix}window{start}_{stop}")
            };
            self.graph.push(format!(
                "[{prefix}g{first}_{end}_{start}]{trim}=start={from:.6}:end={to:.6}[{label}]"
            ));
            if stop > start + 1 {
                self.split(&label, prefix, audio, start, stop);
            }
        }
    }
}

fn read_progress(stdout: impl Read, duration: f64) -> Result<()> {
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut reported = 0;
    let mut completed = false;
    loop {
        if reader
            .read_line(&mut line)
            .context("读取 FFmpeg 进度失败")?
            == 0
        {
            break;
        }
        if let Some(value) = line.trim().strip_prefix("out_time_us=")
            && let Ok(microseconds) = value.parse::<f64>()
        {
            let percent = (microseconds / 1_000_000.0 / duration * 90.0)
                .clamp(0.0, 90.0)
                .round() as u8;
            if percent > reported {
                reported = percent;
                println!(
                    "{}",
                    serde_json::json!({"event":"progress","stage":"render","percent":percent,"message":"正在导出视频"})
                );
            }
        }
        if line.trim() == "progress=end" {
            completed = true;
            break;
        }
        line.clear();
    }
    if !completed {
        bail!("FFmpeg 进度流在完成事件前结束");
    }
    Ok(())
}

fn read_stderr_tail(stderr: impl Read) -> String {
    let mut reader = BufReader::new(stderr);
    let mut tail = std::collections::VecDeque::new();
    let mut line = String::new();
    loop {
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                tail.push_back(line.trim_end().to_owned());
                if tail.len() > 40 {
                    tail.pop_front();
                }
                line.clear();
            }
        }
    }
    tail.into_iter().collect::<Vec<_>>().join("\n")
}

fn cleanup(paths: &[&Path]) {
    for path in paths {
        if path.exists()
            && let Err(error) = fs::remove_file(path)
        {
            eprintln!("无法清理临时文件 {}: {error}", path.display());
        }
    }
}

pub(crate) fn sha256_file(
    path: &Path,
    cancel: &Receiver<()>,
    start: u8,
    end: u8,
) -> Result<String> {
    let mut file =
        fs::File::open(path).with_context(|| format!("无法校验文件 {}", path.display()))?;
    let total_size = file.metadata()?.len().max(1);
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut read_size = 0_u64;
    let mut reported = start;
    loop {
        check_cancelled(cancel)?;
        let count = file
            .read(&mut buffer)
            .context("读取导出文件以计算 SHA-256 失败")?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        read_size += count as u64;
        let percent = start + ((end - start) as u64 * read_size / total_size) as u8;
        if percent > reported {
            reported = percent.min(end);
            println!(
                "{}",
                serde_json::json!({"event":"progress","stage":"verify","percent":reported,"message":"正在计算产物校验值"})
            );
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartcut_core::{TimeBase, TimeRange};

    fn test_directory(name: &str) -> PathBuf {
        static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("smartcut-{name}-{}-{sequence}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn source_media() -> serde_json::Value {
        serde_json::json!({
            "streams": [
                {"index": 0, "codecType": "video"},
                {"index": 1, "codecType": "audio"},
                {"index": 2, "codecType": "subtitle"},
                {"index": 3, "codecType": "audio"}
            ],
            "audio": [
                {"index": 1, "channels": 2, "sampleRate": 48000},
                {"index": 3, "channels": 1, "sampleRate": 44100}
            ]
        })
    }

    fn plan() -> EditPlan {
        EditPlan {
            schema_version: 2,
            job_id: "job-test".into(),
            source_path: "clip.mp4".into(),
            time_base: TimeBase::MILLISECONDS,
            source_duration_ticks: 10_000,
            cut_review: None,
            revision: 1,
            keep: vec![TimeRange::new(0, 2_000), TimeRange::new(5_000, 7_000)],
            locked: vec![],
            output_audio_stream_indices: Some(vec![]),
            analysis_audio_stream_index: None,
            continuous_audio: None,
            subtitles: Vec::new(),
            output_path: None,
            srt_path: None,
        }
    }

    #[test]
    fn resolves_legacy_all_explicit_order_and_empty_audio_selection() {
        let media = source_media();
        assert_eq!(resolve_audio_ordinals(&media, None).unwrap(), vec![0, 1]);
        assert_eq!(
            resolve_audio_ordinals(&media, Some(&[3, 1])).unwrap(),
            vec![1, 0]
        );
        assert_eq!(
            resolve_audio_ordinals(&media, Some(&[])).unwrap(),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn rejects_duplicate_missing_and_non_audio_stream_indices() {
        let media = source_media();
        let duplicate = resolve_audio_ordinals(&media, Some(&[1, 1])).unwrap_err();
        assert!(duplicate.to_string().contains("重复选择"));

        let non_audio = resolve_audio_ordinals(&media, Some(&[2])).unwrap_err();
        assert!(non_audio.to_string().contains("subtitle 流，不是音频流"));

        let missing = resolve_audio_ordinals(&media, Some(&[99])).unwrap_err();
        assert!(missing.to_string().contains("索引 99"));
        assert!(missing.to_string().contains("不存在"));
    }

    #[test]
    fn builds_video_only_filter_when_selection_is_empty() {
        let filter = build_filter(&plan(), &[], None).unwrap();
        assert!(filter.contains("concat=n=2:v=1:a=0[vout]"));
        assert!(!filter.contains("[0:a:"));
        assert!(!filter.contains("[aout"));
    }

    #[test]
    fn builds_audio_filters_and_concat_outputs_in_selected_order() {
        let filter = build_filter(&plan(), &[1, 0], None).unwrap();
        assert!(
            filter.contains(
                "[0:a:1]aresample=async=1:first_pts=0,apad=whole_dur=10.000000[aligned0]"
            )
        );
        assert!(
            filter.contains(
                "[0:a:0]aresample=async=1:first_pts=0,apad=whole_dur=10.000000[aligned1]"
            )
        );
        assert!(filter.contains("[aligned0]asplit=2[asrc0_0][asrc0_1]"));
        assert!(filter.contains("[aligned1]asplit=2[asrc1_0][asrc1_1]"));
        assert!(
            filter
                .contains("[v0][a0_0][a1_0][v1][a0_1][a1_1]concat=n=2:v=1:a=2[vout][aout0][aout1]")
        );
    }

    #[test]
    fn validates_selected_audio_layout_in_selection_order() {
        let source = source_media();
        let output = serde_json::json!({
            "audio": [
                {"channels": 1, "sampleRate": 44100},
                {"channels": 2, "sampleRate": 48000}
            ]
        });
        validate_audio_layout(&source, &output, &[1, 0]).unwrap();
        let wrong_layout = serde_json::json!({
            "audio": [
                {"channels": 2, "sampleRate": 44100},
                {"channels": 2, "sampleRate": 48000}
            ]
        });
        assert!(validate_audio_layout(&source, &wrong_layout, &[1, 0]).is_err());
    }

    #[test]
    fn parses_required_encoder_names_from_ffmpeg_encoder_rows() {
        let listing = "\
            Encoders:\n\
            V..... = Video\n\
            A..... = Audio\n\
            V....D libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10\n\
            A..... aac AAC (Advanced Audio Coding)\n";
        let support = parse_encoder_listing(listing).unwrap();
        assert!(support.h264_libx264);
        assert!(support.aac);
        assert!(support.ready());
    }

    #[test]
    fn encoder_parser_requires_exact_encoder_names() {
        let listing = "\
            Encoders:\n\
            V..... h264_nvenc NVIDIA NVENC H.264 encoder with libx264 support\n\
            A..... aac AAC encoder\n";
        let support = parse_encoder_listing(listing).unwrap();
        assert!(!support.h264_libx264);
        assert!(support.aac);
        assert!(!support.ready());
    }

    #[test]
    fn encoder_parser_rejects_non_ffmpeg_output() {
        let error = parse_encoder_listing("Microsoft Windows [Version 10.0]\n").unwrap_err();
        assert!(error.to_string().contains("有效的编码器清单"));
    }

    #[test]
    fn export_preflight_reports_missing_required_encoder_names() {
        let error = validate_output_encoder_support(
            OutputEncoderSupport {
                h264_libx264: false,
                aac: true,
            },
            true,
        )
        .unwrap_err();
        assert!(error.to_string().contains("libx264"));
        assert!(!error.to_string().contains("aac"));
    }

    #[test]
    fn video_only_export_does_not_require_aac_encoder() {
        validate_output_encoder_support(
            OutputEncoderSupport {
                h264_libx264: true,
                aac: false,
            },
            false,
        )
        .unwrap();
    }

    #[test]
    fn thumbnail_key_includes_source_metadata_time_dimensions_and_ffmpeg_version() {
        let base = hash_thumbnail_key(
            "C:/素材/我的 视频.mp4",
            1234,
            "1700000000000000000",
            9000,
            320,
            180,
            "ffmpeg version 7.0",
        );
        let variants = [
            hash_thumbnail_key(
                "C:/素材/另一个视频.mp4",
                1234,
                "1700000000000000000",
                9000,
                320,
                180,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1235,
                "1700000000000000000",
                9000,
                320,
                180,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1234,
                "1700000000000000001",
                9000,
                320,
                180,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1234,
                "1700000000000000000",
                9001,
                320,
                180,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1234,
                "1700000000000000000",
                9000,
                640,
                180,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1234,
                "1700000000000000000",
                9000,
                320,
                360,
                "ffmpeg version 7.0",
            ),
            hash_thumbnail_key(
                "C:/素材/我的 视频.mp4",
                1234,
                "1700000000000000000",
                9000,
                320,
                180,
                "ffmpeg version 7.1",
            ),
        ];
        assert_eq!(base.len(), 64);
        for variant in variants {
            assert_ne!(base, variant);
        }
    }

    #[test]
    fn thumbnail_key_uses_the_canonical_source_path() {
        let directory = test_directory("thumbnail-key");
        let source = directory.join("素材 文件.mp4");
        fs::write(&source, b"media").unwrap();
        let first = thumbnail_cache_key(&source, 0, 320, 180, "ffmpeg version 7.0").unwrap();
        let second = thumbnail_cache_key(&source, 0, 320, 180, "ffmpeg version 7.0").unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn cache_usage_counts_valid_hash_named_jpegs_and_ignores_temporary_files() {
        let directory = test_directory("thumbnail-cache-bytes");
        let valid = directory.join(format!("{}.jpg", "a".repeat(64)));
        fs::write(&valid, [0xff, 0xd8, 0x00, 0xff, 0xd9]).unwrap();
        fs::write(
            directory.join("not-a-cache-entry.jpg"),
            [0xff, 0xd8, 0xff, 0xd9],
        )
        .unwrap();
        fs::write(
            directory.join(format!("{}.jpg", "b".repeat(64))),
            b"partial",
        )
        .unwrap();
        fs::write(
            directory.join(format!(".{}.tmp.jpg", "c".repeat(64))),
            [0xff, 0xd8, 0xff, 0xd9],
        )
        .unwrap();

        assert_eq!(cache_bytes(&directory).unwrap(), 5);
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn displayed_cache_paths_hide_extended_windows_prefixes() {
        assert_eq!(
            display_path(Path::new(r"\\?\D:\cache\thumbnails")),
            r"D:\cache\thumbnails"
        );
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\server\share\cache")),
            r"\\server\share\cache"
        );
    }

    #[test]
    fn missing_cache_directory_has_zero_usage() {
        let directory = test_directory("missing-cache").join("not-created");
        assert_eq!(cache_bytes(&directory).unwrap(), 0);
        let (bytes, error) = cache_bytes_response(&directory);
        assert_eq!(bytes, Some(0));
        assert_eq!(error.unwrap()["code"], "cache_directory_missing");
        fs::remove_dir_all(directory.parent().unwrap()).unwrap();
    }

    #[test]
    fn cache_cleanup_removes_only_top_level_hash_named_jpegs() {
        let directory = test_directory("thumbnail-clear");
        let valid = directory.join(format!("{}.jpg", "a".repeat(64)));
        let invalid = directory.join(format!("{}.jpg", "b".repeat(64)));
        let temporary = directory.join(format!(".{}.tmp.jpg", "c".repeat(64)));
        let unrelated = directory.join("notes.jpg");
        let nested_directory = directory.join(format!("{}.jpg", "d".repeat(64)));
        fs::write(&valid, [0xff, 0xd8, 0x00, 0xff, 0xd9]).unwrap();
        fs::write(&invalid, b"partial").unwrap();
        fs::write(&temporary, b"partial").unwrap();
        fs::write(&unrelated, b"user file").unwrap();
        fs::create_dir(&nested_directory).unwrap();
        fs::write(nested_directory.join("keep.txt"), b"keep").unwrap();

        assert_eq!(clear_thumbnail_cache(&directory).unwrap(), (2, 12));
        assert!(!valid.exists());
        assert!(!invalid.exists());
        assert!(temporary.exists());
        assert!(unrelated.exists());
        assert!(nested_directory.join("keep.txt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn thumbnail_temporary_files_are_removed_when_generation_fails() {
        let directory = test_directory("thumbnail-cleanup");
        let temporary = thumbnail_temp_path(&directory, &"d".repeat(64)).unwrap();
        assert!(temporary.exists());
        drop(TemporaryFiles::new(vec![temporary.clone()]));
        assert!(!temporary.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn audio_preview_duration_is_bounded_and_clamped_to_source_end() {
        assert_eq!(
            bounded_preview_duration_ms(1_000, 5_000, 20.0).unwrap(),
            5_000
        );
        assert_eq!(
            bounded_preview_duration_ms(19_000, 5_000, 20.0).unwrap(),
            1_000
        );
        assert!(bounded_preview_duration_ms(20_000, 1_000, 20.0).is_err());
        assert!(bounded_preview_duration_ms(0, 5_001, 20.0).is_err());
        assert!(bounded_preview_duration_ms(0, 0, 20.0).is_err());
    }

    #[test]
    fn audio_preview_accepts_only_a_small_pcm_wave() {
        let directory = test_directory("audio-preview-wav");
        let wav = directory.join("preview.wav");
        let mut contents = vec![0_u8; 48];
        contents[0..4].copy_from_slice(b"RIFF");
        contents[8..12].copy_from_slice(b"WAVE");
        contents[20..22].copy_from_slice(&1_u16.to_le_bytes());
        contents[22..24].copy_from_slice(&2_u16.to_le_bytes());
        contents[24..28].copy_from_slice(&48_000_u32.to_le_bytes());
        contents[34..36].copy_from_slice(&16_u16.to_le_bytes());
        fs::write(&wav, contents).unwrap();
        assert!(is_pcm_wav(&wav).unwrap());
        fs::write(&wav, b"not a wave file; contents long enough to read").unwrap();
        assert!(!is_pcm_wav(&wav).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn thumbnail_test_helper_child_process() {
        if env::var_os("SMARTCUT_THUMBNAIL_TEST_CHILD").is_none() {
            return;
        }
        let line = format!("{}\n", "x".repeat(4096));
        let mut stderr = std::io::stderr();
        loop {
            if std::io::Write::write_all(&mut stderr, line.as_bytes()).is_err() {
                break;
            }
        }
    }

    #[test]
    fn thumbnail_cancellation_kills_child_and_cleans_temporary_file() {
        let directory = test_directory("thumbnail-cancel");
        let temporary = directory.join("thumbnail.tmp.jpg");
        fs::write(&temporary, b"partial").unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut command = Command::new(executable);
        command
            .args([
                "--exact",
                "media::tests::thumbnail_test_helper_child_process",
                "--nocapture",
            ])
            .env("SMARTCUT_THUMBNAIL_TEST_CHILD", "1");
        let (sender, cancel) = mpsc::channel();
        let sender_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = sender.send(());
        });

        let started = std::time::Instant::now();
        let error = {
            let _temporary_files = TemporaryFiles::new(vec![temporary.clone()]);
            run_quiet_media_process(&mut command, &cancel, Path::new("test helper")).unwrap_err()
        };
        let elapsed = started.elapsed();
        sender_thread.join().unwrap();
        assert!(error.downcast_ref::<ExportCancelled>().is_some());
        assert!(elapsed < Duration::from_secs(5));
        assert!(!temporary.exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
