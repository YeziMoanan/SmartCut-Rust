mod ai;
mod cache;
mod captions;
mod delivery;
mod ipc;
mod media;
mod migration;
mod model;
mod planner;
mod premiere;
mod queue;
mod recover;
mod sound;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use smartcut_core::{EditPlan, SubtitleCue, TimeBase, TimeRange};
use smartcut_store::Store;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const SCHEMA_VERSION: u32 = 4;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanFile {
    #[serde(default)]
    pub(crate) cut_review: Option<smartcut_core::cut_review::CutReview>,
    pub(crate) schema_version: u32,
    pub(crate) job_id: Option<String>,
    pub(crate) source_path: PathBuf,
    pub(crate) duration_seconds: f64,
    pub(crate) output_path: Option<PathBuf>,
    pub(crate) srt_path: Option<PathBuf>,
    pub(crate) keep: Vec<SecondsRange>,
    #[serde(default)]
    pub(crate) locked: Vec<SecondsRange>,
    #[serde(default)]
    pub(crate) output_audio_stream_indices: Option<Vec<u32>>,
    #[serde(default)]
    pub(crate) analysis_audio_stream_index: Option<u32>,
    #[serde(default)]
    pub(crate) continuous_audio: Option<smartcut_core::ContinuousAudio>,
    pub(crate) subtitles: Vec<SecondsCue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SecondsRange {
    pub(crate) start_seconds: f64,
    pub(crate) end_seconds: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SecondsCue {
    pub(crate) start_seconds: f64,
    pub(crate) end_seconds: f64,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) words: Vec<smartcut_core::CaptionWord>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    cut_review: Option<smartcut_core::cut_review::CutReview>,
    schema_version: u32,
    job_id: String,
    revision: u64,
    source_path: String,
    duration_seconds: f64,
    output_path: Option<String>,
    srt_path: Option<String>,
    keep: Vec<SecondsRangeOut>,
    locked: Vec<SecondsRangeOut>,
    output_audio_stream_indices: Option<Vec<u32>>,
    analysis_audio_stream_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuous_audio: Option<smartcut_core::ContinuousAudio>,
    subtitles: Vec<SecondsCueOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SecondsRangeOut {
    start_seconds: f64,
    end_seconds: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SecondsCueOut {
    start_seconds: f64,
    end_seconds: f64,
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    words: Vec<smartcut_core::CaptionWord>,
}

fn main() {
    if let Err(error) = run() {
        print_failure(&error);
        std::process::exit(2);
    }
}

fn print_failure(error: &anyhow::Error) {
    println!(
        "{}",
        serde_json::json!({"ok":false,"error":{"code":error_code(error),"message":format!("{error:#}")}})
    );
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1).collect::<Vec<_>>();
    let Some(command) = args.first().cloned() else {
        print_help();
        return Ok(());
    };
    args.remove(0);
    let options = parse_options(args)?;
    if command == "pipe" {
        return ipc::serve(&options);
    }
    dispatch(&command, &options)
}

fn dispatch(command: &str, options: &BTreeMap<String, String>) -> Result<()> {
    match command {
        "--help" | "-h" | "help" => print_help(),
        "legacy-migrate" => migration::command(options)?,
        "premiere-prepare" => premiere::command(options)?,
        "subtitle-bundle" => captions::bundle(options)?,
        "subtitle-styles" => captions::styles(options)?,
        "delivery" => delivery::command(options)?,
        "cache" => cache::command(options)?,
        "diagnostics" => media::diagnostics(options)?,
        "probe" => media::probe_command(options)?,
        "thumbnail" => media::thumbnail_command(options)?,
        "audio-preview" => media::audio_preview_command(options)?,
        "analyze-audio" => sound::analyze(options)?,
        "set-asr-config" => ai::configure_asr(options)?,
        "set-rank-python" => ai::configure_rank_python(options)?,
        "get-asr-config" => ai::get_asr_config()?,
        "inspect-asr-model" => model::inspect(options)?,
        "suggest-plan" => planner::propose(options)?,
        "model-service" => planner::model_service::command(options)?,
        "transcribe" => ai::transcribe_command(options)?,
        "clear-thumbnails" => media::clear_thumbnails_command()?,
        "save-plan" => save_plan(options)?,
        "list-jobs" => list_jobs()?,
        "queue" => queue::command(options)?,
        "load-plan" => load_plan(options)?,
        "plan-history" => {
            let db = store()?;
            let id = option(options, "id")?;
            let before = options.get("before").map(|v| v.parse()).transpose()?;
            let revisions = db.revision_ids(id, before)?;
            println!("{}", serde_json::json!({"ok":true,"revisions":revisions}));
        }
        "restore-revision" => {
            let mut db = store()?;
            let id = option(options, "id")?;
            let source_revision = option(options, "revision")?.parse()?;
            let expected = option(options, "expected-revision")?.parse()?;
            let source = db
                .plan_revision(id, source_revision)?
                .context("找不到指定的历史修订")?;
            let saved = db.save_revision(&source, Some(expected))?;
            println!(
                "{}",
                serde_json::json!({"ok":true,"restoredFrom":source_revision,"revision":saved.revision})
            );
        }
        "recover-outputs" => recover::command(options)?,
        "events-after" => {
            let seq = options
                .get("sequence")
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(0);
            let events = store()?.events_after(option(options, "id")?, seq)?;
            println!("{}", serde_json::json!({"ok":true,"events":events}));
        }
        "set-cache" => set_cache(options)?,
        "get-tools" => get_tools()?,
        "set-tools" => set_tools(options)?,
        "export" => media::export(options, parse_plan_file, store)?,
        other => bail!("未知命令: {other}。运行 smartcut-cli --help 查看用法。"),
    }
    Ok(())
}

fn print_help() {
    println!(
        "SmartCut CLI {}\n\
         用法:\n\
         smartcut-cli diagnostics [--ffmpeg PATH] [--ffprobe PATH] [--json]\n\
         smartcut-cli probe --input FILE [--ffprobe PATH] [--json]\n\
         smartcut-cli thumbnail --input FILE --time-ms N [--width PX] [--height PX] [--ffmpeg PATH] [--json]\n\
         smartcut-cli audio-preview --input FILE --stream-index N --start-ms N [--duration-ms N] [--ffmpeg PATH] [--ffprobe PATH] [--json]\n\
         smartcut-cli analyze-audio --input FILE --stream-index N [--aux-stream-index M --aux-role game|music|action] [--threshold-db -45] [--minimum-ms 500] [--json]\n\
         smartcut-cli set-asr-config [--model-dir PATH] --python PATH [--json]\n\
         smartcut-cli set-rank-python --python PATH [--json]\n\
         smartcut-cli get-asr-config [--json]\n\
         smartcut-cli inspect-asr-model --model-dir PATH [--json]\n\
         smartcut-cli suggest-plan --request FILE [--json]\n\
         smartcut-cli model-service --action list|test --provider ID --endpoint URL [--model ID] [--json]\n\
         smartcut-cli transcribe --input FILE --stream-index N [--model-dir PATH] [--python PATH] [--language CODE|auto] [--cache-only] [--json]\n\
         smartcut-cli save-plan --plan FILE [--expected-revision N] [--json]\n\
         smartcut-cli list-jobs [--json]\n\
         smartcut-cli plan-history --id JOB_ID [--before N] [--json]\n\
         smartcut-cli restore-revision --id JOB_ID --revision N --expected-revision N [--json]\n\
         smartcut-cli load-plan --id JOB_ID [--revision N] [--json]\n\
         smartcut-cli get-tools [--json]\n\
         smartcut-cli set-tools [--ffmpeg PATH] [--ffprobe PATH] [--json]\n\
         smartcut-cli export --plan FILE [--ffmpeg PATH] [--ffprobe PATH] [--json]\n\
         FFmpeg 与 ffprobe 由用户独立安装。本程序不会修改系统 PATH。",
        env!("CARGO_PKG_VERSION")
    );
    println!("         smartcut-cli set-cache [--directory PATH | --default] [--json]");
    println!(
        "         smartcut-cli subtitle-bundle --plan FILE --directory NEW_DIR [--font-size 48 | --style-file FILE [--style-name NAME]]"
    );
    println!("         smartcut-cli subtitle-styles --style-file FILE");
    println!(
        "         smartcut-cli premiere-prepare --id JOB_ID --revision N --snapshot FILE --directory NEW_DIR"
    );
    println!("         smartcut-cli events-after --id JOB_ID [--sequence N]");
    println!("         smartcut-cli recover-outputs --id JOB_ID [--action check|discard]");
    println!("         smartcut-cli cache --action status|set|prune|clear|backup|restore");
    println!(
        "         smartcut-cli delivery --id JOB_ID --directory NEW_DIR [--stems true] [--burn true] [--bgm FILE] [--normalize true]"
    );
    println!(
        "         smartcut-cli legacy-migrate --action inspect|import|preferences [--kind index|settings --file JSON --source MEDIA --sha256 DIGEST]"
    );
    println!("         smartcut-cli clear-thumbnails [--json]");
    println!(
        "         smartcut-cli queue --action list|add|add-source|run|cancel|retry|up|down [--plan FILE] [--input VIDEO --output FILE] [--id ID]"
    );
    println!(
        "         audio-preview 最长 5000 ms，只输出临时 PCM WAV；使用 --json 返回试听文件位置。"
    );
    println!("         transcribe 离线使用本地 faster-whisper CPU int8 模型；不会自动下载权重。");
}

fn parse_options(args: Vec<String>) -> Result<BTreeMap<String, String>> {
    let mut options = BTreeMap::new();
    let mut iter = args.into_iter();
    while let Some(argument) = iter.next() {
        if !argument.starts_with('-') {
            bail!("无法识别的参数: {argument}");
        }
        let key = argument.trim_start_matches('-').to_owned();
        if matches!(key.as_str(), "json" | "default" | "cache-only") {
            options.insert(key, "true".to_owned());
        } else {
            let value = iter
                .next()
                .with_context(|| format!("参数 --{key} 缺少值"))?;
            options.insert(key, value);
        }
    }
    Ok(options)
}

pub(crate) fn option<'a>(options: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str> {
    options
        .get(key)
        .map(String::as_str)
        .with_context(|| format!("缺少参数 --{key}"))
}

fn error_code(error: &anyhow::Error) -> &'static str {
    let message = format!("{error:#}").to_ascii_lowercase();
    if error
        .downcast_ref::<smartcut_store::StoreError>()
        .is_some_and(|e| matches!(e, smartcut_store::StoreError::Conflict { .. }))
    {
        "revision_conflict"
    } else if message.contains("任务已取消") {
        "cancelled"
    } else if message.contains("找不到 ffmpeg")
        || message.contains("找不到 ffprobe")
        || message.contains("无法启动 ffmpeg")
        || message.contains("无法启动 ffprobe")
    {
        "media_tool_unavailable"
    } else if message.contains("计划") || message.contains("区间") {
        "invalid_edit_plan"
    } else if message.contains("不存在") || message.contains("not found") {
        "file_not_found"
    } else {
        "operation_failed"
    }
}

