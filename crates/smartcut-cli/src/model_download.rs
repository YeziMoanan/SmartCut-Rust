use crate::{ai, media, option};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
#[path = "model_hub.rs"]
mod hub;
pub(super) use hub::command as hub_command;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

const ASR: &[(&str, u64, &str)] = &[
    (
        "config.json",
        2394,
        "a9306624f5ec14270a014b647e5c316b6e03a662c369758d1b90697a7b0655b9",
    ),
    (
        "preprocessor_config.json",
        340,
        "7ccc62c6f2765af1f3b46c00c9b5894426835a05021c8b9c01eecb6dfb542711",
    ),
    (
        "tokenizer.json",
        2480617,
        "6d8cbd7cd0d8d5815e478dac67b85a26bbe77c1f5e0c6d76d1ce2abc0e5f21ca",
    ),
    (
        "vocabulary.json",
        1068114,
        "c69260f2ab26d659b7c398f9a2b2b48ed0df16c3b47d7326782fd9cba71690c1",
    ),
    (
        "model.bin",
        3087284237,
        "69f74147e3334731bc3a76048724833325d2ec74642fb52620eda87352e3d4f1",
    ),
];
const QWEN: &[(&str, u64, &str)] = &[(
    "qwen2.5-0.5b-instruct-q4_k_m.gguf",
    491400032,
    "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db",
)];

struct Profile<'a> {
    id: &'a str,
    base: &'a str,
    files: &'a [(&'a str, u64, &'a str)],
    // A Hub link may include encoded characters or nested folders.
    single_file_url: Option<&'a str>,
}

const RANK_IDS: [&str; 4] = ["qwen-0.5b", "qwen-4b", "qwen-8b", "qwen-14b"];

fn profile(id: &str) -> Result<Profile<'static>> {
    let profile = match id {
        "large-v3" => Profile {
            single_file_url: None,
            id: "faster-whisper-large-v3-edaa852e",
            base: "https://huggingface.co/Systran/faster-whisper-large-v3/resolve/edaa852ec7e145841d8ffdb056a99866b5f0a478",
            files: ASR,
        },
        "qwen-0.5b" => Profile {
            single_file_url: None,
            id: "qwen2.5-0.5b-q4km-9217f5db",
            base: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/9217f5db79a29953eb74d5343926648285ec7e67",
            files: QWEN,
        },
        "qwen-4b" => Profile {
            single_file_url: None,
            id: "qwen3-4b-instruct-2507-q4km-4edb920b",
            base: "https://huggingface.co/lmstudio-community/Qwen3-4B-Instruct-2507-GGUF/resolve/4edb920b6f14e3b9284d4502a6485103d72cde05",
            files: &[(
                "Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
                2497280448,
                "8cdb57cbb880d313736a9bc4e3d3d2485f145b5e19cf33783746e753e82641fc",
            )],
        },
        "qwen-8b" => Profile {
            single_file_url: None,
            id: "qwen3-8b-q4km-7c41481f",
            base: "https://huggingface.co/Qwen/Qwen3-8B-GGUF/resolve/7c41481f57cb95916b40956ab2f0b139b296d974",
            files: &[(
                "Qwen3-8B-Q4_K_M.gguf",
                5027783488,
                "d98cdcbd03e17ce47681435b5150e34c1417f50b5c0019dd560e4882c5745785",
            )],
        },
        "qwen-14b" => Profile {
            single_file_url: None,
            id: "qwen3-14b-q4km-530227a7",
            base: "https://huggingface.co/Qwen/Qwen3-14B-GGUF/resolve/530227a7d994db8eca5ab5ced2fb692b614357fd",
            files: &[(
                "Qwen3-14B-Q4_K_M.gguf",
                9001752960,
                "500a8806e85ee9c83f3ae08420295592451379b4f8cf2d0f41c15dffeb6b81f0",
            )],
        },
        _ => bail!("未知档位，可选择 large-v3、qwen-0.5b、qwen-4b、qwen-8b 或 qwen-14b"),
    };
    Ok(profile)
}

pub(super) fn list_ranking() -> Result<()> {
    let mut rows = Vec::new();
    for id in RANK_IDS {
        let entry = profile(id)?;
        let (name, bytes, sha) = entry.files[0];
        rows.push(
            json!({"id":id,"file":name,"format":"GGUF Q4_K_M","bytes":bytes,"sha256":sha,
            "revision":entry.base.rsplit('/').next(),"url":format!("{}/{name}",entry.base)}),
        );
    }
    println!("{}", json!({"ok":true,"profiles":rows}));
    Ok(())
}

fn regular_size(path: &Path) -> Result<u64> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(meta.len()),
        Ok(_) => bail!("模型目录含非普通文件 {}", path.display()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(0),
        Err(err) => Err(err.into()),
    }
}

