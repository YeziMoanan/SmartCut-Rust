//! Metadata-only inspection of one explicitly supplied offline faster-whisper directory.
use crate::option;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{collections::BTreeMap, fs, io, path::Path};
#[path = "model_download.rs"]
mod download;

const REVISION: &str = "edaa852ec7e145841d8ffdb056a99866b5f0a478";
const LARGE_V3_PAGE: &str = "https://huggingface.co/Systran/faster-whisper-large-v3/tree/edaa852ec7e145841d8ffdb056a99866b5f0a478";
// Pinned HF tree manifest; exclude README.md and .gitattributes from payload bytes.
const LARGE_V3_BYTES: u64 = 3_087_284_237 + 2_394 + 340 + 2_480_617 + 1_068_114;
const NAMES: [&str; 6] = [
    "model.bin",
    "tokenizer.json",
    "vocabulary.json",
    "vocabulary.txt",
    "config.json",
    "preprocessor_config.json",
];

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum FileState {
    Present,
    Missing,
    Empty,
    NotFile,
    Unavailable,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckedFile {
    name: &'static str,
    state: FileState,
    size_bytes: Option<u64>,
}
fn file_at(dir: &Path, name: &'static str) -> CheckedFile {
    let (state, size_bytes) = match fs::metadata(dir.join(name)) {
        Ok(meta) if !meta.is_file() => (FileState::NotFile, None),
        Ok(meta) if meta.len() == 0 => (FileState::Empty, Some(0)),
        Ok(meta) => (FileState::Present, Some(meta.len())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (FileState::Missing, None),
        Err(_) => (FileState::Unavailable, None),
    };
    CheckedFile {
        name,
        state,
        size_bytes,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Inspection {
    directory_state: &'static str,
    files: Vec<CheckedFile>,
    required_names: Vec<&'static str>,
    required_files_present: bool,
    required_file_bytes: u64,
    reference_layout_present: bool,
}

fn inspect_directory(path: &Path) -> Result<Inspection> {
    ensure!(!path.as_os_str().is_empty(), "必须显式指定模型目录");
    let directory_state = match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => "directory",
        Ok(_) => "notDirectory",
        Err(err) if err.kind() == io::ErrorKind::NotFound => "missing",
        Err(_) => "unavailable",
    };
    if directory_state != "directory" {
        return Ok(Inspection {
            directory_state,
            files: Vec::new(),
            required_names: Vec::new(),
            required_files_present: false,
            required_file_bytes: 0,
            reference_layout_present: false,
        });
    }
    let files: Vec<_> = NAMES.into_iter().map(|name| file_at(path, name)).collect();
    // CT2 prefers the JSON vocabulary. A broken JSON must not be masked by an older TXT file.
    let vocab = if files[2].state == FileState::Missing && files[3].state != FileState::Missing {
        3
    } else {
        2
    };
    let required = [&files[0], &files[1], &files[vocab]];
    let required_file_bytes = required.iter().try_fold(0_u64, |sum, file| {
        sum.checked_add(file.size_bytes.unwrap_or(0))
            .context("模型文件大小总计溢出")
    })?;
    let required_names = required.iter().map(|f| f.name).collect();
    let required_files_present = required.iter().all(|f| f.state == FileState::Present);
    let reference_layout_present = [0, 1, 2, 4, 5]
        .iter()
        .all(|&i| files[i].state == FileState::Present);
    Ok(Inspection {
        directory_state,
        files,
        required_names,
        required_files_present,
        required_file_bytes,
        reference_layout_present,
    })
}

pub(crate) fn inspect(options: &BTreeMap<String, String>) -> Result<()> {
    if let Some(value) = options.get("remember-rank") {
        let path = Path::new(value);
        ensure!(path.is_absolute(), "请使用 GGUF 文件或模型目录的绝对路径。");
        let single = path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
        ensure!(single || path.is_dir(), "所选 GGUF 文件或目录不存在。");
        crate::store()?.set_setting("rank_model_path", value)?;
        println!("{}", serde_json::json!({"ok":true}));
        return Ok(());
    }
    if options.contains_key("inspect-hub") || options.contains_key("prepare-hub") {
        return download::hub_command(options);
    }
    if options.contains_key("rank-catalog") {
        return download::list_ranking();
    }
    if options.contains_key("prepare") || options.contains_key("verify-rank") {
        return download::command(options);
    }
    let directory = option(options, "model-dir")?;
    ensure!(!directory.trim().is_empty(), "必须显式指定模型目录");
    let inspection = inspect_directory(Path::new(directory))?;
    println!(
        "{}",
        serde_json::json!({"ok":true, "inspection":inspection, "reference":{
            "id":"Systran/faster-whisper-large-v3", "revision":REVISION,"modelPage":LARGE_V3_PAGE, "downloadBytes":LARGE_V3_BYTES
        }})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspect_without_reading_or_assuming_weight_identity() {
        let root = std::env::temp_dir().join(format!(
            "smartcut-model-inspect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(inspect_directory(&root).unwrap().directory_state, "missing");
        fs::create_dir(&root).unwrap();
        let prepared = (|| -> Result<()> {
            fs::write(root.join("model.bin"), b"123")?;
            fs::write(root.join("tokenizer.json"), b"")?;
            fs::write(root.join("vocabulary.txt"), b"456")?;
            assert_eq!(
                inspect_directory(&root.join("model.bin"))?.directory_state,
                "notDirectory"
            );
            let partial = inspect_directory(&root)?;
            assert!(!partial.required_files_present);
            assert_eq!(partial.files[1].state, FileState::Empty);
            assert_eq!(partial.files[1].size_bytes, Some(0));
            assert_eq!(partial.files[2].state, FileState::Missing);
            assert_eq!(partial.files[2].size_bytes, None);
            assert_eq!(partial.required_file_bytes, 6);
            fs::write(root.join("tokenizer.json"), b"7")?;
            let legacy = inspect_directory(&root)?;
            assert!(legacy.required_files_present);
            assert!(!legacy.reference_layout_present);
            assert_eq!(legacy.required_file_bytes, 7);
            fs::create_dir(root.join("vocabulary.json"))?;
            let wrong_kind = inspect_directory(&root)?;
            assert_eq!(wrong_kind.files[2].state, FileState::NotFile);
            assert!(!wrong_kind.required_files_present);
            fs::remove_dir(root.join("vocabulary.json"))?;
            fs::write(root.join("vocabulary.json"), b"")?;
            assert!(!inspect_directory(&root)?.required_files_present);
            for name in ["vocabulary.json", "config.json", "preprocessor_config.json"] {
                fs::write(root.join(name), b"12")?;
            }
            let large = inspect_directory(&root)?;
            assert!(large.reference_layout_present && large.required_files_present);
            assert_eq!(large.required_file_bytes, 6); // No double-counting of TXT.
            assert_eq!(LARGE_V3_BYTES, 3_090_835_702);
            Ok(())
        })();
        for name in NAMES {
            let _ = fs::remove_file(root.join(name));
        }
        fs::remove_dir(root).unwrap();
        prepared.unwrap();
    }
}
