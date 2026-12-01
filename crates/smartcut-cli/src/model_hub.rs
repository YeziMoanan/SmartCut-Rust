use super::{Profile, ai, option, prepare};
use anyhow::{Context, Result, ensure};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde_json::json;
use std::{collections::BTreeMap, fs, path::Path, process::Command, sync::mpsc::Receiver};

const PATH_CHARS: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'%')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}')
    .add(b'[')
    .add(b']')
    .add(b'`')
    .add(b'^')
    .add(b'"');
const MAX_BYTES: u64 = 12 * 1024 * 1024 * 1024;

struct HubFile {
    repository: String,
    host: String,
    revision: String,
    path: Vec<String>,
}

impl HubFile {
    fn parse(link: &str) -> Result<Self> {
        let (host, path) = link
            .trim()
            .strip_prefix("https://")
            .and_then(|s| s.split_once('/'))
            .context("请粘贴 Hugging Face 上 GGUF 文件的 HTTPS 链接。")?;
        ensure!(
            matches!(host, "huggingface.co" | "hf.co" | "hf-mirror.com"),
            "支持 huggingface.co 和 hf-mirror.com 的公开模型文件链接。"
        );
        let path = path
            .strip_suffix("?download=true")
            .or_else(|| path.strip_suffix("?download=1"))
            .unwrap_or(path);
        ensure!(
            path.len() <= 1800 && !path.contains(['?', '#']),
            "请使用无凭据的公开模型文件链接。"
        );
        let parts = path
            .split('/')
            .map(|part| {
                let s = percent_decode_str(part)
                    .decode_utf8()
                    .context("模型链接包含无效的文件名")?;
                ensure!(
                    !s.is_empty()
                        && s.len() <= 240
                        && !s.ends_with([' ', '.'])
                        && !s
                            .chars()
                            .any(|c| c.is_control() || "\\/:*?\"<>|#".contains(c)),
                    "模型链接包含无效路径。"
                );
                Ok(s.into_owned())
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            parts.len() >= 5 && matches!(parts[2].as_str(), "blob" | "resolve"),
            "请打开具体 GGUF 文件后复制链接。"
        );
        let identifier = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        ensure!(
            identifier(&parts[0]) && identifier(&parts[1]) && identifier(&parts[3]),
            "请检查仓库名和修订名。"
        );
        let name = parts.last().unwrap();
        let lower = name.to_ascii_lowercase();
        let stem = lower
            .strip_suffix(".gguf")
            .context("请选择单文件 .gguf 文本指令模型。")?;
        ensure!(
            !stem.is_empty() && !is_shard(stem),
            "请选择单文件 .gguf 文本指令模型。"
        );
        let device = lower.split('.').next().unwrap().trim_end();
        ensure!(
            !matches!(device, "aux" | "nul" | "prn" | "con" | "conin$" | "conout$")
                && !["com", "lpt"]
                    .iter()
                    .any(|p| device.strip_prefix(p).is_some_and(|n| matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    ))),
            "文件名无法保存在 Windows 上。"
        );
        Ok(Self {
            repository: format!("{}/{}", parts[0], parts[1]),
            host: if host == "hf.co" {
                "huggingface.co"
            } else {
                host
            }
            .into(),
            revision: parts[3].clone(),
            path: parts[4..].to_vec(),
        })
    }
    fn name(&self) -> &str {
        self.path.last().unwrap()
    }
    fn url(&self) -> String {
        let path = self
            .path
            .iter()
            .map(|s| utf8_percent_encode(s, PATH_CHARS).to_string())
            .collect::<Vec<_>>()
            .join("/");
        format!(
            "https://{}/{}/resolve/{}/{}",
            self.host, self.repository, self.revision, path
        )
    }
}

