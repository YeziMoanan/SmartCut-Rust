use crate::{database_path, option, store};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) fn pcm_root() -> Result<PathBuf> {
    Ok(database_path()?
        .parent()
        .context("数据库缺少父目录")?
        .join("cache")
        .join("pcm"))
}

pub(crate) fn lease(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    file.try_lock().context("缓存项正在使用，请稍后重试")?;
    Ok(file)
}

fn entries(root: &Path, extension: &str) -> Result<Vec<(SystemTime, PathBuf, u64)>> {
    let mut entries = Vec::new();
    if !root.exists() {
        return Ok(entries);
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file()
            || path.extension().and_then(|v| v.to_str()) != Some(extension)
        {
            continue;
        }
        if !path
            .file_stem()
            .and_then(|v| v.to_str())
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            continue;
        }
        let meta = entry.metadata()?;
        entries.push((meta.modified()?, path, meta.len()));
    }
    Ok(entries)
}

pub(crate) fn quota() -> Result<u64> {
    let mib = store()?
        .get_setting("evidence_quota_mib")?
        .map(|v| v.parse::<u64>())
        .transpose()?
        .unwrap_or(1024);
    ensure!((1..=1_048_576).contains(&mib), "数据库中的证据缓存配额无效");
    Ok(mib * 1024 * 1024)
}

pub(crate) fn maintain(budget: u64, prune: bool) -> Result<serde_json::Value> {
    let mut files = entries(&pcm_root()?, "wav")?;
    files.extend(entries(&crate::ai::cache_root()?, "json")?);
    evict(files, budget, prune)
}

fn evict(
    mut files: Vec<(SystemTime, PathBuf, u64)>,
    budget: u64,
    prune: bool,
) -> Result<serde_json::Value> {
    files.sort_by_key(|v| v.0);
    let before = files.iter().map(|v| v.2).sum::<u64>();
    let mut used = before;
    let mut skipped = 0;
    if prune {
        for (_, path, size) in files {
            if used <= budget {
                break;
            }
            let Ok(_lease) = lease(&path) else {
                skipped += 1;
                continue;
            };
            match fs::remove_file(&path) {
                Ok(()) => used = used.saturating_sub(size),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    used = used.saturating_sub(size)
                }
                Err(error) => return Err(error).context("无法清理证据缓存"),
            }
        }
    }
    Ok(
        json!({"usedBytes":used,"releasedBytes":before-used,"busyItems":skipped,"budgetBytes":budget}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prune_respects_leases_and_never_removes_non_cache_files() {
        let dir = std::env::temp_dir().join(format!(
            "smartcut-evict-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let busy = dir.join(format!("{}.wav", "a".repeat(64)));
        let stale = dir.join(format!("{}.wav", "b".repeat(64)));
        let personal = dir.join("录音.wav");
        for path in [&busy, &stale, &personal] {
            fs::write(path, [0; 100]).unwrap();
        }
        let active = lease(&busy).unwrap();
        let summary = evict(entries(&dir, "wav").unwrap(), 0, true).unwrap();
        assert_eq!(summary["usedBytes"], 100);
        assert_eq!(summary["busyItems"], 1);
        assert!(busy.exists() && !stale.exists() && personal.exists());
        drop(active);
        fs::remove_dir_all(dir).unwrap();
    }
}

pub(crate) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let action = options
        .get("action")
        .map(String::as_str)
        .unwrap_or("status");
    let result = match action {
        "status" => maintain(quota()?, false)?,
        "prune" => maintain(quota()?, true)?,
        "clear" => maintain(0, true)?,
        "set" => {
            let mib: u64 = option(options, "mib")?.parse()?;
            ensure!(
                (1..=1_048_576).contains(&mib),
                "缓存配额范围为 1 至 1048576 MiB"
            );
            store()?.set_setting("evidence_quota_mib", &mib.to_string())?;
            maintain(mib * 1024 * 1024, true)?
        }
        "backup" => {
            let path = Path::new(option(options, "file")?);
            store()?.snapshot(path)?;
            json!({"path":path})
        }
        "restore" => {
            let source = Path::new(option(options, "file")?);
            let dest = Path::new(option(options, "destination")?);
            smartcut_store::Store::restore_snapshot(source, dest)?;
            json!({"path":dest})
        }
        _ => anyhow::bail!("未知缓存操作：{action}"),
    };
    println!("{}", json!({"ok":true,"cache":result}));
    Ok(())
}
