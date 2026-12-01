use crate::option;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;

pub(crate) fn propose(options: &BTreeMap<String, String>) -> Result<()> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let file = File::open(option(options, "request")?).context("无法读取口播建议请求")?;
    ensure!(file.metadata()?.len() <= LIMIT, "请求超过 32 MiB");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!((bytes.len() as u64) <= LIMIT, "请求超过 32 MiB");
    let request = serde_json::from_slice(&bytes).context("无效的口播建议请求")?;
    let suggestion = smartcut_core::suggestion::suggest(request).map_err(anyhow::Error::msg)?;
    println!("{}", serde_json::json!({"ok":true,"suggestion":suggestion}));
    Ok(())
}
