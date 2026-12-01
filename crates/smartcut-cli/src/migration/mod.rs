mod index;
mod settings;
pub(crate) use settings::from_store as preferences_from_store;

use crate::{option, store};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

pub(crate) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let action = option(options, "action")?;
    if action == "preferences" {
        return print_json(json!({"ok":true,"preferences":settings::current()?}));
    }
    ensure!(matches!(action, "inspect" | "import"), "未知迁移操作");
    let path = Path::new(option(options, "file")?);
    let kind = option(options, "kind")?;
    let limit = match kind {
        "index" => 128 << 20,
        "settings" => 1 << 20,
        _ => bail!("未知旧文件类型"),
    };
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!((bytes.len() as u64) <= limit, "旧文件太大");
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if action == "import" {
        ensure!(
            option(options, "sha256")? == digest,
            "选中的旧文件已经改变，请重新预览"
        );
    }
    let data = serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .context("无法读取旧 JSON")?;
    let mut report = if kind == "settings" {
        settings::process(&data, action == "import")?
    } else {
        index::process(options, &data, &digest, action == "import")?
    };
    report["ok"] = true.into();
    report["sha256"] = digest.into();
    report["action"] = action.into();
    report["kind"] = kind.into();
    print_json(report)
}

fn print_json(value: Value) -> Result<()> {
    println!("{value}");
    Ok(())
}