fn fetch(url: &str, path: &Path, size: u64, cancel: &Receiver<()>) -> Result<()> {
    let protocol = if cfg!(test) && url.starts_with("http://127.0.0.1:") {
        "=http"
    } else {
        "=https"
    };
    let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    // Ignore user curlrc (which may add unrelated output targets or headers).
    cmd.args([
        "-q",
        "--fail",
        "--location",
        "--globoff",
        "--silent",
        "--show-error",
        "--proto",
        protocol,
        "--proto-redir",
        protocol,
        "--connect-timeout",
        "30",
        "--speed-limit",
        "1",
        "--speed-time",
        "60",
        "--max-filesize",
        &size.to_string(),
        "--continue-at",
        "-",
        "--output",
    ])
    .arg(path)
    .arg("--url")
    .arg(url);
    let (status, diagnostic) = ai::run_cancellable(&mut cmd, cancel, "curl 模型下载")?;
    if status.code() == Some(33) && regular_size(path)? > 0 {
        // The origin doesn't accept Range. Only discard our own incomplete staging payload.
        fs::remove_file(path)?;
        let (status, diagnostic) = ai::run_cancellable(&mut cmd, cancel, "curl 重新下载")?;
        ensure!(status.success(), "重新下载失败，请重试。{diagnostic}");
    } else {
        ensure!(
            status.success(),
            "下载中断，已保留进度。请在同一父目录重试。{diagnostic}"
        );
    }
    Ok(())
}

fn transfer(
    profile: &Profile<'_>,
    name: &str,
    path: &Path,
    size: u64,
    done: u64,
    cancel: &Receiver<()>,
) -> Result<()> {
    let total: u64 = profile.files.iter().map(|(_, size, _)| size).sum();
    let (finished, receiver) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || loop {
            let current = fs::metadata(path).map_or(0, |m| m.len()).min(size);
            println!("{}", json!({"event":"modelProgress","stage":"download","file":name,"completedBytes":done + current,"totalBytes":total}));
            if receiver.recv_timeout(Duration::from_millis(650)) != Err(mpsc::RecvTimeoutError::Timeout) { break; }
        });
        let default_url = format!("{}/{name}", profile.base);
        let result = fetch(
            profile.single_file_url.unwrap_or(&default_url),
            path,
            size,
            cancel,
        );
        drop(finished);
        result
    })
}

fn regular_dir(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_dir(), "模型目录不是普通目录 {}", path.display());
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "模型子目录不能为重解析点 {}",
            path.display()
        );
    }
    Ok(())
}

fn verify(path: &Path, size: u64, hash: &str, cancel: &Receiver<()>) -> Result<bool> {
    if regular_size(path)? != size {
        return Ok(false);
    }
    println!(
        "{}",
        json!({"event":"modelProgress","stage":"verify","file":path.file_name().and_then(|n| n.to_str())})
    );
    Ok(media::sha256_file(path, cancel, 0, 0)? == hash)
}

fn check_single_gguf(directory: &Path, name: &str) -> Result<()> {
    let mut found = false;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            ensure!(
                !found && entry.file_name() == std::ffi::OsStr::new(name),
                "请选择只含所选档位单个 GGUF 的目录，文件名须与清单一致"
            );
            found = true;
        }
    }
    ensure!(found, "模型目录缺少 {name}");
    Ok(())
}

fn check_custom_header(profile: &Profile<'_>, path: &Path) -> Result<()> {
    if profile.single_file_url.is_some() {
        let mut header = [0; 4];
        File::open(path)?.read_exact(&mut header)?;
        ensure!(
            &header == b"GGUF",
            "模型文件缺少 GGUF 标记。请选择文本指令模型的完整权重文件。"
        );
    }
    Ok(())
}