pub(crate) fn database_path() -> Result<PathBuf> {
    Ok(if let Some(path) = env::var_os("SMARTCUT_DATABASE") {
        PathBuf::from(path)
    } else {
        match env::var_os("LOCALAPPDATA") {
            Some(base) => PathBuf::from(base).join("SmartCut-Rust").join("state.db"),
            None => env::current_dir()?.join("local-data").join("state.db"),
        }
    })
}

pub(crate) fn store() -> Result<Store> {
    let path = database_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建状态目录 {}", parent.display()))?;
    }
    Store::open(path).context("无法打开任务数据库")
}

pub(crate) fn parse_plan_file(path: &Path) -> Result<(PlanFile, EditPlan)> {
    let data = fs::read(path).with_context(|| format!("无法读取剪辑计划 {}", path.display()))?;
    let mut request: PlanFile = serde_json::from_slice(&data).context("剪辑计划 JSON 格式错误")?;
    ensure_supported_schema(request.schema_version)?;
    if request
        .job_id
        .as_deref()
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        request.job_id = Some(new_job_id());
    }
    let plan = to_core_plan(&request)?;
    plan.validate()
        .map_err(|error| anyhow!("剪辑计划校验失败: {error}"))?;
    Ok((request, plan))
}

fn ensure_supported_schema(schema_version: u32) -> Result<()> {
    if !(1..=SCHEMA_VERSION).contains(&schema_version) {
        bail!("不支持剪辑计划版本 {schema_version}");
    }
    Ok(())
}