fn is_shard(stem: &str) -> bool {
    let Some((prefix, total)) = stem.rsplit_once("-of-") else {
        return false;
    };
    let Some((_, index)) = prefix.rsplit_once('-') else {
        return false;
    };
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    digits(index) && digits(total)
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn check_weight(bytes: u64, sha: &str) -> Result<()> {
    ensure!(
        (24..=MAX_BYTES).contains(&bytes),
        "此 CPU 环境支持最大 12 GiB 的单文件 GGUF。"
    );
    ensure!(hex(sha, 64), "文件没有可用于校验的 SHA-256。");
    Ok(())
}

fn parse_headers(headers: &str) -> Result<(String, u64, String)> {
    // curl may include an intermediate CONNECT block. Use the final origin response.
    let block = headers
        .trim_end()
        .rsplit("\n\r\n")
        .next()
        .unwrap_or(headers);
    let mut fields = BTreeMap::new();
    for (name, value) in block.lines().filter_map(|line| line.split_once(':')) {
        fields.insert(name.to_ascii_lowercase(), value.trim());
    }
    let revision = fields
        .get("x-repo-commit")
        .context("服务未给出文件修订，请核对公开文件链接。")?;
    ensure!(hex(revision, 40), "无效的模型修订。");
    let size = fields
        .get("x-linked-size")
        .context("服务未提供公开权重的字节数。")?
        .parse()?;
    let sha = fields
        .get("x-linked-etag")
        .context("服务未给出权重的 SHA-256。")?
        .trim_matches('"')
        .to_ascii_lowercase();
    check_weight(size, &sha)?;
    Ok((revision.to_ascii_lowercase(), size, sha))
}

fn inspect(file: &mut HubFile, cancel: &Receiver<()>) -> Result<(u64, String)> {
    let mut temporary = ai::TemporaryFiles::new(vec![]);
    let headers = temporary.reserve("smartcut-hub", "headers")?;
    let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    cmd.args([
        "-q",
        "--head",
        "--fail",
        "--silent",
        "--show-error",
        "--globoff",
        "--proto",
        "=https",
        "--connect-timeout",
        "12",
        "--max-time",
        "30",
        "--output",
    ])
    .arg(&headers)
    .arg("--url")
    .arg(file.url());
    let (status, diagnostic) = ai::run_cancellable(&mut cmd, cancel, "读取模型文件信息")?;
    ensure!(
        status.success(),
        "无法读取公开模型文件，请检查链接和网络后重试。{diagnostic}"
    );
    ensure!(
        fs::metadata(&headers)?.len() <= 128 * 1024,
        "模型服务器响应头过大。"
    );
    let (revision, bytes, sha) = parse_headers(&fs::read_to_string(&headers)?)?;
    if hex(&file.revision, 40) {
        ensure!(
            revision.eq_ignore_ascii_case(&file.revision),
            "模型修订与指定版本不符。"
        );
    }
    file.revision = revision;
    Ok((bytes, sha))
}

pub(in crate::model) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let cancel = ai::cancellation_receiver();
    if let Some(link) = options.get("inspect-hub") {
        let mut file = HubFile::parse(link)?;
        let (bytes, sha) = inspect(&mut file, &cancel)?;
        println!(
            "{}",
            json!({"ok":true,"name":file.name(),"repository":file.repository,"host":file.host,"revision":file.revision,"url":file.url(),"bytes":bytes,"sha256":sha})
        );
        return Ok(());
    }
    let file = HubFile::parse(option(options, "prepare-hub")?)?;
    ensure!(
        hex(&file.revision, 40),
        "下载需要先检查链接并锁定模型修订。"
    );
    let bytes = option(options, "bytes")?.parse()?;
    let sha = option(options, "sha256")?.to_ascii_lowercase();
    check_weight(bytes, &sha)?;
    let url = file.url();
    let files = [(file.name(), bytes, sha.as_str())];
    let id = format!(
        "gguf-{}-{}",
        file.name().chars().take(32).collect::<String>(),
        &sha[..16]
    );
    let profile = Profile {
        id: &id,
        base: "",
        files: &files,
        single_file_url: Some(&url),
    };
    let (directory, reused) = prepare(Path::new(option(options, "directory")?), &profile, &cancel)?;
    println!(
        "{}",
        json!({"ok":true,"directory":directory,"file":directory.join(file.name()),"reused":reused,"bytes":bytes,"sha256":sha})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_links_roundtrip_nested_paths_and_reject_unsafe_or_split_names() {
        let prefix = "https://huggingface.co/team/example/blob/main/";
        let mut file = HubFile::parse(&format!(
            "{prefix}Q4/my%20%E6%A8%A1%E5%9E%8B.gguf?download=true"
        ))
        .unwrap();
        assert_eq!(file.name(), "my 模型.gguf");
        file.revision = "a".repeat(40);
        let pinned = file.url();
        assert_eq!(
            pinned,
            format!(
                "https://huggingface.co/team/example/resolve/{}/Q4/my%20%E6%A8%A1%E5%9E%8B.gguf",
                "a".repeat(40)
            )
        );
        assert_eq!(HubFile::parse(&pinned).unwrap().url(), pinned);
        for tail in [
            "../x.gguf",
            "%2e%2e/x.gguf",
            "x%5Cbad.gguf",
            "x%2Fbad.gguf",
            "CoM1.gguf",
            "weights-00001-of-00003.gguf",
            "config.json",
            "a.gguf?token=foo",
        ] {
            assert!(
                HubFile::parse(&format!("{prefix}{tail}")).is_err(),
                "{tail}"
            );
        }
        assert!(
            HubFile::parse("https://huggingface.co@invalid.org/o/r/resolve/main/model.gguf")
                .is_err()
        );
    }

    #[test]
    fn metadata_pins_only_the_origin_sha_and_bounds_the_weight_size() {
        let revision = "1".repeat(40);
        let sha = "2".repeat(64);
        let headers = format!(
            "HTTP/1.1 200 Connection established\r\nx-linked-size: 42\r\n\r\nHTTP/2 302\r\nX-Repo-Commit: {revision}\r\nX-Linked-Etag: \"{sha}\"\r\nX-Linked-Size: 400\r\n\r\n"
        );
        assert_eq!(
            parse_headers(&headers).unwrap(),
            (revision, 400, sha.clone())
        );
        assert!(
            parse_headers(&headers.replace("X-Linked-Size: 400", "Content-Length: 400")).is_err()
        );
        assert!(parse_headers(&headers.replace("400", &(MAX_BYTES + 1).to_string())).is_err());
        assert!(parse_headers(&headers.replace(&sha, "weak")).is_err());
    }
}
