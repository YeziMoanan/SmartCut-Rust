//! Frame-checked Premiere file exchange, shared by the desktop and standalone tools.
mod bridge;
mod legacy;
use anyhow::{Context, Result, bail, ensure};
pub use bridge::{prepare, prepare_reviewed};
pub use legacy::import;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub fn verify_original(dir: &Path) -> Result<()> {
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
    Ok(())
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