fn to_core_plan(request: &PlanFile) -> Result<EditPlan> {
    let keep = request
        .keep
        .iter()
        .map(|range| {
            Ok(TimeRange {
                start: seconds_to_ticks(range.start_seconds)?,
                end: seconds_to_ticks(range.end_seconds)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let subtitles = request
        .subtitles
        .iter()
        .map(|cue| {
            Ok(SubtitleCue {
                start: seconds_to_ticks(cue.start_seconds)?,
                end: seconds_to_ticks(cue.end_seconds)?,
                text: cue.text.clone(),
                words: cue.words.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(EditPlan {
        cut_review: request.cut_review.clone(),
        schema_version: request.schema_version,
        job_id: request.job_id.clone().unwrap_or_default(),
        source_path: request.source_path.to_string_lossy().into_owned(),
        time_base: TimeBase {
            numerator: 1,
            denominator: 1000,
        },
        source_duration_ticks: seconds_to_ticks(request.duration_seconds)?,
        revision: 1,
        keep,
        locked: request
            .locked
            .iter()
            .map(|r| {
                Ok(TimeRange::new(
                    seconds_to_ticks(r.start_seconds)?,
                    seconds_to_ticks(r.end_seconds)?,
                ))
            })
            .collect::<Result<_>>()?,
        output_audio_stream_indices: request.output_audio_stream_indices.clone(),
        analysis_audio_stream_index: request.analysis_audio_stream_index,
        continuous_audio: request.continuous_audio,
        subtitles,
        output_path: request
            .output_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        srt_path: request
            .srt_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
    })
}

fn seconds_to_ticks(seconds: f64) -> Result<i64> {
    if !seconds.is_finite() || seconds < 0.0 {
        bail!("剪辑计划中出现无效时间: {seconds}");
    }
    let ticks = (seconds * 1000.0).round();
    if ticks > i64::MAX as f64 {
        bail!("剪辑时间超出支持范围");
    }
    Ok(ticks as i64)
}

fn from_core_plan(plan: &EditPlan, output: Option<PathBuf>, srt: Option<PathBuf>) -> CliPlan {
    CliPlan {
        cut_review: plan.cut_review.clone(),
        schema_version: plan.schema_version,
        job_id: plan.job_id.clone(),
        revision: plan.revision,
        source_path: plan.source_path.clone(),
        duration_seconds: plan.time_base.ticks_to_seconds(plan.source_duration_ticks),
        output_path: output
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| plan.output_path.clone()),
        srt_path: srt
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| plan.srt_path.clone()),
        keep: plan
            .keep
            .iter()
            .map(|r| SecondsRangeOut {
                start_seconds: plan.time_base.ticks_to_seconds(r.start),
                end_seconds: plan.time_base.ticks_to_seconds(r.end),
            })
            .collect(),
        locked: plan
            .locked
            .iter()
            .map(|r| SecondsRangeOut {
                start_seconds: plan.time_base.ticks_to_seconds(r.start),
                end_seconds: plan.time_base.ticks_to_seconds(r.end),
            })
            .collect(),
        output_audio_stream_indices: plan.output_audio_stream_indices.clone(),
        analysis_audio_stream_index: plan.analysis_audio_stream_index,
        continuous_audio: plan.continuous_audio,
        subtitles: plan
            .subtitles
            .iter()
            .map(|cue| SecondsCueOut {
                start_seconds: plan.time_base.ticks_to_seconds(cue.start),
                end_seconds: plan.time_base.ticks_to_seconds(cue.end),
                text: cue.text.clone(),
                words: cue.words.clone(),
            })
            .collect(),
    }
}

fn new_job_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("job-{millis}-{}", std::process::id())
}

fn save_plan(options: &BTreeMap<String, String>) -> Result<()> {
    let path = PathBuf::from(option(options, "plan")?);
    let (request, plan) = parse_plan_file(&path)?;
    let expected = options
        .get("expected-revision")
        .map(|v| v.parse::<u64>())
        .transpose()?;
    let plan = store()?
        .save_revision(&plan, expected)
        .context("无法保存任务草稿")?;
    let plan_json = from_core_plan(&plan, request.output_path, request.srt_path);
    println!(
        "{}",
        serde_json::json!({ "ok": true, "jobId": plan.job_id, "plan": plan_json })
    );
    Ok(())
}

fn list_jobs() -> Result<()> {
    let jobs = store()?.list_jobs().context("无法读取最近任务")?;
    println!("{}", serde_json::json!({ "ok": true, "jobs": jobs }));
    Ok(())
}

fn load_plan(options: &BTreeMap<String, String>) -> Result<()> {
    let id = option(options, "id")?;
    let db = store()?;
    let plan = if let Some(revision) = options.get("revision") {
        db.plan_revision(id, revision.parse()?)
    } else {
        db.load_plan(id)
    }
    .context("读取任务计划失败")?
    .context("未找到该任务")?;
    println!(
        "{}",
        serde_json::json!({ "ok": true, "plan": from_core_plan(&plan, None, None) })
    );
    Ok(())
}

fn get_tools() -> Result<()> {
    let paths = if database_path()?.is_file() {
        let db = store()?;
        (
            db.get_setting("ffmpeg_path")?,
            db.get_setting("ffprobe_path")?,
        )
    } else {
        (None, None)
    };
    println!(
        "{}",
        serde_json::json!({ "ffmpeg": paths.0, "ffprobe": paths.1 })
    );
    Ok(())
}

fn set_tools(options: &BTreeMap<String, String>) -> Result<()> {
    let mut database = store()?;
    for (argument, setting) in [("ffmpeg", "ffmpeg_path"), ("ffprobe", "ffprobe_path")] {
        if let Some(value) = options.get(argument) {
            database
                .set_setting(setting, value)
                .with_context(|| format!("无法保存设置 {setting}"))?;
        }
    }
    println!("{}", serde_json::json!({ "ok": true }));
    Ok(())
}

fn set_cache(options: &BTreeMap<String, String>) -> Result<()> {
    let reset_to_default = options.contains_key("default");
    let supplied_directory = options.get("directory");
    if reset_to_default == supplied_directory.is_some() {
        bail!("请指定 --directory PATH 或 --default");
    }

    let cache_directory = if reset_to_default {
        String::new()
    } else {
        let supplied = supplied_directory.expect("checked above");
        let path = fs::canonicalize(supplied)
            .with_context(|| format!("缓存目录不存在或无法定位: {supplied}"))?;
        if !path.is_dir() {
            bail!("缓存路径不是目录: {}", path.display());
        }
        path.to_string_lossy().into_owned()
    };

    store()?
        .set_setting("thumbnail_cache_directory", &cache_directory)
        .context("无法保存缩略图缓存目录")?;
    println!("{}", serde_json::json!({ "ok": true }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_accepts_cache_default_as_a_boolean_flag() {
        let options = parse_options(vec!["--default".into(), "--json".into()]).unwrap();
        assert_eq!(options.get("default").map(String::as_str), Some("true"));
        assert_eq!(options.get("json").map(String::as_str), Some("true"));
    }

    fn plan_request(schema_version: u32, audio_indices: Option<serde_json::Value>) -> PlanFile {
        let mut value = serde_json::json!({
            "schemaVersion": schema_version,
            "jobId": "job-test",
            "sourcePath": "clip.mp4",
            "durationSeconds": 10.0,
            "outputPath": "output.mp4",
            "srtPath": "output.srt",
            "keep": [{"startSeconds": 0.0, "endSeconds": 5.0}],
            "subtitles": []
        });
        if let Some(audio_indices) = audio_indices {
            value["outputAudioStreamIndices"] = audio_indices;
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn reads_legacy_and_current_plan_schemas() {
        ensure_supported_schema(1).unwrap();
        ensure_supported_schema(SCHEMA_VERSION).unwrap();
        ensure_supported_schema(2).unwrap();
        ensure_supported_schema(3).unwrap();
        assert!(ensure_supported_schema(5).is_err());
        assert_eq!(SCHEMA_VERSION, 4);
    }

    #[test]
    fn plan_audio_selection_preserves_legacy_null_and_empty_semantics() {
        for request in [
            plan_request(1, None),
            plan_request(2, Some(serde_json::Value::Null)),
        ] {
            let plan = to_core_plan(&request).unwrap();
            assert_eq!(plan.schema_version, request.schema_version);
            assert_eq!(plan.output_audio_stream_indices, None);
        }

        let request = plan_request(2, Some(serde_json::json!([4, 1])));
        assert_eq!(
            to_core_plan(&request).unwrap().output_audio_stream_indices,
            Some(vec![4, 1])
        );
        let request = plan_request(2, Some(serde_json::json!([])));
        assert_eq!(
            to_core_plan(&request).unwrap().output_audio_stream_indices,
            Some(vec![])
        );

        let value = serde_json::json!({
            "schemaVersion": 3,
            "jobId": "job-test",
            "sourcePath": "clip.mp4",
            "durationSeconds": 10.0,
            "keep": [{"startSeconds": 0.0, "endSeconds": 5.0}],
            "subtitles": [],
            "analysisAudioStreamIndex": 4
        });
        let request: PlanFile = serde_json::from_value(value).unwrap();
        assert_eq!(
            to_core_plan(&request).unwrap().analysis_audio_stream_index,
            Some(4)
        );
    }
}
