use crate::{database_path, media, option, store};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use smartcut_store::{Store, publication::Publication};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::Path,
    sync::mpsc::Receiver,
};

pub(crate) fn lock_job(id: &str) -> Result<File> {
    let mut folder = database_path()?.into_os_string();
    folder.push(".job-locks");
    fs::create_dir_all(&folder)?;
    let path = Path::new(&folder).join(format!("{:x}.lock", Sha256::digest(id.as_bytes())));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock().context("这项任务正在运行，请稍后核对")?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn publish(source: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(old: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let terminated = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    // Absolute paths may be longer than MAX_PATH. Both files are on the same volume.
    let source = fs::canonicalize(source)?;
    let parent = fs::canonicalize(
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let target = parent.join(target.file_name().context("目标文件名无效")?);
    let from = terminated(&source);
    let to = terminated(&target);
    // No REPLACE_EXISTING: another task's file cannot be overwritten.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 8) } == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("无法发布文件 {}", target.display()));
    }
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn publish(source: &Path, target: &Path) -> Result<()> {
    fs::hard_link(source, target)?;
    fs::remove_file(source)?;
    Ok(())
}

fn finish(db: &mut Store, id: &str, entry: Publication, cancel: &Receiver<()>) -> Result<()> {
    let plan = db
        .plan_revision(id, entry.revision)?
        .context("冻结的剪辑计划缺失")?;
    // Check *both* files before publishing either one. A different file at a
    // destination belongs to the user, regardless of its name or size.
    let mut unpublished = Vec::new();
    for (stage, item) in entry.staged.iter().zip(&entry.outputs) {
        let target = Path::new(&item.path);
        let available = if target.try_exists()? {
            ensure!(
                !stage.try_exists()?,
                "目标位置已有文件，暂存文件也还在，请核对两者：{}",
                target.display()
            );
            target
        } else {
            unpublished.push((stage.as_path(), target));
            stage.as_path()
        };
        ensure!(
            fs::metadata(available)
                .with_context(|| format!("找不到待恢复文件 {}", available.display()))?
                .len()
                == item.size_bytes,
            "文件大小与导出记录不符：{}",
            available.display()
        );
        let actual = media::sha256_file(available, cancel, 0, 0)?;
        ensure!(
            item.sha256.as_deref() == Some(&actual),
            "文件内容与导出记录不符：{}",
            available.display()
        );
    }
    for (stage, target) in unpublished {
        publish(stage, target)?;
    }
    db.complete_export(&plan, entry.outputs, &entry.status)?;
    Ok(())
}

pub(crate) fn command(opts: &BTreeMap<String, String>) -> Result<()> {
    let id = option(opts, "id")?;
    let _lock = lock_job(id)?;
    let mut db = store()?;
    let action = opts.get("action").map(String::as_str).unwrap_or("check");
    let message = match (action, db.pending_publication(id)?) {
        ("check", Some(entry)) => {
            finish(&mut db, id, entry, &media::cancellation_receiver())?;
            "已核对两个产物并补登交付"
        }
        ("discard", Some(_)) => {
            db.abandon_publication(id)?;
            "已放弃该次交付登记，现有文件保留在原位置"
        }
        ("check" | "discard", None) => {
            let job = db
                .list_jobs()?
                .into_iter()
                .find(|j| j.job_id == id)
                .context("任务不存在")?;
            if job.status == "running" {
                db.set_job_status(id, job.revision, "interrupted")?;
                "上次渲染中断于产物复核之前，可重新导出"
            } else {
                "没有待补登的产物"
            }
        }
        _ => anyhow::bail!("未知恢复操作"),
    };
    println!("{}", serde_json::json!({"ok":true,"message":message}));
    Ok(())
}
