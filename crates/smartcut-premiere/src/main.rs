//! Offline bridge between a Premiere sequence snapshot and an editable sequence.
mod bridge;
mod legacy;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let usage = "smartcut-premiere prepare SNAPSHOT.json PLAN.json PROBE.json NEW_DIRECTORY [TRADITIONAL.srt]\nsmartcut-premiere import-legacy LEGACY.json PROBE.json NEW_PLAN.json\nsmartcut-premiere verify-original NEW_DIRECTORY";
    match (args.first().and_then(|s| s.to_str()), args.len()) {
        (Some("prepare"), 5 | 6) => bridge::prepare(
            Path::new(&args[1]),
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            args.get(5).map(Path::new),
        ),
        (Some("import-legacy"), 4) => legacy::import(
            Path::new(&args[1]),
            Path::new(&args[2]),
            Path::new(&args[3]),
        ),
        (Some("verify-original"), 2) => {
            let dir = Path::new(&args[1]);
            let bundle: Value = json_file(&dir.join("handoff.json"))?;
            let project = Path::new(
                bundle["snapshot"]["projectPath"]
                    .as_str()
                    .context("missing project path")?,
            );
            let original = hash_file(project)?;
            ensure!(
                bundle["originalSha256"] == original
                    && hash_file(&dir.join("original-backup.prproj"))? == original,
                "原工程或备份已改变，请复核"
            );
            println!("{}", json!({"originalAndBackupMatch":true}));
            Ok(())
        }
        (Some("--help" | "-h"), _) | (None, _) => {
            println!("{usage}");
            Ok(())
        }
        _ => bail!("{usage}"),
    }
}

// Keep JSON and SRT input bounded independently of the size of a source video.
fn text_file(path: &Path) -> Result<String> {
    let mut data = Vec::new();
    File::open(path)
        .with_context(|| format!("无法打开 {}", path.display()))?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 16 * 1024 * 1024, "输入文件超过 16 MiB");
    Ok(String::from_utf8(data)?
        .trim_start_matches('\u{feff}')
        .to_owned())
}
fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_str(&text_file(path)?)?)
}
fn create(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("无法新建 {}，请使用未占用的目标", path.display()))
}
fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = create(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}
fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut f, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}
fn canonical(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("文件不存在或无法读取 {}", path.display()))
}
