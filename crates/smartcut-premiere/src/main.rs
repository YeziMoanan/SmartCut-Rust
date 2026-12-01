use anyhow::{Result, bail};
use serde_json::json;
use std::{env, path::Path};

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
        (Some("prepare"), 5 | 6) => smartcut_premiere::prepare(
            Path::new(&args[1]),
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            args.get(5).map(Path::new),
        ),
        (Some("import-legacy"), 4) => smartcut_premiere::import(
            Path::new(&args[1]),
            Path::new(&args[2]),
            Path::new(&args[3]),
        ),
        (Some("verify-original"), 2) => {
            let dir = Path::new(&args[1]);
            smartcut_premiere::verify_original(dir)?;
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