fn prepare(root: &Path, profile: &Profile<'_>, cancel: &Receiver<()>) -> Result<(PathBuf, bool)> {
    ensure!(root.is_dir(), "请选择已经存在的模型父目录");
    let target = root.join(profile.id);
    let stage = root.join(format!(".smartcut-{}.partial", profile.id));
    let lock_path = root.join(format!(".smartcut-{}.lock", profile.id));
    regular_size(&lock_path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    lock.try_lock()
        .context("同一目录已有模型准备任务，或磁盘不支持文件锁")?;
    if target.try_exists()? {
        regular_dir(&target)?;
        if let [(name, _, _)] = profile.files
            && name.ends_with(".gguf")
        {
            check_single_gguf(&target, name)?;
        }
        for &(name, size, hash) in profile.files {
            ensure!(
                verify(&target.join(name), size, hash, cancel)?,
                "现有模型的 {name} 校验失败。请选择其他父目录或手工移开现有目录。"
            );
            check_custom_header(profile, &target.join(name))?;
        }
        return Ok((target, true));
    }
    let marker = stage.join(".smartcut-model-v1");
    match fs::create_dir(&stage) {
        Ok(()) => fs::write(&marker, profile.id)?,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => regular_dir(&stage)?,
        Err(err) => return Err(err.into()),
    }
    ensure!(
        regular_size(&marker)? == profile.id.len() as u64
            && fs::read(&marker)? == profile.id.as_bytes(),
        "暂存目录并非此版本的下载目录，请选择其他父目录"
    );
    for entry in fs::read_dir(&stage)? {
        let entry = entry?;
        if entry.path() == marker {
            continue;
        }
        ensure!(
            profile
                .files
                .iter()
                .any(|(name, _, _)| entry.file_name() == std::ffi::OsStr::new(name)),
            "暂存目录含不属于固定清单的文件，请选择其他父目录"
        );
        regular_size(&entry.path())?;
    }
    let mut done = 0;
    for &(name, size, hash) in profile.files {
        let path = stage.join(name);
        let previous = regular_size(&path)?;
        if previous > size {
            fs::remove_file(&path)?;
        }
        if previous != size {
            transfer(profile, name, &path, size, done, cancel)?;
        }
        if !verify(&path, size, hash, cancel)? {
            if path.exists() {
                fs::remove_file(&path)?;
            }
            bail!("{name} 长度或 SHA-256 校验失败。已移除损坏的临时文件，可重新下载。");
        }
        check_custom_header(profile, &path)?;
        File::options()
            .read(true)
            .write(true)
            .open(&path)?
            .sync_all()?;
        done += size;
    }
    ensure!(
        !target.try_exists()?,
        "目标目录已出现，请重试以检查已有文件"
    );
    fs::rename(&stage, &target).context("模型发布失败，已校验的暂存文件可重新使用")?;
    Ok((target, false))
}

pub(super) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    if let Some(id) = options.get("verify-rank") {
        ensure!(RANK_IDS.contains(&id.as_str()), "未知排序模型档位");
        let profile = profile(id)?;
        let directory = Path::new(option(options, "directory")?);
        regular_dir(directory)?;
        let (name, bytes, sha) = profile.files[0];
        check_single_gguf(directory, name)?;
        ensure!(
            verify(
                &directory.join(name),
                bytes,
                sha,
                &ai::cancellation_receiver()
            )?,
            "文件大小或 SHA-256 与所选档位清单不符"
        );
        println!(
            "{}",
            json!({"ok":true,"directory":directory,"profile":id,"bytes":bytes,"sha256":sha})
        );
        return Ok(());
    }
    let profile = profile(option(options, "prepare")?)?;
    let root = PathBuf::from(option(options, "directory")?);
    let (directory, reused) = prepare(&root, &profile, &ai::cancellation_receiver())?;
    println!(
        "{}",
        json!({"ok":true,"directory":directory,"reused":reused,"verifiedFiles":profile.files.len(),"bytes":profile.files.iter().map(|(_,n,_)|n).sum::<u64>()})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn each_ranking_tier_rejects_a_truncated_local_payload() {
        let root = std::env::temp_dir().join(format!(
            "smartcut-rank-tiers-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        for id in RANK_IDS {
            let model = profile(id).unwrap();
            let (name, size, hash) = model.files[0];
            assert!(size > 400_000_000 && hash.len() == 64);
            assert_eq!(model.base.rsplit('/').next().unwrap().len(), 40);
            let file = root.join(name);
            fs::write(&file, b"GGUFpartial").unwrap();
            let options = BTreeMap::from([
                ("verify-rank".into(), id.to_owned()),
                ("directory".into(), root.to_string_lossy().into_owned()),
            ]);
            assert!(command(&options).is_err());
            assert_eq!(fs::read(&file).unwrap(), b"GGUFpartial");
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn dropped_transfer_resumes_verifies_and_preserves_existing_content() {
        let root = std::env::temp_dir().join(format!(
            "smartcut model 下载-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = [(
            "weights.gguf",
            6,
            "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721",
        )];
        let profile = Profile {
            single_file_url: None,
            id: "fixture",
            base: &base,
            files: &files,
        };
        let (_sender, cancel) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for resume in [false, true] {
                let (mut stream, _) = listener.accept().unwrap();
                let reader = BufReader::new(stream.try_clone().unwrap());
                let headers: Vec<_> = reader
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .collect();
                if resume {
                    assert!(
                        headers
                            .iter()
                            .any(|h| h.eq_ignore_ascii_case("range: bytes=3-"))
                    );
                    stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\nConnection: close\r\n\r\ndef").unwrap();
                } else {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc",
                        )
                        .unwrap();
                }
            }
        });
        assert!(prepare(&root, &profile, &cancel).is_err());
        assert!(!root.join("fixture").exists());
        assert_eq!(
            fs::read(root.join(".smartcut-fixture.partial/weights.gguf")).unwrap(),
            b"abc"
        );
        assert!(!prepare(&root, &profile, &cancel).unwrap().1);
        server.join().unwrap();
        assert!(prepare(&root, &profile, &cancel).unwrap().1);
        let extra = root.join("fixture/other.GGUF");
        fs::write(&extra, b"other").unwrap();
        assert!(prepare(&root, &profile, &cancel).is_err());
        fs::remove_file(extra).unwrap();
        let file = root.join("fixture/weights.gguf");
        fs::write(&file, b"broken").unwrap();
        assert!(prepare(&root, &profile, &cancel).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"broken");
        fs::rename(root.join("fixture"), root.join(".smartcut-fixture.partial")).unwrap();
        assert!(
            prepare(&root, &profile, &cancel)
                .unwrap_err()
                .to_string()
                .contains("SHA-256")
        );
        assert!(!root.join(".smartcut-fixture.partial/weights.gguf").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
