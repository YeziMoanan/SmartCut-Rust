use crate::{dispatch, print_failure};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    schema: u32,
    request_id: String,
    method: String,
    #[serde(default)]
    params: BTreeMap<String, String>,
}

pub(crate) fn serve(opts: &BTreeMap<String, String>) -> Result<()> {
    let name = crate::option(opts, "name")?;
    ensure!(
        name.len() == 41
            && name.starts_with("smartcut-")
            && name[9..].bytes().all(|b| b.is_ascii_hexdigit()),
        "无效的本地会话名"
    );
    let path = PathBuf::from(format!(r"\\.\pipe\{name}"));
    // WPF or the CLI client creates the pipe before launching this worker. Its
    // OS ACL restricts the peer to the current Windows user and elevation level.
    let mut stream = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .context("无法连接本地任务管道")?;
    let mut line = Vec::new();
    use std::io::Read;
    BufReader::new(&stream)
        .take(256 * 1024 + 1)
        .read_until(b'\n', &mut line)?;
    ensure!(
        line.len() <= 256 * 1024 && line.last() == Some(&b'\n'),
        "本地任务消息过长或不完整"
    );
    let req: Request = serde_json::from_slice(&line)?;
    ensure!(req.schema == 1, "任务协议不兼容，请更新桌面和 CLI");
    ensure!(req.request_id == name[9..], "本地会话标识不匹配");
    ensure!(
        !matches!(req.method.as_str(), "pipe" | "help" | "--help" | "-h"),
        "不支持的管道操作"
    );
    writeln!(
        stream,
        "{}",
        serde_json::json!({"schema":1,"requestId":req.request_id,"version":env!("CARGO_PKG_VERSION")})
    )?;
    stream.flush()?;
    // Progress and cancellation retain the existing stdout/stdin channels, so
    // a job can always release its own child processes without waiting for IPC.
    if let Err(err) = dispatch(&req.method, &req.params) {
        print_failure(&err);
        std::process::exit(2);
    }
    Ok(())
}
